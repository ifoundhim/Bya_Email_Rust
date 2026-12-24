// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Build the address book from the people who have written to the user:
//! every sender in received mail becomes a contact, except addresses tied
//! to spam (the Junk/Spam folders) and the user's own accounts.

use bya_core::*;
use bya_store::Store;
use std::collections::{HashMap, HashSet};

/// Normalize a mailbox address for deduplication: trimmed, lowercase,
/// no angle brackets. Returns `None` for values that are not a plausible
/// `local@domain` address.
pub fn normalize_email(raw: &str) -> Option<String> {
    let e = raw
        .trim()
        .trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'')
        .trim();
    let e = e.strip_prefix("mailto:").unwrap_or(e);
    if e.is_empty() || e.chars().any(|c| c.is_whitespace() || c == ',' || c == ';') {
        return None;
    }
    let (local, domain) = e.rsplit_once('@')?;
    if local.is_empty() || domain.is_empty() || !domain.contains('.') {
        return None;
    }
    Some(e.to_ascii_lowercase())
}

/// Clean a From display name. Returns `None` when it is empty, is just
/// the address itself, or looks like an address.
fn clean_display_name(name: Option<&str>, email: &str) -> Option<String> {
    let n = name?.trim().trim_matches(|c| c == '"' || c == '\'');
    let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
    if n.is_empty()
        || n.eq_ignore_ascii_case(email)
        || n.eq_ignore_ascii_case(&format!("<{email}>"))
        || n.contains('@')
    {
        return None;
    }
    Some(n.chars().take(120).collect())
}

fn folder_leaf(folder: &str) -> String {
    folder
        .rsplit('/')
        .next()
        .unwrap_or(folder)
        .trim()
        .to_lowercase()
}

/// Junk/Spam folders, including localized/server variants such as
/// `INBOX_Junk`, `Lixo Eletrônico` or `Spam`. Uses exact/token matching
/// so folders like `Not Spam` or `Anti-Spam Rules` are not excluded.
fn is_junk_folder(folder: &str) -> bool {
    if special_folder(folder) == Some(SpecialFolder::Junk) {
        return true;
    }
    let leaf = folder_leaf(folder);
    if matches!(
        leaf.as_str(),
        "junk"
            | "spam"
            | "lixo"
            | "lixo eletrônico"
            | "lixo eletronico"
            | "indesejado"
            | "indesejados"
            | "e-mail indesejado"
            | "email indesejado"
            | "quarentena"
            | "quarantine"
            | "bulk"
            | "bulk mail"
    ) {
        return true;
    }
    let tokens: Vec<&str> = leaf
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens
        .iter()
        .any(|t| matches!(*t, "not" | "no" | "anti" | "non" | "não" | "nao"))
    {
        return false;
    }
    tokens
        .iter()
        .any(|t| matches!(*t, "junk" | "spam" | "quarentena" | "quarantine"))
}

/// Deleted-mail folders, including localized Gmail/Outlook names
/// (`Lixeira`, `Deleted`, `Excluídos`, …).
fn is_trash_folder(folder: &str) -> bool {
    if special_folder(folder) == Some(SpecialFolder::Trash) {
        return true;
    }
    let leaf = folder_leaf(folder);
    matches!(
        leaf.as_str(),
        "lixeira" | "deleted" | "deleted mail" | "excluidos" | "excluídos" | "papelera" | "corbeille"
    )
}

/// True for folders that are not a person writing to the user: Sent,
/// Drafts, Outbox, Trash, Junk, plus duplicates/exports such as Gmail's
/// "All Mail" and Thunderbird import leftovers. Junk is handled
/// separately (its senders become the spam exclusion set).
fn is_harvestable_folder(folder: &str) -> bool {
    if matches!(
        special_folder(folder),
        Some(
            SpecialFolder::Sent
                | SpecialFolder::Drafts
                | SpecialFolder::Outbox
                | SpecialFolder::Trash
                | SpecialFolder::Junk
        )
    ) {
        return false;
    }
    if is_junk_folder(folder) || is_trash_folder(folder) {
        return false;
    }
    let leaf = folder_leaf(folder);
    if matches!(
        leaf.as_str(),
        "mailstore export"
            | "todos os e-mails"
            | "all mail"
            | "alle e-mails"
            | "tous les e-mails"
            | "todos los mensajes"
            | "inboxxxxx"
    ) || leaf.starts_with("inbox-")
    {
        return false;
    }
    true
}

/// Scan the mail store and return one contact per distinct sender of
/// received mail. Senders with any message in a Junk/Spam folder are
/// excluded, as are the user's own account addresses. The most frequent
/// non-empty display name seen for each address wins; otherwise the
/// address is used as the contact name.
pub fn harvest_sender_contacts(store: &Store, accounts: &[Account]) -> Vec<Contact> {
    let own: HashSet<String> = accounts
        .iter()
        .filter_map(|a| normalize_email(&a.email))
        .collect();
    let folders = store.list_folders().unwrap_or_default();

    // Pass 1: everyone who appears as a sender in Junk/Spam is spam, and
    // anyone whose mail the user threw in Trash is left out of autocomplete.
    let mut spam: HashSet<String> = HashSet::new();
    for folder in &folders {
        if !is_junk_folder(folder) && !is_trash_folder(folder) {
            continue;
        }
        let Ok(senders) = store.scan_folder_senders(folder) else {
            continue;
        };
        for addrs in senders {
            for a in addrs {
                if let Some(e) = normalize_email(&a.email) {
                    spam.insert(e);
                }
            }
        }
    }

    // Pass 2: count messages and display-name occurrences per sender.
    let mut msg_counts: HashMap<String, u32> = HashMap::new();
    let mut name_counts: HashMap<String, HashMap<String, u32>> = HashMap::new();
    for folder in &folders {
        if folder.trim().is_empty() || !is_harvestable_folder(folder) {
            continue;
        }
        let Ok(senders) = store.scan_folder_senders(folder) else {
            continue;
        };
        for addrs in senders {
            for a in addrs {
                let Some(email) = normalize_email(&a.email) else {
                    continue;
                };
                if own.contains(&email) || spam.contains(&email) {
                    continue;
                }
                *msg_counts.entry(email.clone()).or_insert(0) += 1;
                if let Some(name) = clean_display_name(a.name.as_deref(), &email) {
                    *name_counts
                        .entry(email)
                        .or_default()
                        .entry(name)
                        .or_insert(0) += 1;
                }
            }
        }
    }

    let mut out: Vec<Contact> = msg_counts
        .into_iter()
        .map(|(email, _)| {
            let name = name_counts
                .remove(&email)
                .and_then(|counts| {
                    counts
                        .into_iter()
                        .max_by(|a, b| {
                            a.1.cmp(&b.1)
                                .then_with(|| b.0.cmp(&a.0)) // tie: alphabetical
                        })
                        .map(|(n, _)| n)
                })
                .unwrap_or_else(|| email.clone());
            Contact {
                id: format!("mail-{email}"),
                name,
                emails: vec![email],
                phones: Vec::new(),
                org: None,
                notes: None,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.emails.cmp(&b.emails))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_email_filters_junk() {
        assert_eq!(
            normalize_email("  <Maria@Example.COM> "),
            Some("maria@example.com".into())
        );
        assert_eq!(normalize_email("mailto:a@b.co"), Some("a@b.co".into()));
        assert_eq!(normalize_email("not-an-email"), None);
        assert_eq!(normalize_email("a@b"), None);
        assert_eq!(normalize_email("a b@c.com"), None);
        assert_eq!(normalize_email(""), None);
    }

    #[test]
    fn display_name_cleanup() {
        assert_eq!(
            clean_display_name(Some("  Maria   Silva "), "maria@x.com"),
            Some("Maria Silva".into())
        );
        assert_eq!(clean_display_name(Some("maria@x.com"), "maria@x.com"), None);
        assert_eq!(clean_display_name(Some("other@x.com"), "maria@x.com"), None);
        assert_eq!(clean_display_name(None, "maria@x.com"), None);
    }

    #[test]
    fn harvest_excludes_own_and_spam_and_prefers_frequent_name() {
        let root = std::env::temp_dir().join(format!(
            "bya-contacts-test-{}-{}",
            std::process::id(),
            bya_mime::now_unix()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root);
        store.init().unwrap();
        store.create_folder(FOLDER_INBOX).unwrap();
        store.create_folder("Junk").unwrap();
        store.create_folder("Sent").unwrap();
        let raw = |from: &str, subj: &str| {
            format!(
                "From: {from}\r\nTo: me@example.com\r\nSubject: {subj}\r\n\r\nhello\r\n"
            )
        };
        store
            .add_message(FOLDER_INBOX, raw("Maria Silva <maria@x.com>", "a").as_bytes(), Flags::SEEN)
            .unwrap();
        store
            .add_message(FOLDER_INBOX, raw("Maria <maria@x.com>", "b").as_bytes(), Flags::SEEN)
            .unwrap();
        store
            .add_message(FOLDER_INBOX, raw("Joao <joao@x.com>", "c").as_bytes(), Flags::SEEN)
            .unwrap();
        store
            .add_message(FOLDER_INBOX, raw("Me <me@example.com>", "d").as_bytes(), Flags::SEEN)
            .unwrap();
        store
            .add_message("Junk", raw("Spammer <spam@bad.com>", "win").as_bytes(), Flags::SEEN)
            .unwrap();
        store
            .add_message("Junk", raw("Maria Silva <maria@x.com>", "spam").as_bytes(), Flags::SEEN)
            .unwrap();
        store
            .add_message("Sent", raw("Me <me@example.com>", "sent").as_bytes(), Flags::SEEN)
            .unwrap();
        let accounts = vec![Account {
            id: "a".into(),
            name: "Me".into(),
            email: "me@example.com".into(),
            imap: None,
            pop3: None,
            smtp: None,
            signature: None,
            sync_exclude_folders: Vec::new(),
        }];
        let contacts = harvest_sender_contacts(&store, &accounts);
        assert_eq!(contacts.len(), 1, "only Joao remains: {contacts:?}");
        assert_eq!(contacts[0].name, "Joao");
        assert_eq!(contacts[0].emails, vec!["joao@x.com"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
