// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local duplicate-message cleanup: one copy per Message-ID per folder.
//!
//! Thunderbird imports used to fill Maildir without populating the IMAP
//! UID map, so the first sync downloaded the same messages again. This
//! module repairs existing folders non-destructively: extra copies are
//! moved to a timestamped backup directory (never deleted), flags/tags
//! are merged into the kept copy, and sync UID maps / the outbound
//! journal are remapped away from removed keys.

use crate::{AppError, AppResult, sync::lock_account};
use bya_core::*;
use bya_store::{OutboundOp, Store, UidMap};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct DedupeOptions {
    /// Restrict cleanup to one local folder; `None` scans every folder.
    pub folder: Option<String>,
    pub dry_run: bool,
    /// Destination for moved duplicates. Defaults to
    /// `<profile>/backups/dedupe-<unix-ts>`.
    pub backup_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DedupeReport {
    pub dry_run: bool,
    pub folders_scanned: usize,
    pub folders_changed: usize,
    pub duplicate_groups: usize,
    pub removed: usize,
    pub bytes_removed: u64,
    pub backup_dir: Option<String>,
    pub manifest: Option<String>,
    pub per_folder: HashMap<String, usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DedupeManifestEntry {
    pub folder: String,
    pub message_id: String,
    pub kept_key: String,
    pub removed_key: String,
    pub backup_file: String,
    pub flags: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DedupeManifest {
    version: u32,
    created_at: i64,
    entries: Vec<DedupeManifestEntry>,
}

fn backup_folder_component(folder: &str) -> String {
    folder.replace(['/', '\\'], "__")
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn load_sync_maps(profile_dir: &Path) -> Vec<(PathBuf, UidMap)> {
    let dir = profile_dir.join("sync");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !(name.ends_with("-imap.json") || name.ends_with("-pop3.json")) {
            continue;
        }
        let map = UidMap::load(&path);
        if !map.entries.is_empty() {
            out.push((path, map));
        }
    }
    out
}

/// Remove duplicate messages per folder, keeping one copy per normalized
/// Message-ID. Extra files are moved to the backup directory (never deleted)
/// when `dry_run` is false.
pub fn dedupe_mail(
    store: &Store,
    profile_dir: &Path,
    opts: &DedupeOptions,
) -> AppResult<DedupeReport> {
    // Hold the same per-account locks as sync so a concurrent GUI/CLI sync
    // cannot race the UID-map rewrites below.
    let profile = Profile::load(profile_dir);
    let mut _locks = Vec::new();
    for acc in &profile.accounts {
        _locks.push(lock_account(profile_dir, &acc.id)?);
    }

    let folders: Vec<String> = match &opts.folder {
        Some(f) => vec![f.clone()],
        None => store.list_folders()?,
    };
    let mut sync_maps = load_sync_maps(profile_dir);
    let mapped_keys: HashSet<String> = sync_maps
        .iter()
        .flat_map(|(_, m)| m.entries.values().cloned())
        .collect();

    let mut report = DedupeReport {
        dry_run: opts.dry_run,
        folders_scanned: folders.len(),
        ..Default::default()
    };
    let mut key_remap: HashMap<String, String> = HashMap::new();
    let mut manifest_entries: Vec<DedupeManifestEntry> = Vec::new();
    let backup_root = if opts.dry_run {
        None
    } else if let Some(dir) = &opts.backup_dir {
        Some(dir.clone())
    } else {
        let base = profile_dir
            .join("backups")
            .join(format!("dedupe-{}", now_unix()));
        let mut cand = base.clone();
        let mut n = 1u32;
        while cand.exists() {
            cand = PathBuf::from(format!("{}-{}", base.display(), n));
            n += 1;
        }
        Some(cand)
    };
    let mut backup_used = false;

    for folder in &folders {
        if !store.folder_exists(folder) {
            return Err(AppError::Msg(format!("folder '{}' not found", folder)));
        }
        let metas = store.list_messages(folder)?;
        let mut groups: HashMap<String, Vec<MessageMeta>> = HashMap::new();
        for m in metas {
            let Some(mid) = m
                .message_id
                .as_deref()
                .and_then(bya_store::normalize_message_id)
            else {
                continue;
            };
            groups.entry(mid).or_default().push(m);
        }
        let mut folder_removed = 0usize;
        // Deterministic folder order for reporting/manifest.
        let mut mids: Vec<&String> = groups.keys().collect();
        mids.sort();
        for mid in mids {
            let members = &groups[mid];
            if members.len() < 2 {
                continue;
            }
            report.duplicate_groups += 1;
            // Keep the copy referenced by a sync UID map when possible so
            // pending/resumed syncs continue pointing at a real file.
            let kept = members
                .iter()
                .max_by(|a, b| {
                    let ka = (mapped_keys.contains(&a.id), a.id.as_str());
                    let kb = (mapped_keys.contains(&b.id), b.id.as_str());
                    ka.cmp(&kb)
                })
                .expect("group has at least two members");
            let kept_key = kept.id.clone();
            let mut merged_flags = kept.flags;
            let merge_bits = Flags::ANSWERED.0 | Flags::FLAGGED.0 | Flags::DRAFT.0;
            let mut merged_tags = store.tags_of(&kept_key);
            for m in members {
                if m.id == kept_key {
                    continue;
                }
                merged_flags.insert(Flags(m.flags.0 & merge_bits));
                merged_tags.extend(store.tags_of(&m.id));
            }
            let others: Vec<&MessageMeta> =
                members.iter().filter(|m| m.id != kept_key).collect();
            if !opts.dry_run {
                if merged_flags != kept.flags {
                    store.set_flags(folder, &kept_key, merged_flags)?;
                }
                if others
                    .iter()
                    .any(|m| !store.tags_of(&m.id).is_empty())
                    || merged_tags.len() != store.tags_of(&kept_key).len()
                {
                    store.set_tags(&kept_key, &merged_tags)?;
                }
            }
            for other in &others {
                report.removed += 1;
                report.bytes_removed += other.size;
                folder_removed += 1;
                key_remap.insert(other.id.clone(), kept_key.clone());
                if opts.dry_run {
                    continue;
                }
                let root = backup_root.as_ref().expect("backup root in real run");
                let rel = format!("{}/{}", backup_folder_component(folder), other.id);
                let dest = root.join(&rel);
                store.move_message_file_to(folder, &other.id, &dest)?;
                store.set_tags::<&str>(&other.id, &[])?;
                backup_used = true;
                manifest_entries.push(DedupeManifestEntry {
                    folder: folder.clone(),
                    message_id: mid.clone(),
                    kept_key: kept_key.clone(),
                    removed_key: other.id.clone(),
                    backup_file: rel,
                    flags: other.flags.to_maildir(),
                    size: other.size,
                });
            }
        }
        if folder_removed > 0 {
            report.folders_changed += 1;
            report.per_folder.insert(folder.clone(), folder_removed);
        }
    }

    if !opts.dry_run && !key_remap.is_empty() {
        let _jlock = store.lock_journal()?;
        let _tlock = store.lock_tags()?;
        // Sync UID maps must not keep pointing at a moved-away key,
        // and must not alias two server UIDs to the same surviving key
        // (deleting one duplicate on the server would expunge the kept copy).
        for (path, map) in &mut sync_maps {
            let existing_keys: HashSet<String> = map.entries.values().cloned().collect();
            let mut changed = false;
            let mut drop_entries: Vec<String> = Vec::new();
            for (uid_key, key) in map.entries.iter_mut() {
                if let Some(new_key) = key_remap.get(key) {
                    if existing_keys.contains(new_key) {
                        drop_entries.push(uid_key.clone());
                    } else {
                        *key = new_key.clone();
                    }
                    changed = true;
                }
            }
            for k in drop_entries {
                map.entries.remove(&k);
            }
            if changed {
                map.save(path)?;
            }
        }
        // Pending journaled moves/deletes follow the surviving copy.
        let mut ops = store.journal_ops();
        let mut journal_changed = false;
        for entry in &mut ops {
            match &mut entry.op {
                OutboundOp::Move { key, .. } | OutboundOp::Delete { key } => {
                    if let Some(new_key) = key_remap.get(key) {
                        *key = new_key.clone();
                        journal_changed = true;
                    }
                }
                _ => {}
            }
        }
        if journal_changed {
            drop(_jlock);
            store.rewrite_journal(&ops)?;
        }
    }

    if !opts.dry_run && backup_used {
        let root = backup_root.as_ref().expect("backup root in real run");
        let manifest_path = root.join("manifest.json");
        let manifest = DedupeManifest {
            version: 1,
            created_at: now_unix(),
            entries: manifest_entries,
        };
        std::fs::create_dir_all(root)?;
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| AppError::Msg(e.to_string()))?;
        bya_core::write_atomic(&manifest_path, &bytes)?;
        report.backup_dir = Some(root.display().to_string());
        report.manifest = Some(manifest_path.display().to_string());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bya-dedupe-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn raw(mid: &str, subject: &str) -> Vec<u8> {
        format!(
            "From: a@example.com\r\nTo: me@example.com\r\nSubject: {}\r\nMessage-ID: <{}>\r\n\r\nbody\r\n",
            subject, mid
        )
        .into_bytes()
    }

    #[test]
    fn dedupe_keeps_mapped_copy_merges_flags_tags_and_backs_up() {
        let root = temp_dir("store");
        let store = Store::new(root.join("Mail"));
        store.init().unwrap();
        let folder = "acct/Inbox";
        store.create_folder(folder).unwrap();
        // Older imported copy (first) and newer synced copy (mapped by UID map).
        let imported = store
            .add_message(folder, &raw("dup@example.com", "Hello"), Flags::SEEN)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let synced = store
            .add_message(folder, &raw("dup@example.com", "Hello"), Flags::default())
            .unwrap();
        store.set_tags(&imported, &["Receipts"]).unwrap();
        store.add_flags(folder, &synced, Flags::FLAGGED).unwrap();
        // A unique message stays untouched.
        let unique = store
            .add_message(folder, &raw("one@example.com", "Unique"), Flags::SEEN)
            .unwrap();

        let profile = temp_dir("profile");
        let sync_dir = profile.join("sync");
        std::fs::create_dir_all(&sync_dir).unwrap();
        let map_path = sync_dir.join("acct-imap.json");
        let mut map = UidMap::default();
        map.entries.insert("INBOX#1#7".into(), synced.clone());
        map.save(&map_path).unwrap();

        let report = dedupe_mail(
            &store,
            &profile,
            &DedupeOptions {
                folder: Some(folder.into()),
                dry_run: false,
                backup_dir: None,
            },
        )
        .unwrap();
        assert_eq!(report.removed, 1);
        assert_eq!(report.duplicate_groups, 1);
        let left: Vec<MessageMeta> = store.list_messages(folder).unwrap();
        assert_eq!(left.len(), 2);
        assert!(left.iter().any(|m| m.id == synced && m.id != imported));
        assert!(left.iter().any(|m| m.id == unique));
        assert!(!left.iter().any(|m| m.id == imported));
        let kept = left.iter().find(|m| m.id == synced).unwrap();
        assert!(kept.flags.contains(Flags::FLAGGED));
        assert!(kept.flags.is_unread(), "kept server unread state");
        assert_eq!(kept.tags, vec!["Receipts".to_string()]);
        assert!(store.tags_of(&imported).is_empty());
        let root_backup = PathBuf::from(report.backup_dir.unwrap());
        assert!(root_backup.join("manifest.json").is_file());
        assert!(root_backup.join("acct__Inbox").join(&imported).is_file());
        assert!(!root_backup.join("acct__Inbox").join(&synced).is_file());
        // UID map still points to the surviving copy.
        let reloaded = UidMap::load(&map_path);
        assert_eq!(
            reloaded.entries.get("INBOX#1#7").map(String::as_str),
            Some(synced.as_str())
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn dry_run_changes_nothing() {
        let root = temp_dir("dry");
        let store = Store::new(root.join("Mail"));
        store.init().unwrap();
        let folder = "Inbox";
        let a = store.add_message(folder, &raw("x@y", "X"), Flags::SEEN).unwrap();
        let _b = store.add_message(folder, &raw("x@y", "X"), Flags::SEEN).unwrap();
        let profile = root.join("profile");
        std::fs::create_dir_all(&profile).unwrap();
        let report = dedupe_mail(
            &store,
            &profile,
            &DedupeOptions {
                folder: None,
                dry_run: true,
                backup_dir: None,
            },
        )
        .unwrap();
        assert_eq!(report.removed, 1);
        assert!(report.backup_dir.is_none());
        assert_eq!(store.list_messages(folder).unwrap().len(), 2);
        assert!(store.read_raw(folder, &a).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }
}
