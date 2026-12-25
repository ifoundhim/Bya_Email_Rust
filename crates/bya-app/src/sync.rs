// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Behaviour modelled on Mozilla Thunderbird's GetNewMessages sync
// (mailnews service layer) (MPL-2.0); see NOTICE.

//! Get Messages: IMAP (UIDVALIDITY-aware UID map + CONDSTORE flag
//! sync), POP3 (UIDL-keyed map) and CalDAV, for every account.
//!
//! One implementation for `bya sync`, the GUI's "Get Messages"
//! button and its IDLE-triggered refresh. Each account is synced under
//! an exclusive lock on `<profile>/sync/<account>.lock`, so a cron'd CLI
//! sync and the GUI never interleave writes to the same UID map (which
//! is rewritten whole on save — concurrent writers would lose entries
//! and re-download messages).

use crate::{AppError, AppResult};
use bya_core::filters::FilterRule;
use bya_core::*;
use bya_proto::{authenticate_imap, authenticate_pop3, connect_imap_timeout, connect_pop3_timeout};
use bya_store::{message_id_from_raw, normalize_message_id, Store, UidMap};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Connect/read/write timeout for sync and IDLE control connections so a
/// dead or stalled server cannot hang `sync_accounts` forever.
const SYNC_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// When CalDAV runs as part of a sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalendarSync {
    /// Mail only.
    #[default]
    Off,
    /// Accounts whose IMAP uses OAuth (Google); failures are reported
    /// as a [`SyncEvent::Calendar`] error and do not abort the sync.
    OAuthAccounts,
    /// Every selected account; the first failure aborts the sync.
    Required,
}

#[derive(Clone, Debug)]
pub struct SyncOptions {
    /// Sync mail at all (false = calendar only).
    pub mail: bool,
    /// User explicitly asked for IMAP (suppresses the POP3 fallback).
    pub explicit_imap: bool,
    /// User explicitly asked for POP3 (skips IMAP, forces POP3).
    pub explicit_pop3: bool,
    pub calendar: CalendarSync,
    /// POP3: DELE each message after it is stored locally.
    pub delete_from_server: bool,
}

impl Default for SyncOptions {
    fn default() -> Self {
        SyncOptions {
            mail: true,
            explicit_imap: false,
            explicit_pop3: false,
            calendar: CalendarSync::Off,
            delete_from_server: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailProtocol {
    Imap,
    Pop3,
}

impl std::fmt::Display for MailProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MailProtocol::Imap => "IMAP",
            MailProtocol::Pop3 => "POP3",
        })
    }
}

/// Progress, emitted as each account/protocol finishes. `Display`
/// renders the human status line both frontends show.
#[derive(Clone, Debug)]
pub enum SyncEvent {
    /// Emitted immediately before syncing one account.
    AccountStarted {
        account: String,
        /// 1-based position within the current sync run.
        index: usize,
        total: usize,
    },
    Mail {
        account: String,
        protocol: MailProtocol,
        new: usize,
        junk: usize,
        /// New messages a filter rule matched (moved, flagged, …).
        filtered: usize,
    },
    /// Newly downloaded unread messages that landed in a mail folder
    /// (after filters and junk classification), grouped by local folder.
    NewUnread {
        account: String,
        folder: String,
        message_ids: Vec<String>,
    },
    /// Non-fatal per-account sync error (other accounts keep syncing).
    Error {
        account: String,
        error: String,
    },
    Calendar {
        account: String,
        result: Result<usize, String>,
    },
}

impl std::fmt::Display for SyncEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncEvent::AccountStarted {
                account,
                index,
                total,
            } => write!(f, "Syncing {} ({}/{})…", account, index, total),
            SyncEvent::Mail {
                account,
                protocol,
                new,
                junk,
                filtered,
            } => {
                write!(f, "{} sync {}: {} new messages", protocol, account, new)?;
                match (*filtered, *junk) {
                    (0, 0) => {}
                    (0, j) => write!(f, " ({} to Junk)", j)?,
                    (n, 0) => write!(f, " ({} filtered)", n)?,
                    (n, j) => write!(f, " ({} filtered, {} to Junk)", n, j)?,
                }
                Ok(())
            }
            SyncEvent::NewUnread {
                account,
                folder,
                message_ids,
            } => write!(
                f,
                "New unread {} ({}): {}",
                account,
                folder,
                message_ids.len()
            ),
            SyncEvent::Error { account, error } => write!(f, "Error {}: {}", account, error),
            SyncEvent::Calendar {
                account,
                result: Ok(n),
            } => write!(f, "CalDAV {}: {} calendar change(s) applied", account, n),
            SyncEvent::Calendar {
                account,
                result: Err(e),
            } => write!(f, "CalDAV {}: {}", account, e),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SyncTotals {
    pub new: usize,
    pub junk: usize,
    pub filtered: usize,
}

/// Exclusive per-account sync lock; released on drop (or process exit).
pub(crate) struct AccountLock(#[allow(dead_code)] File);

pub(crate) fn lock_account(profile_dir: &Path, account_id: &str) -> AppResult<AccountLock> {
    let dir = profile_dir.join("sync");
    std::fs::create_dir_all(&dir)?;
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(format!("{}.lock", account_id)))?;
    match f.try_lock() {
        Ok(()) => Ok(AccountLock(f)),
        Err(TryLockError::WouldBlock) => Err(AppError::Locked(format!(
            "account {} is already being synced by another Bya Mail process",
            account_id
        ))),
        Err(TryLockError::Error(e)) => Err(AppError::Io(e)),
    }
}

/// Sync `accounts` (normally `profile.accounts`, or a selected subset).
/// Continues past individual account failures so one broken account
/// never blocks the remaining accounts; emits [`SyncEvent::Error`] for
/// each failure and returns an error summary at the end if any failed.
pub fn sync_accounts(
    store: &Store,
    profile_dir: &Path,
    accounts: &[Account],
    opts: &SyncOptions,
    on_event: &mut dyn FnMut(&SyncEvent),
) -> AppResult<SyncTotals> {
    let junk_filter = SpamFilter::load(profile_dir);
    let whitelist = AddressBook::load(profile_dir);
    let blocked = bya_core::JunkSenders::load(profile_dir);
    let vip = bya_core::VipSet::load(profile_dir);
    let junk = Junk {
        filter: junk_filter_enabled(profile_dir).then_some((&junk_filter, &whitelist)),
        blocked: &blocked,
        vip: &vip,
    };
    let rules = bya_core::filters::load_filters(profile_dir);
    let mut totals = SyncTotals::default();
    let mut errors: Vec<(String, String)> = Vec::new();
    let total = accounts.len();
    for (idx, acc) in accounts.iter().enumerate() {
        on_event(&SyncEvent::AccountStarted {
            account: acc.id.clone(),
            index: idx + 1,
            total,
        });
        let _lock = match lock_account(profile_dir, &acc.id) {
            Ok(l) => l,
            Err(e) => {
                let msg = e.to_string();
                on_event(&SyncEvent::Error {
                    account: acc.id.clone(),
                    error: msg.clone(),
                });
                errors.push((acc.id.clone(), msg));
                continue;
            }
        };
        let mut mail_failed = false;
        if opts.mail && !opts.explicit_pop3 {
            if let Some(cfg) = &acc.imap {
                match sync_imap(store, profile_dir, acc, cfg, junk, &rules)
                    .map_err(|e| context("IMAP", &acc.id, e))
                {
                    Ok(r) => emit_mail(&acc.id, MailProtocol::Imap, r, &mut totals, on_event),
                    Err(e) => {
                        let msg = e.to_string();
                        on_event(&SyncEvent::Error {
                            account: acc.id.clone(),
                            error: msg.clone(),
                        });
                        errors.push((acc.id.clone(), msg));
                        mail_failed = true;
                    }
                }
            }
        }
        // POP3 only as fallback when IMAP isn't configured (or POP3 was
        // asked for explicitly): both deliver the same mailbox, so
        // syncing both duplicates Inbox. See Account::should_sync_pop3.
        if !mail_failed && opts.mail && acc.should_sync_pop3(opts.explicit_imap, opts.explicit_pop3)
        {
            if let Some(cfg) = &acc.pop3 {
                match sync_pop3(
                    store,
                    profile_dir,
                    acc,
                    cfg,
                    junk,
                    &rules,
                    opts.delete_from_server,
                )
                .map_err(|e| context("POP3", &acc.id, e))
                {
                    Ok(r) => emit_mail(&acc.id, MailProtocol::Pop3, r, &mut totals, on_event),
                    Err(e) => {
                        let msg = e.to_string();
                        on_event(&SyncEvent::Error {
                            account: acc.id.clone(),
                            error: msg.clone(),
                        });
                        errors.push((acc.id.clone(), msg));
                    }
                }
            }
        }
        let calendar = match opts.calendar {
            CalendarSync::Off => false,
            // Google CalDAV only: Microsoft 365 has no CalDAV (Graph would be
            // needed), so Microsoft-signed-in accounts skip calendar sync.
            CalendarSync::OAuthAccounts => acc
                .imap
                .as_ref()
                .and_then(|c| c.oauth.as_ref())
                .is_some_and(|o| o.provider.is_google()),
            CalendarSync::Required => true,
        };
        if calendar {
            let result = bya_calendar::sync::sync_account(profile_dir, acc);
            if opts.calendar == CalendarSync::Required {
                if let Err(e) = &result {
                    let msg = format!("CalDAV sync {} failed: {}", acc.id, e);
                    on_event(&SyncEvent::Error {
                        account: acc.id.clone(),
                        error: msg.clone(),
                    });
                    errors.push((acc.id.clone(), msg));
                }
            }
            on_event(&SyncEvent::Calendar {
                account: acc.id.clone(),
                result,
            });
        }
    }
    // Drop journaled message ops whose key is now known to no
    // account and no longer present locally (POP3/local-only
    // messages, ops superseded before any IMAP sync). Only prune
    // when syncing the full profile cleanly so a subset/IDLE sync
    // or a failed account never drops another account's pending ops.
    let profile_account_ids: HashSet<String> = Profile::load(profile_dir)
        .accounts
        .into_iter()
        .map(|a| a.id)
        .collect();
    let full_profile_sync = opts.mail
        && !opts.explicit_pop3
        && profile_account_ids
            .iter()
            .all(|id| accounts.iter().any(|a| &a.id == id));
    if full_profile_sync && errors.is_empty() && !store.journal_ops().is_empty() {
        let mut known: HashSet<String> = HashSet::new();
        if let Ok(folders) = store.list_folders() {
            for f in &folders {
                if let Ok(m) = store.flags_by_key(f) {
                    known.extend(m.into_keys());
                }
            }
        }
        for acc in accounts {
            if acc.imap.is_some() {
                let m = UidMap::load(
                    &profile_dir
                        .join("sync")
                        .join(format!("{}-imap.json", acc.id)),
                );
                known.extend(m.entries.into_values());
            }
        }
        bya_store::condstore::prune_journal(store, &known);
    }
    if !errors.is_empty() {
        let summary = if errors.len() == 1 {
            errors[0].1.clone()
        } else {
            format!(
                "{} of {} account(s) failed: {}",
                errors.len(),
                accounts.len(),
                errors
                    .iter()
                    .map(|(id, e)| format!("{id} ({e})"))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        return Err(AppError::Msg(summary));
    }
    Ok(totals)
}

fn emit_mail(
    account: &str,
    protocol: MailProtocol,
    c: NewMail,
    totals: &mut SyncTotals,
    on_event: &mut dyn FnMut(&SyncEvent),
) {
    totals.new += c.new;
    totals.junk += c.junk;
    totals.filtered += c.filtered;
    on_event(&SyncEvent::Mail {
        account: account.to_string(),
        protocol,
        new: c.new,
        junk: c.junk,
        filtered: c.filtered,
    });
    for (folder, message_ids) in c.new_unread {
        if !message_ids.is_empty() {
            on_event(&SyncEvent::NewUnread {
                account: account.to_string(),
                folder,
                message_ids,
            });
        }
    }
}

fn context(kind: &str, account: &str, e: AppError) -> AppError {
    match e {
        AppError::Locked(_) => e,
        e => AppError::Msg(format!("{} sync {} failed: {}", kind, account, e)),
    }
}

fn require_password(cfg: &ServerConfig, kind: &str, acct: &str) -> AppResult<()> {
    if cfg.oauth.is_some() || cfg.password().is_some() {
        return Ok(());
    }
    Err(AppError::Msg(format!(
        "{} password for account {} unavailable: set the env var named by password_env (--password-env)",
        kind, acct
    )))
}

#[derive(Clone, Copy)]
struct Junk<'a> {
    /// Adaptive Bayesian filter + address-book whitelist; `None` when the
    /// junk-filter toggle is off. The explicit sender list still applies.
    filter: Option<(&'a SpamFilter, &'a AddressBook)>,
    blocked: &'a bya_core::JunkSenders,
    /// VIP correspondents: never filed into Junk automatically.
    vip: &'a bya_core::VipSet,
}

/// True for folders that should trigger "new mail" highlights (excludes
/// Junk, Trash, Sent, Drafts, Outbox and Archive, matching Thunderbird).
pub fn is_new_mail_folder(folder: &str) -> bool {
    !matches!(
        special_folder(folder),
        Some(
            SpecialFolder::Junk
                | SpecialFolder::Trash
                | SpecialFolder::Sent
                | SpecialFolder::Drafts
                | SpecialFolder::Outbox
                | SpecialFolder::Archive
        )
    )
}

/// Per-protocol counts of newly downloaded mail.
#[derive(Clone, Debug, Default)]
struct NewMail {
    new: usize,
    junk: usize,
    filtered: usize,
    /// Newly arrived unread message IDs keyed by their final local folder
    /// (after filters and junk classification).
    new_unread: HashMap<String, Vec<String>>,
}

/// New-mail pipeline for one just-stored message (Thunderbird order:
/// message filters first, then junk classification of whatever is
/// still in the Inbox). Only Inbox mail is filtered or classified.
fn process_new_message(
    store: &Store,
    account: &str,
    junk: Junk,
    rules: &[FilterRule],
    folder: &str,
    key: &str,
    initial_flags: Flags,
    counts: &mut NewMail,
) {
    counts.new += 1;
    let mut final_folder = folder.to_string();
    let mut final_flags = initial_flags;
    if special_folder(folder) == Some(SpecialFolder::Inbox) {
        if let Ok((plan, dest)) =
            store.apply_filters(rules, Some(account), folder, key, false, junk.vip)
        {
            if !plan.is_empty() {
                counts.filtered += 1;
            }
            final_flags = plan.apply_flags(final_flags);
            final_folder = dest;
        }
        if final_folder.eq_ignore_ascii_case(folder) {
            let filter = junk.filter.map(|(f, _)| f);
            let empty = AddressBook::default();
            let whitelist = junk.filter.map(|(_, w)| w).unwrap_or(&empty);
            if store
                .classify_new_message(filter, whitelist, junk.blocked, junk.vip, folder, key)
                .unwrap_or(false)
            {
                counts.junk += 1;
                return;
            }
        }
    }
    if final_flags.is_unread() && is_new_mail_folder(&final_folder) {
        counts
            .new_unread
            .entry(final_folder)
            .or_default()
            .push(key.to_string());
    }
}

/// Drop UID-map entries under `prefix` (`<remote>#<uidvalidity>#`)
/// whose UID is not in `present`, removing the local copy unless
/// another entry still maps to it. Local only: nothing is journaled.
/// Returns the number of entries dropped.
fn remove_vanished(
    store: &Store,
    remote: &str,
    prefix: &str,
    present: &[u32],
    uidmap: &mut UidMap,
    state: &mut bya_store::condstore::CondstoreState,
    local_locations: &mut HashMap<String, (String, Flags)>,
) -> usize {
    let present: HashSet<u32> = present.iter().copied().collect();
    let gone: Vec<(String, u32)> = uidmap
        .entries
        .keys()
        .filter_map(|k| {
            let uid = k.strip_prefix(prefix)?.parse::<u32>().ok()?;
            (!present.contains(&uid)).then(|| (k.clone(), uid))
        })
        .collect();
    for (entry, uid) in &gone {
        state.forget(remote, *uid);
        let Some(key) = uidmap.entries.remove(entry) else {
            continue;
        };
        if uidmap.entries.values().any(|v| *v == key) {
            continue;
        }
        if let Some((folder, _)) = local_locations.remove(&key) {
            let _ = store.expunge_message_local(&folder, &key);
        }
    }
    gone.len()
}

/// Local `Message-ID -> (Maildir key, local flags)` index for deduping
/// server messages against mail already present locally (for example a
/// Thunderbird import that preceded the IMAP UID map). When a folder
/// already contains duplicate copies, prefer a key referenced by the UID
/// map so an existing mapping stays valid.
fn local_message_id_index(
    store: &Store,
    folder: &str,
    preferred_keys: &HashSet<String>,
) -> HashMap<String, (String, Flags)> {
    let mut out: HashMap<String, (String, Flags, bool)> = HashMap::new();
    for m in store.list_messages(folder).unwrap_or_default() {
        let Some(mid) = m
            .message_id
            .as_deref()
            .and_then(normalize_message_id)
        else {
            continue;
        };
        let preferred = preferred_keys.contains(&m.id);
        match out.get(&mid) {
            Some((_, _, true)) => {}
            Some((_, _, false)) if preferred => {
                out.insert(mid, (m.id, m.flags, true));
            }
            Some(_) => {}
            None => {
                out.insert(mid, (m.id, m.flags, preferred));
            }
        }
    }
    out.into_iter()
        .map(|(mid, (key, flags, _))| (mid, (key, flags)))
        .collect()
}

fn sync_imap(
    store: &Store,
    profile_dir: &Path,
    acc: &Account,
    cfg: &ServerConfig,
    junk: Junk,
    rules: &[FilterRule],
) -> AppResult<NewMail> {
    require_password(cfg, "IMAP", &acc.id)?;
    let mut client = connect_imap_timeout(cfg, SYNC_IO_TIMEOUT)?;
    authenticate_imap(&mut client, cfg, profile_dir)?;
    let caps = client.capabilities().unwrap_or_default();
    let mut remote = client.list_folders_detailed()?;
    let map_path = profile_dir
        .join("sync")
        .join(format!("{}-imap.json", acc.id));
    let mut uidmap = UidMap::load(&map_path);
    let cond_path = profile_dir
        .join("sync")
        .join(format!("{}-condstore.json", acc.id));
    let mut cond_state = bya_store::condstore::CondstoreState::load(&cond_path);
    // Replay journaled folder CREATE/DELETE ops first, then refresh
    // the folder list so this same sync sees the results.
    {
        let names: Vec<String> = remote.iter().map(|(n, _)| n.clone()).collect();
        if bya_store::condstore::execute_folder_ops(
            store,
            &mut client,
            &names,
            &mut uidmap,
            &mut cond_state,
            Some(&acc.id),
        ) > 0
        {
            remote = client.list_folders_detailed()?;
        }
    }
    let remote_names: Vec<String> = remote.iter().map(|(n, _)| n.clone()).collect();
    // Current local folder of every message (filename scan), for
    // resolving journaled moves to their present location.
    let mut local_locations: HashMap<String, (String, Flags)> = HashMap::new();
    for f in store.list_folders().unwrap_or_default() {
        if let Ok(m) = store.flags_by_key(&f) {
            for (k, fl) in m {
                local_locations.insert(k, (f.clone(), fl));
            }
        }
    }
    let mut counts = NewMail::default();
    let mapped_keys: HashSet<String> = uidmap.entries.values().cloned().collect();
    // Remote → local folder names (special-use folders become the
    // local Sent/Drafts/Trash/Junk/Archive; see map_remote_folders).
    let local_names: HashMap<String, String> = map_remote_folders(&remote).into_iter().collect();
    for (rf, flags) in &remote {
        if folder_excluded(rf, &acc.sync_exclude_folders) {
            continue;
        }
        if flags.to_ascii_lowercase().contains("\\noselect") {
            continue;
        }
        let base_local = local_names
            .get(rf)
            .cloned()
            .unwrap_or_else(|| local_folder_for_remote(rf));
        let local = scoped_folder(&acc.id, &base_local);
        if !store.folder_exists(&local) {
            store.create_folder(&local)?;
        }
        let info = match client.select(rf) {
            Ok(info) => info,
            Err(e) if e.to_string().contains("NONEXISTENT") => continue,
            Err(e) => return Err(e.into()),
        };
        let prefix = format!("{}#{}#", rf, info.uidvalidity.unwrap_or(0));
        // Invalidate stale-UIDVALIDITY entries for this exact folder
        // (parse from the right so folders containing `#` never collide).
        uidmap.entries.retain(|k, _| {
            let Some((entry_rf, _)) = k.rsplit_once('#').and_then(|(rest, _)| rest.rsplit_once('#'))
            else {
                return true;
            };
            entry_rf != rf || k.starts_with(&prefix)
        });
        let mut uids = client.search_uids("ALL")?;
        // Replay journaled move/delete ops sourced from this folder
        // before anything reads the folder's UIDs again (a moved-out
        // UID would otherwise look "missing" and be re-downloaded).
        if info.read_write {
            let executed = bya_store::condstore::execute_message_ops_for(
                store,
                &mut client,
                &caps,
                &remote_names,
                rf,
                &mut uidmap,
                &mut cond_state,
                &mut local_locations,
                Some(&acc.id),
            );
            if executed > 0 {
                uids = client.search_uids("ALL")?;
            }
        }
        // Push local flag changes (e.g. read/star in the GUI) before
        // pulling server changes, so the pull cannot clobber a
        // not-yet-uploaded local toggle. Best-effort, like the pull.
        if info.read_write {
            let _ = bya_store::condstore::push_folder_flags(
                store,
                &mut client,
                rf,
                &local,
                &uidmap,
                &mut cond_state,
                info.uidvalidity.unwrap_or(0),
                &uids,
            );
            // Tags travel as IMAP keywords, diffed the same way.
            let _ = bya_store::condstore::push_folder_keywords(
                store,
                &mut client,
                rf,
                &local,
                &uidmap,
                &mut cond_state,
                &info,
                &uids,
            );
        }
        let _ = bya_store::condstore::sync_folder(
            store,
            &mut client,
            rf,
            &local,
            &mut uidmap,
            &mut cond_state,
            &uids,
            &caps,
        );
        // Server-side removals: UIDs this folder is known to hold
        // locally that the server no longer lists (deleted or moved by
        // another client, or a stale mapping) lose their local copy.
        // CONDSTORE only covers UIDs it has modseqs for, and servers
        // without CONDSTORE had no removal detection at all. Skipped
        // when the server lists no UIDs for a non-empty folder.
        if !(uids.is_empty() && info.exists > 0) {
            remove_vanished(
                store,
                rf,
                &prefix,
                &uids,
                &mut uidmap,
                &mut cond_state,
                &mut local_locations,
            );
        }
        let mut probe = prefix.clone();
        let mut missing: Vec<u32> = Vec::new();
        for u in uids {
            probe.truncate(prefix.len());
            use std::fmt::Write as _;
            let _ = write!(probe, "{}", u);
            if !uidmap.entries.contains_key(&probe) {
                missing.push(u);
            }
        }
        let uv = info.uidvalidity.unwrap_or(0);
        // Avoid downloading a body for messages already stored locally
        // (e.g. Thunderbird import before the UID map existed): fetch only
        // their Message-ID header, link the server UID to the existing
        // Maildir key, and take the server flags/keywords as baseline.
        if !missing.is_empty() {
            let local_index = local_message_id_index(store, &local, &mapped_keys);
            if !local_index.is_empty() {
                let mut matched: HashSet<u32> = HashSet::new();
                for chunk in missing.chunks(500) {
                    let fetched = client.fetch_uids(
                        chunk,
                        "(UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])",
                    )?;
                    for fm in fetched {
                        let Some(uid) = fm.uid else { continue };
                        let Some(raw) = fm.raw.as_deref() else {
                            continue;
                        };
                        let Some(mid) = message_id_from_raw(raw) else {
                            continue;
                        };
                        let Some((key, local_flags)) = local_index.get(&mid).cloned() else {
                            continue;
                        };
                        // Server flags are the baseline; keep local
                        // star/answered/draft marks so they still push.
                        let merge_bits = Flags::ANSWERED.0 | Flags::FLAGGED.0 | Flags::DRAFT.0;
                        let mut flags = fm.flags;
                        flags.insert(Flags(local_flags.0 & merge_bits));
                        if flags != local_flags {
                            let _ = store.set_flags(&local, &key, flags);
                        }
                        let kws = bya_core::tags::tag_keywords(
                            fm.keywords.iter().map(|k| k.as_str()),
                        );
                        for tag in &kws {
                            let _ = store.add_tags(&key, &[tag]);
                        }
                        cond_state.record_flags(rf, uv, uid, fm.flags);
                        cond_state.record_keywords(rf, uv, uid, &kws);
                        uidmap.entries.insert(format!("{}{}", prefix, uid), key);
                        matched.insert(uid);
                    }
                }
                if !matched.is_empty() {
                    missing.retain(|u| !matched.contains(u));
                    // Persist newly linked UIDs before the body download
                    // below, so a later failure cannot link them again.
                    uidmap.save(&map_path)?;
                    let _ = cond_state.save(&cond_path);
                }
            }
        }
        // Size prefetch (no literals), then byte-bounded batches
        // (≤8 MiB; oversized messages alone) fetched one literal at a
        // time straight into Maildir tmp/.
        let sizes: std::collections::HashMap<u32, u64> = client
            .fetch_uids(&missing, "(UID FLAGS RFC822.SIZE)")?
            .iter()
            .filter_map(|m| m.uid.map(|u| (u, m.size.unwrap_or(0))))
            .collect();
        for batch in bya_proto::batches_by_bytes(
            &missing,
            |u| sizes.get(&u).copied().unwrap_or(0),
            8 * 1024 * 1024,
        ) {
            let rf_key = rf.to_string();
            client.fetch_uids_each(
                &batch,
                "(UID FLAGS INTERNALDATE BODY.PEEK[])",
                |meta, reader| {
                    let Some(uid) = meta.uid else { return Ok(()) };
                    let key = store
                        .add_message_reader(&local, reader, meta.flags)
                        .map_err(|e| bya_proto::ProtoError::Protocol(e.to_string()))?;
                    // Server keywords become tags before filters run, so
                    // filter conditions and actions see them.
                    let kws = bya_core::tags::tag_keywords(
                        meta.keywords.iter().map(|k| k.as_str()),
                    );
                    if !kws.is_empty() {
                        let _ = store.set_tags(&key, &kws);
                    }
                    process_new_message(store, &acc.id, junk, rules, &local, &key, meta.flags, &mut counts);
                    // The flags just downloaded are the baseline a
                    // later local toggle is diffed against.
                    cond_state.record_flags(&rf_key, uv, uid, meta.flags);
                    cond_state.record_keywords(&rf_key, uv, uid, &kws);
                    uidmap.entries.insert(format!("{}{}", prefix, uid), key);
                    Ok(())
                },
            )?;
            // Persist progress after each batch so a timeout in a later
            // batch never forces re-downloading messages already stored.
            uidmap.save(&map_path)?;
            let _ = cond_state.save(&cond_path);
        }
        // Persist progress per folder so a later failure cannot force a
        // re-download of everything already synced.
        uidmap.save(&map_path)?;
        let _ = cond_state.save(&cond_path);
    }
    uidmap.save(&map_path)?;
    let _ = client.logout();
    Ok(counts)
}

fn sync_pop3(
    store: &Store,
    profile_dir: &Path,
    acc: &Account,
    cfg: &ServerConfig,
    junk: Junk,
    rules: &[FilterRule],
    delete_from_server: bool,
) -> AppResult<NewMail> {
    require_password(cfg, "POP3", &acc.id)?;
    let inbox = scoped_folder(&acc.id, FOLDER_INBOX);
    if !store.folder_exists(&inbox) {
        store.create_folder(&inbox)?;
    }
    let map_path = profile_dir
        .join("sync")
        .join(format!("{}-pop3.json", acc.id));
    let mut uidmap = UidMap::load(&map_path);
    let mut client = connect_pop3_timeout(cfg, SYNC_IO_TIMEOUT)?;
    authenticate_pop3(&mut client, cfg, profile_dir)?;
    let uidls = client.uidl()?;
    let mut counts = NewMail::default();
    let preferred_keys: HashSet<String> = uidmap.entries.values().cloned().collect();
    let mut local_index = local_message_id_index(store, &inbox, &preferred_keys);
    let mut since_save = 0usize;
    let res: AppResult<NewMail> = (|| {
        for (num, uidl) in &uidls {
            if uidmap.entries.contains_key(uidl) {
                continue;
            }
            let raw = client.retr(*num)?;
            if let Some(mid) = message_id_from_raw(&raw) {
                if let Some((key, _flags)) = local_index.get(&mid).cloned() {
                    // Already imported/stored locally: map this UIDL to the
                    // existing message instead of adding a duplicate file.
                    uidmap.entries.insert(uidl.clone(), key);
                    since_save += 1;
                    if since_save >= 25 {
                        uidmap.save(&map_path)?;
                        since_save = 0;
                    }
                    if delete_from_server && !mid.is_empty() {
                        let _ = client.dele(*num);
                    }
                    continue;
                }
            }
            let key = store.add_message(&inbox, &raw, Flags::default())?;
            if let Some(mid) = message_id_from_raw(&raw) {
                local_index.insert(mid, (key.clone(), Flags::default()));
            }
            process_new_message(
                store,
                &acc.id,
                junk,
                rules,
                &inbox,
                &key,
                Flags::default(),
                &mut counts,
            );
            uidmap.entries.insert(uidl.clone(), key);
            since_save += 1;
            if since_save >= 25 {
                uidmap.save(&map_path)?;
                since_save = 0;
            }
            if delete_from_server {
                let _ = client.dele(*num);
            }
        }
        Ok(counts)
    })();
    let _ = uidmap.save(&map_path);
    let _ = client.quit();
    res
}

/// Event sent from the background IMAP IDLE watcher to the GUI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdleEvent {
    /// An IDLE session is established on the account's INBOX.
    Active(String),
    /// The account has no active IDLE session (unsupported server,
    /// connection loss, missing credentials or watcher disabled).
    Inactive(String),
    /// The server reported a mailbox change; sync only this account.
    Update(String),
}

/// Background IMAP IDLE watcher (INBOX only): spawns one lightweight
/// thread per IMAP account so IDLE on a quiet account never blocks push
/// alerts on the other accounts. Reports which accounts have an active
/// push session and which account received a mailbox update. Exits when
/// `stop` is set or `tx` is dropped.
pub fn watch_imap(
    profile_dir: &Path,
    profile: &Profile,
    tx: std::sync::mpsc::Sender<IdleEvent>,
    stop: Arc<AtomicBool>,
) {
    let accounts: Vec<Account> = profile
        .accounts
        .iter()
        .filter(|a| a.imap.is_some())
        .cloned()
        .collect();
    if accounts.is_empty() {
        return;
    }
    let mut handles = Vec::with_capacity(accounts.len());
    for (idx, acc) in accounts.into_iter().enumerate() {
        let dir = profile_dir.to_path_buf();
        let tx = tx.clone();
        let stop = stop.clone();
        handles.push(std::thread::spawn(move || {
            // Stagger initial connects so dozens of accounts don't burst together.
            if idx > 0 {
                let stagger = std::time::Duration::from_millis((idx as u64) * 300);
                if sleep_interruptible(stagger, &stop) {
                    return;
                }
            }
            let Some(cfg) = &acc.imap else { return };
            let mut active = false;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                // Accounts without credentials yet: sleep quietly instead of hammering.
                if cfg.oauth.is_none() && cfg.password().is_none() {
                    if active {
                        active = false;
                        if tx.send(IdleEvent::Inactive(acc.id.clone())).is_err() {
                            return;
                        }
                    }
                    if sleep_interruptible(std::time::Duration::from_secs(300), &stop) {
                        return;
                    }
                    continue;
                }
                let Ok(mut client) = connect_imap_timeout(cfg, SYNC_IO_TIMEOUT) else {
                    if active {
                        active = false;
                        if tx.send(IdleEvent::Inactive(acc.id.clone())).is_err() {
                            return;
                        }
                    }
                    if sleep_interruptible(std::time::Duration::from_secs(60), &stop) {
                        return;
                    }
                    continue;
                };
                if authenticate_imap(&mut client, cfg, &dir).is_err() {
                    let _ = client.logout();
                    if active {
                        active = false;
                        if tx.send(IdleEvent::Inactive(acc.id.clone())).is_err() {
                            return;
                        }
                    }
                    if sleep_interruptible(std::time::Duration::from_secs(120), &stop) {
                        return;
                    }
                    continue;
                }
                let caps = client.capabilities().unwrap_or_default();
                if !caps.iter().any(|c| c.eq_ignore_ascii_case("IDLE")) {
                    let _ = client.logout();
                    // No IDLE support on this server: rely on interval sync.
                    let _ = tx.send(IdleEvent::Inactive(acc.id.clone()));
                    return;
                }
                if client.select("INBOX").is_err() {
                    let _ = client.logout();
                    if active {
                        active = false;
                        if tx.send(IdleEvent::Inactive(acc.id.clone())).is_err() {
                            return;
                        }
                    }
                    if sleep_interruptible(std::time::Duration::from_secs(60), &stop) {
                        return;
                    }
                    continue;
                }
                if !active {
                    if tx.send(IdleEvent::Active(acc.id.clone())).is_err() {
                        let _ = client.logout();
                        return;
                    }
                    active = true;
                }
                // Keep the authenticated INBOX session alive across
                // mailbox updates and server keepalives instead of
                // reconnecting and re-authenticating every cycle.
                loop {
                    if stop.load(Ordering::Relaxed) {
                        let _ = client.logout();
                        return;
                    }
                    match client.idle_interruptible(Duration::from_secs(25 * 60), Some(&stop)) {
                        Ok(lines) if lines.iter().any(|l| is_idle_mailbox_update(l)) => {
                            if tx.send(IdleEvent::Update(acc.id.clone())).is_err() {
                                let _ = client.logout();
                                return;
                            }
                        }
                        Ok(_) => {
                            // Keepalive or renewal timeout: stay connected and re-IDLE.
                        }
                        Err(_) => {
                            let _ = client.logout();
                            if active {
                                active = false;
                                if tx.send(IdleEvent::Inactive(acc.id.clone())).is_err() {
                                    return;
                                }
                            }
                            if sleep_interruptible(std::time::Duration::from_secs(30), &stop) {
                                return;
                            }
                            break;
                        }
                    }
                }
            }
        }));
    }
    drop(tx);
    for h in handles {
        let _ = h.join();
    }
}

/// True for untagged IMAP IDLE lines that indicate a mailbox change
/// worth syncing (ignores keepalives like `* OK Still here`).
fn is_idle_mailbox_update(line: &str) -> bool {
    let mut parts = line.trim().split_whitespace();
    if parts.next() != Some("*") {
        return false;
    }
    let Some(first) = parts.next() else {
        return false;
    };
    if first.eq_ignore_ascii_case("VANISHED") {
        return true;
    }
    if first.bytes().all(|b| b.is_ascii_digit()) {
        if let Some(kind) = parts.next() {
            return kind.eq_ignore_ascii_case("EXISTS")
                || kind.eq_ignore_ascii_case("RECENT")
                || kind.eq_ignore_ascii_case("EXPUNGE")
                || kind.eq_ignore_ascii_case("FETCH");
        }
    }
    false
}

fn sleep_interruptible(dur: std::time::Duration, stop: &AtomicBool) -> bool {
    let step = std::time::Duration::from_secs(1);
    let mut remaining = dur;
    while !remaining.is_zero() {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let s = remaining.min(step);
        std::thread::sleep(s);
        remaining = remaining.saturating_sub(s);
    }
    stop.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanished_uids_drop_mapping_and_local_copy() {
        let root = std::env::temp_dir().join(format!("bya-app-vanish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root);
        store.init().unwrap();
        let raw = |s: &str| format!("From: a@x\r\nSubject: {}\r\n\r\nbody\r\n", s).into_bytes();
        let kept = store
            .add_message("Trash", &raw("kept"), Flags::default())
            .unwrap();
        let stale = store
            .add_message("Trash", &raw("stale"), Flags::default())
            .unwrap();
        let shared = store
            .add_message("Trash", &raw("shared"), Flags::default())
            .unwrap();
        let mut uidmap = UidMap::default();
        uidmap
            .entries
            .insert("[Gmail]/Trash#2#10".into(), kept.clone());
        // A wrong (source) UID recorded by the old COPYUID parsing.
        uidmap
            .entries
            .insert("[Gmail]/Trash#2#830".into(), stale.clone());
        // Gone here, but the same local message is still mapped elsewhere.
        uidmap
            .entries
            .insert("[Gmail]/Trash#2#831".into(), shared.clone());
        uidmap
            .entries
            .insert("[Gmail]/Trash#2#11".into(), shared.clone());
        uidmap.entries.insert("INBOX#1#830".into(), "other".into());
        let mut locations: HashMap<String, (String, Flags)> = HashMap::new();
        for k in [&kept, &stale, &shared] {
            locations.insert(k.clone(), ("Trash".into(), Flags::default()));
        }
        let mut state = bya_store::condstore::CondstoreState::default();
        let n = remove_vanished(
            &store,
            "[Gmail]/Trash",
            "[Gmail]/Trash#2#",
            &[10, 11],
            &mut uidmap,
            &mut state,
            &mut locations,
        );
        assert_eq!(n, 2);
        assert!(!uidmap.entries.contains_key("[Gmail]/Trash#2#830"));
        assert!(
            uidmap.entries.contains_key("INBOX#1#830"),
            "other folders untouched"
        );
        let left: Vec<String> = store
            .list_messages("Trash")
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(left.contains(&kept) && left.contains(&shared) && !left.contains(&stale));
        assert!(
            store.journal_ops().is_empty(),
            "local-only: nothing journaled"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn account_lock_is_exclusive_and_released_on_drop() {
        let dir = std::env::temp_dir().join(format!("bya-app-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = lock_account(&dir, "acct").expect("first lock");
        match lock_account(&dir, "acct") {
            Err(AppError::Locked(_)) => {}
            other => panic!("second lock should be refused, got {:?}", other.map(|_| ())),
        }
        // Other accounts are independent.
        let _other = lock_account(&dir, "other").expect("independent account");
        drop(first);
        lock_account(&dir, "acct").expect("re-lock after release");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_lines_match_cli_output() {
        let e = SyncEvent::AccountStarted {
            account: "a".into(),
            index: 2,
            total: 5,
        };
        assert_eq!(e.to_string(), "Syncing a (2/5)…");
        let e = SyncEvent::Mail {
            account: "a".into(),
            protocol: MailProtocol::Imap,
            new: 3,
            junk: 1,
            filtered: 0,
        };
        assert_eq!(e.to_string(), "IMAP sync a: 3 new messages (1 to Junk)");
        let e = SyncEvent::Mail {
            account: "a".into(),
            protocol: MailProtocol::Pop3,
            new: 3,
            junk: 1,
            filtered: 2,
        };
        assert_eq!(
            e.to_string(),
            "POP3 sync a: 3 new messages (2 filtered, 1 to Junk)"
        );
        let e = SyncEvent::Calendar {
            account: "a".into(),
            result: Ok(2),
        };
        assert_eq!(e.to_string(), "CalDAV a: 2 calendar change(s) applied");
        let e = SyncEvent::NewUnread {
            account: "a".into(),
            folder: "a/Inbox".into(),
            message_ids: vec!["1".into(), "2".into()],
        };
        assert_eq!(e.to_string(), "New unread a (a/Inbox): 2");
        let e = SyncEvent::Error {
            account: "b".into(),
            error: "auth failed".into(),
        };
        assert_eq!(e.to_string(), "Error b: auth failed");
    }

    #[test]
    fn local_message_id_index_prefers_uid_mapped_copy() {
        let root = std::env::temp_dir().join(format!("bya-app-idindex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root);
        store.init().unwrap();
        let raw = b"From: a@x\r\nMessage-ID: <same@x>\r\nSubject: hi\r\n\r\nbody\r\n";
        let imported = store
            .add_message("Inbox", raw, Flags::SEEN)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let synced = store
            .add_message("Inbox", raw, Flags::default())
            .unwrap();
        let mut preferred = HashSet::new();
        preferred.insert(synced.clone());
        let idx = local_message_id_index(&store, "Inbox", &preferred);
        let (key, flags) = idx.get("same@x").expect("indexed by Message-ID");
        assert_eq!(key, &synced);
        assert!(flags.is_unread());
        // Without a preferred key it still returns one existing copy.
        let idx2 = local_message_id_index(&store, "Inbox", &HashSet::new());
        assert!(idx2.contains_key("same@x"));
        assert_ne!(imported, synced);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_filter_ignores_keepalives() {
        assert!(is_idle_mailbox_update("* 42 EXISTS"));
        assert!(is_idle_mailbox_update("* 1 recent"));
        assert!(is_idle_mailbox_update("* 3 EXPUNGE"));
        assert!(is_idle_mailbox_update("* 7 FETCH (FLAGS (\\Seen))"));
        assert!(is_idle_mailbox_update("* VANISHED (EARLIER) 1:5"));
        assert!(!is_idle_mailbox_update("* OK Still here"));
        assert!(!is_idle_mailbox_update("* OK [HIGHESTMODSEQ 99]"));
        assert!(!is_idle_mailbox_update("* BYE Logging out"));
        assert!(!is_idle_mailbox_update("* NO temporary"));
        assert!(!is_idle_mailbox_update("a1 OK IDLE terminated"));
    }

    #[test]
    fn watch_imap_reports_active_and_update_events() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            writer
                .write_all(b"* OK [CAPABILITY IMAP4rev1 IDLE] ready\r\n")
                .unwrap();
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let (tag, rest) = line.trim_end().split_once(' ').unwrap();
                let cmd = rest.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                match cmd.as_str() {
                    "CAPABILITY" => {
                        writer
                            .write_all(
                                format!(
                                    "* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK CAPABILITY completed\r\n"
                                )
                                .as_bytes(),
                            )
                            .unwrap();
                    }
                    "LOGIN" => {
                        writer
                            .write_all(format!("{tag} OK LOGIN completed\r\n").as_bytes())
                            .unwrap();
                    }
                    "SELECT" => {
                        writer
                            .write_all(
                                format!(
                                    "* 0 EXISTS\r\n* 0 RECENT\r\n* OK [UIDVALIDITY 1] UIDs valid\r\n{tag} OK [READ-WRITE] SELECT completed\r\n"
                                )
                                .as_bytes(),
                            )
                            .unwrap();
                    }
                    "IDLE" => {
                        writer.write_all(b"+ idling\r\n").unwrap();
                        std::thread::sleep(Duration::from_millis(100));
                        writer.write_all(b"* 1 EXISTS\r\n").unwrap();
                        let mut done = String::new();
                        reader.read_line(&mut done).unwrap();
                        assert!(done.trim().eq_ignore_ascii_case("DONE"));
                        writer
                            .write_all(format!("{tag} OK IDLE terminated\r\n").as_bytes())
                            .unwrap();
                    }
                    "LOGOUT" => {
                        writer
                            .write_all(format!("* BYE bye\r\n{tag} OK LOGOUT completed\r\n").as_bytes())
                            .unwrap();
                        break;
                    }
                    _ => {
                        writer
                            .write_all(format!("{tag} OK completed\r\n").as_bytes())
                            .unwrap();
                    }
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("bya-idle-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env_key = format!("BYA_IDLE_TEST_PW_{}", std::process::id());
        std::env::set_var(&env_key, "secret");
        let profile = Profile {
            accounts: vec![Account {
                id: "idle-test".into(),
                name: "IDLE Test".into(),
                email: "ana@test".into(),
                imap: Some(ServerConfig {
                    host: "127.0.0.1".into(),
                    port,
                    security: Security::Plain,
                    username: "ana@test".into(),
                    password_env: Some(env_key),
                    password_keychain: None,
                    oauth: None,
                }),
                pop3: None,
                smtp: None,
                signature: None,
                sync_exclude_folders: Vec::new(),
            }],
        };
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let dir_bg = dir.clone();
        let watcher = std::thread::spawn(move || watch_imap(&dir_bg, &profile, tx, stop_bg));

        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first, IdleEvent::Active("idle-test".into()));
        let second = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(second, IdleEvent::Update("idle-test".into()));
        stop.store(true, Ordering::Relaxed);
        watcher.join().unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_mail_folder_excludes_non_inbox_specials() {
        assert!(is_new_mail_folder("acct/Inbox"));
        assert!(is_new_mail_folder("acct/Work"));
        assert!(!is_new_mail_folder("acct/Junk"));
        assert!(!is_new_mail_folder("acct/Spam"));
        assert!(!is_new_mail_folder("acct/Trash"));
        assert!(!is_new_mail_folder("acct/Sent"));
        assert!(!is_new_mail_folder("acct/Drafts"));
        assert!(!is_new_mail_folder("acct/Archive"));
    }
}
