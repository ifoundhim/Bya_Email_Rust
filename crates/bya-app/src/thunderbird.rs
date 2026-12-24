// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Behaviour modelled on Mozilla Thunderbird's profile layout
// (profiles.ini + prefs.js, ImapMail/mbox local folders) (MPL-2.0).

//! Import accounts and local mail from a Thunderbird profile.
//!
//! Accounts are read from `profiles.ini` + `prefs.js` (IMAP/POP3/SMTP
//! servers, identities) and written to Bya Mail's `accounts.json`.
//! Passwords are never copied: password accounts get a Keychain item
//! name (the account email, service `bya`) and OAuth2 accounts get an
//! OAuth config so the user can sign in. Local mailboxes (Thunderbird
//! mbox files under `ImapMail/` and `Mail/`) are streamed into Bya
//! Mail's Maildir, one message at a time, with a resumable marker in
//! `<profile>/thunderbird-import.json` so an interrupted import does
//! not duplicate messages.

use crate::AppResult;
use bya_core::*;
use bya_store::Store;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
enum PrefVal {
    Str(String),
    Int(i64),
    Bool(bool),
}

type Prefs = HashMap<String, PrefVal>;

fn prefs_str<'a>(p: &'a Prefs, key: &str) -> Option<&'a str> {
    match p.get(key) {
        Some(PrefVal::Str(s)) => Some(s.as_str()),
        _ => None,
    }
}
fn prefs_int(p: &Prefs, key: &str) -> Option<i64> {
    match p.get(key) {
        Some(PrefVal::Int(i)) => Some(*i),
        _ => None,
    }
}

fn scan_pref_string(s: &str) -> Option<(String, &str)> {
    let mut it = s.char_indices();
    let (_, first) = it.next()?;
    if first != '"' {
        return None;
    }
    let mut out = String::new();
    let mut chars = it.peekable();
    while let Some((idx, c)) = chars.next() {
        if c == '"' {
            return Some((out, &s[idx + 1..]));
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some((_, esc)) = chars.next() else {
            return None;
        };
        match esc {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'x' => {
                let mut h = String::new();
                for _ in 0..2 {
                    if let Some((_, d)) = chars.next() {
                        h.push(d);
                    }
                }
                if let Ok(v) = u8::from_str_radix(&h, 16) {
                    out.push(v as char);
                }
            }
            'u' => {
                let mut h = String::new();
                for _ in 0..4 {
                    if let Some((_, d)) = chars.next() {
                        h.push(d);
                    }
                }
                if let Ok(v) = u32::from_str_radix(&h, 16) {
                    if let Some(ch) = char::from_u32(v) {
                        out.push(ch);
                    }
                }
            }
            other => out.push(other),
        }
    }
    None
}

/// Parse `user_pref("key", value);` lines into a map, skipping JS `//`
/// line comments and `/* ... */` block comments.
fn parse_prefs(text: &str) -> Prefs {
    let mut map = HashMap::new();
    let stripped = strip_js_comments(text);
    let mut rest = stripped.as_str();
    while let Some(pos) = rest.find("user_pref(") {
        rest = &rest[pos + "user_pref(".len()..];
        let trimmed = rest.trim_start();
        let Some((key, after)) = scan_pref_string(trimmed) else {
            continue;
        };
        let after = after.trim_start();
        let Some(after) = after.strip_prefix(',') else {
            continue;
        };
        let after = after.trim_start();
        let val = if after.starts_with('"') {
            scan_pref_string(after).map(|(v, _)| PrefVal::Str(v))
        } else if let Some(a) = after.strip_prefix("true") {
            let _ = a;
            Some(PrefVal::Bool(true))
        } else if let Some(a) = after.strip_prefix("false") {
            let _ = a;
            Some(PrefVal::Bool(false))
        } else {
            let digits: String = after
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            digits.parse::<i64>().ok().map(PrefVal::Int)
        };
        if let Some(v) = val {
            map.insert(key, v);
        }
    }
    map
}

fn strip_js_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0;
    let mut in_str: Option<u8> = None;
    while i < b.len() {
        if let Some(q) = in_str {
            out.push(b[i] as char);
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i] as char);
            } else if b[i] == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            in_str = Some(b[i]);
            out.push(b[i] as char);
            i += 1;
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}

fn read_prefs(profile_dir: &Path) -> Prefs {
    let mut prefs = Prefs::new();
    // user.js overrides prefs.js, like Thunderbird.
    for name in ["prefs.js", "user.js"] {
        if let Ok(text) = std::fs::read(profile_dir.join(name)) {
            let text = String::from_utf8_lossy(&text);
            for (k, v) in parse_prefs(&text) {
                prefs.insert(k, v);
            }
        }
    }
    prefs
}

#[derive(Debug, Default)]
struct IniSection {
    name: String,
    keys: HashMap<String, String>,
}

fn parse_ini(text: &str) -> Vec<IniSection> {
    let mut sections: Vec<IniSection> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            sections.push(IniSection {
                name: inner.trim().to_string(),
                keys: HashMap::new(),
            });
            continue;
        }
        if let (Some(sec), Some((k, v))) = (sections.last_mut(), line.split_once('=')) {
            sec.keys.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    sections
}

fn resolve_profile_candidate(base: &Path, raw: &str, is_relative: bool) -> Option<PathBuf> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    let path = if is_relative || !path.is_absolute() {
        base.join(path)
    } else {
        path
    };
    path.is_dir().then_some(path)
}

fn profile_from_ini(ini_path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(ini_path).ok()?;
    let sections = parse_ini(&text);
    let base = ini_path.parent()?;
    // [Install…] Default is the profile Thunderbird opens.
    for sec in &sections {
        if sec.name.starts_with("Install") {
            if let Some(p) = sec.keys.get("Default") {
                if let Some(path) = resolve_profile_candidate(
                    base,
                    p,
                    p.starts_with('.') || !Path::new(p).is_absolute(),
                ) {
                    return Some(path);
                }
            }
        }
    }
    // Then a profile marked Default=1.
    for sec in &sections {
        if sec.name.starts_with("Profile")
            && sec.keys.get("Default").map(|v| v == "1").unwrap_or(false)
        {
            if let Some(p) = sec.keys.get("Path") {
                let rel = sec.keys.get("IsRelative").map(|v| v != "0").unwrap_or(true);
                if let Some(path) = resolve_profile_candidate(base, p, rel) {
                    return Some(path);
                }
            }
        }
    }
    for sec in &sections {
        if sec.name.starts_with("Profile") {
            if let Some(p) = sec.keys.get("Path") {
                let rel = sec.keys.get("IsRelative").map(|v| v != "0").unwrap_or(true);
                if let Some(path) = resolve_profile_candidate(base, p, rel) {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Default Thunderbird `profiles.ini` on this platform.
pub fn default_profiles_ini() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(|a| PathBuf::from(a).join("Thunderbird").join("profiles.ini"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Thunderbird/profiles.ini"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".thunderbird/profiles.ini"))
    }
}

/// Locate a Thunderbird profile: an explicit profile directory or
/// profiles.ini path, or the platform default `profiles.ini`.
pub fn find_profile(source: Option<&Path>) -> Option<PathBuf> {
    match source {
        Some(p) => {
            if p.is_dir() {
                if p.join("prefs.js").is_file() || p.join("profiles.ini").is_file() {
                    if p.join("prefs.js").is_file() {
                        return Some(p.to_path_buf());
                    }
                    return profile_from_ini(&p.join("profiles.ini"));
                }
                None
            } else if p.is_file() {
                profile_from_ini(p)
            } else {
                None
            }
        }
        None => {
            let ini = default_profiles_ini()?;
            if !ini.is_file() {
                return None;
            }
            profile_from_ini(&ini)
        }
    }
}

fn default_port(kind: &str, sec: Security) -> u16 {
    match (kind, sec) {
        ("imap", Security::Tls) => 993,
        ("imap", _) => 143,
        ("pop3", Security::Tls) => 995,
        ("pop3", _) => 110,
        ("smtp", Security::Tls) => 465,
        ("smtp", Security::StartTls) => 587,
        _ => 25,
    }
}

fn security_from_socket(v: Option<i64>, kind: &str, port: u16) -> Security {
    match v {
        Some(3) => Security::Tls,
        Some(2) => Security::StartTls,
        Some(_) => Security::Plain,
        None => {
            if matches!((kind, port), ("imap", 993) | ("pop3", 995) | ("smtp", 465)) {
                Security::Tls
            } else if kind == "smtp" && port == 587 {
                Security::StartTls
            } else {
                Security::Plain
            }
        }
    }
}

fn oauth_config(host: &str) -> OAuthConfig {
    let provider = OAuthProvider::for_host(host);
    OAuthConfig {
        provider,
        client_id: String::new(),
        client_secret_env: bya_proto::oauth::default_secret_env(provider).to_string(),
    }
}

fn server_config(prefs: &Prefs, server_id: &str, kind: &str, email: &str) -> Option<ServerConfig> {
    let p = |attr: &str| format!("mail.server.{}.{}", server_id, attr);
    let host = prefs_str(prefs, &p("hostname"))?.trim().to_string();
    if host.is_empty() {
        return None;
    }
    let username = prefs_str(prefs, &p("userName"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| email.to_string());
    let socket = prefs_int(prefs, &p("socketType"));
    let port_raw = prefs_int(prefs, &p("port")).and_then(|v| u16::try_from(v).ok());
    let sec = security_from_socket(
        socket,
        kind,
        port_raw.unwrap_or_else(|| default_port(kind, Security::Tls)),
    );
    let port = port_raw.unwrap_or_else(|| default_port(kind, sec));
    let auth = prefs_int(prefs, &p("authMethod"));
    let (oauth, password_keychain) = if auth == Some(10) {
        (Some(oauth_config(&host)), None)
    } else {
        (None, Some(email.to_string()))
    };
    Some(ServerConfig {
        host,
        port,
        security: sec,
        username,
        password_env: None,
        password_keychain,
        oauth,
    })
}

fn smtp_config(prefs: &Prefs, smtp_id: &str, email: &str) -> Option<ServerConfig> {
    let p = |attr: &str| format!("mail.smtpserver.{}.{}", smtp_id, attr);
    let host = prefs_str(prefs, &p("hostname"))?.trim().to_string();
    if host.is_empty() {
        return None;
    }
    let username = prefs_str(prefs, &p("username"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| email.to_string());
    let socket = prefs_int(prefs, &p("try_ssl")).or_else(|| prefs_int(prefs, &p("socketType")));
    let port_raw = prefs_int(prefs, &p("port")).and_then(|v| u16::try_from(v).ok());
    let sec = security_from_socket(
        socket,
        "smtp",
        port_raw.unwrap_or_else(|| default_port("smtp", Security::StartTls)),
    );
    let port = port_raw.unwrap_or_else(|| default_port("smtp", sec));
    let auth = prefs_int(prefs, &p("authMethod"));
    let (oauth, password_keychain) = if auth == Some(10) {
        (Some(oauth_config(&host)), None)
    } else {
        (None, Some(email.to_string()))
    };
    Some(ServerConfig {
        host,
        port,
        security: sec,
        username,
        password_env: None,
        password_keychain,
        oauth,
    })
}

fn natural_server_key(key: &str) -> (String, u64) {
    let digits: String = key
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let prefix = key
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .to_string();
    (prefix, digits.parse().unwrap_or(0))
}

fn account_base_id(email: &str) -> String {
    let local = email
        .split('@')
        .next()
        .unwrap_or("account")
        .trim()
        .to_ascii_lowercase();
    let cleaned: String = local
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-');
    if cleaned.is_empty() {
        "account".to_string()
    } else {
        cleaned.to_string()
    }
}

fn unique_account_id(profile: &Profile, email: &str) -> String {
    if let Some(a) = profile
        .accounts
        .iter()
        .find(|a| a.email.eq_ignore_ascii_case(email))
    {
        return a.id.clone();
    }
    let base = account_base_id(email);
    let taken = |id: &str| profile.accounts.iter().any(|a| a.id == id);
    if !taken(&base) {
        return base;
    }
    let domain = email
        .split('@')
        .nth(1)
        .and_then(|d| d.split('.').next())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !domain.is_empty() {
        let cand = format!("{}-{}", base, domain);
        if !taken(&cand) {
            return cand;
        }
    }
    let mut n = 2u32;
    loop {
        let cand = format!("{}-{}", base, n);
        if !taken(&cand) {
            return cand;
        }
        n += 1;
    }
}

struct MailRoot {
    path: PathBuf,
    /// Owning account email; `None` is Thunderbird's Local Folders.
    owner: Option<String>,
}

struct ParsedAccounts {
    accounts: Vec<Account>,
    /// Local mail roots with their owning account (email) for mailbox import.
    mail_roots: Vec<MailRoot>,
}

fn resolve_mail_root(profile_dir: &Path, prefs: &Prefs, server_id: &str) -> Option<PathBuf> {
    let key = format!("mail.server.{}.directory-rel", server_id);
    if let Some(rel) = prefs_str(prefs, &key) {
        let rest = rel
            .strip_prefix("[ProfD]")
            .map(|r| r.trim_start_matches(['/', '\\']))
            .unwrap_or(rel);
        let cand = profile_dir.join(rest);
        if cand.is_dir() {
            // Only accept directories inside the Thunderbird profile.
            if let (Ok(c), Ok(p)) = (
                std::fs::canonicalize(&cand),
                std::fs::canonicalize(profile_dir),
            ) {
                if c.starts_with(&p) {
                    return Some(cand);
                }
            }
        }
    }
    let key = format!("mail.server.{}.directory", server_id);
    if let Some(dir) = prefs_str(prefs, &key) {
        let cand = PathBuf::from(dir);
        if cand.is_dir() {
            if let (Ok(c), Ok(p)) = (
                std::fs::canonicalize(&cand),
                std::fs::canonicalize(profile_dir),
            ) {
                if c.starts_with(&p) {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn parse_accounts(profile_dir: &Path) -> ParsedAccounts {
    let prefs = read_prefs(profile_dir);
    let mut account_names: Vec<String> = prefs
        .keys()
        .filter_map(|k| {
            let rest = k.strip_prefix("mail.account.")?;
            let (name, attr) = rest.rsplit_once('.')?;
            (attr == "server").then_some(name.to_string())
        })
        .collect();
    account_names.sort_by_key(|n| natural_server_key(n));
    account_names.dedup();
    let empty_profile = Profile::default();
    let mut accounts: Vec<Account> = Vec::new();
    let mut seen_emails: HashSet<String> = HashSet::new();
    let mut mail_roots: Vec<MailRoot> = Vec::new();
    for acct in &account_names {
        let Some(server_id) = prefs_str(&prefs, &format!("mail.account.{}.server", acct)) else {
            continue;
        };
        let kind = prefs_str(&prefs, &format!("mail.server.{}.type", server_id)).unwrap_or("");
        let ident_ids: Vec<String> =
            prefs_str(&prefs, &format!("mail.account.{}.identities", acct))
                .map(|s| {
                    s.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
        // Pick the first identity with an email address.
        let mut identity: Option<(String, String, Option<String>)> = None;
        for id in &ident_ids {
            let email = prefs_str(&prefs, &format!("mail.identity.{}.useremail", id))
                .unwrap_or("")
                .trim()
                .to_string();
            if !email.is_empty() {
                let full_name = prefs_str(&prefs, &format!("mail.identity.{}.fullName", id))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let smtp = prefs_str(&prefs, &format!("mail.identity.{}.smtpServer", id))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                identity = Some((email, full_name, smtp));
                break;
            }
        }
        let Some((email, full_name, smtp_id)) = identity else {
            if kind == "none" {
                if let Some(root) = resolve_mail_root(profile_dir, &prefs, server_id) {
                    mail_roots.push(MailRoot { path: root, owner: None });
                }
            }
            continue;
        };
        if kind == "none" {
            if let Some(root) = resolve_mail_root(profile_dir, &prefs, server_id) {
                mail_roots.push(MailRoot { path: root, owner: None });
            }
            continue;
        }
        if kind != "imap" && kind != "pop3" {
            continue;
        }
        if let Some(root) = resolve_mail_root(profile_dir, &prefs, server_id) {
            mail_roots.push(MailRoot {
                path: root,
                owner: Some(email.clone()),
            });
        }
        if seen_emails.contains(&email.to_ascii_lowercase()) {
            continue;
        }
        let server = server_config(&prefs, server_id, kind, &email);
        if server.is_none() {
            continue;
        }
        let smtp = smtp_id
            .as_deref()
            .and_then(|id| smtp_config(&prefs, id, &email));
        let name = if !full_name.is_empty() {
            full_name
        } else {
            prefs_str(&prefs, &format!("mail.server.{}.name", server_id))
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let name = if name.is_empty() { email.clone() } else { name };
        // Track ids so multiple imported accounts in one run get unique ids.
        let mut tmp = empty_profile.clone();
        tmp.accounts = accounts.clone();
        let id = unique_account_id(&tmp, &email);
        seen_emails.insert(email.to_ascii_lowercase());
        accounts.push(Account {
            id,
            name,
            email: email.clone(),
            imap: if kind == "imap" { server.clone() } else { None },
            pop3: if kind == "pop3" { server } else { None },
            smtp,
            signature: None,
            sync_exclude_folders: Vec::new(),
        });
    }
    // Fallback mail roots from the profile layout itself.
    for sub in ["ImapMail", "Mail"] {
        let dir = profile_dir.join(sub);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    mail_roots.push(MailRoot { path: p, owner: None });
                }
            }
        }
    }
    // Deduplicate roots (canonicalize when possible).
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut roots: Vec<MailRoot> = Vec::new();
    for r in mail_roots {
        let key = std::fs::canonicalize(&r.path).unwrap_or_else(|_| r.path.clone());
        if r.path.is_dir() && seen.insert(key) {
            roots.push(r);
        }
    }
    ParsedAccounts {
        accounts,
        mail_roots: roots,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountImportSummary {
    pub imported: usize,
    pub skipped_existing: usize,
    pub accounts: Vec<String>,
    pub local_mail_dirs: usize,
}

/// Import Thunderbird account settings into Bya Mail's profile.
/// Existing Bya accounts with the same email are kept unchanged.
pub fn import_accounts(bya_profile: &Path, tb_profile: &Path) -> AppResult<AccountImportSummary> {
    let parsed = parse_accounts(tb_profile);
    let mut profile = Profile::load(bya_profile);
    let mut summary = AccountImportSummary {
        local_mail_dirs: parsed.mail_roots.len(),
        ..Default::default()
    };
    for acc in parsed.accounts {
        if profile
            .accounts
            .iter()
            .any(|a| a.email.eq_ignore_ascii_case(&acc.email))
        {
            summary.skipped_existing += 1;
            continue;
        }
        let id = unique_account_id(&profile, &acc.email);
        let mut acc = acc;
        acc.id = id;
        profile.upsert_account(acc.clone());
        summary.imported += 1;
        summary.accounts.push(acc.email);
    }
    profile.save(bya_profile)?;
    Ok(summary)
}

#[derive(Clone, Debug)]
pub struct MailboxFile {
    pub path: PathBuf,
    /// Folder path inside the owning account (unscoped).
    pub folder: String,
    /// Owning account email; `None` is Thunderbird's Local Folders.
    pub owner: Option<String>,
}

fn walk_mailboxes(
    dir: &Path,
    root: &Path,
    owner: &Option<String>,
    out: &mut Vec<MailboxFile>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') || name.ends_with(".mozmsgs") {
            continue;
        }
        // Skip symlinks to prevent escaping the Thunderbird profile or
        // hitting infinite recursion on symlinked directory cycles.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_mailboxes(&path, root, owner, out);
            continue;
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase());
        if !matches!(ext.as_deref(), None | Some("mbox") | Some("mbx")) {
            continue;
        }
        let mut head = [0u8; 5];
        let is_mbox = File::open(&path)
            .and_then(|mut f| f.read_exact(&mut head))
            .map(|_| &head == b"From ")
            .unwrap_or(false);
        if !is_mbox {
            continue;
        }
        if let Some(folder) = folder_for_mailbox(&path, root) {
            out.push(MailboxFile {
                path,
                folder,
                owner: owner.clone(),
            });
        }
    }
}

/// Map a Thunderbird mailbox path (relative to its account mail root)
/// to a Bya Mail folder name: `INBOX` -> Inbox, `INBOX.sbd/Sent` ->
/// Sent, `Archive.sbd/2025` -> Archive/2025, `Work.sbd/Projects` ->
/// Work/Projects.
fn folder_for_mailbox(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let file_name = rel.file_name()?.to_string_lossy().to_string();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    let stem = match ext.as_deref() {
        Some("mbox") | Some("mbx") => path.file_stem()?.to_string_lossy().to_string(),
        _ => file_name,
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(parent) = rel.parent() {
        for comp in parent.components() {
            let n = comp.as_os_str().to_string_lossy().to_string();
            if n.is_empty() || n == "." {
                continue;
            }
            parts.push(n.strip_suffix(".sbd").unwrap_or(&n).to_string());
        }
    }
    parts.push(stem);
    if parts.len() > 1 && parts[0].eq_ignore_ascii_case("INBOX") {
        parts.remove(0);
    }
    let raw = parts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    if raw.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        if let Some(special) = special_folder(&raw) {
            return Some(match special {
                SpecialFolder::Inbox => FOLDER_INBOX.to_string(),
                SpecialFolder::Sent => FOLDER_SENT.to_string(),
                SpecialFolder::Drafts => FOLDER_DRAFTS.to_string(),
                SpecialFolder::Trash => FOLDER_TRASH.to_string(),
                SpecialFolder::Archive => FOLDER_ARCHIVE.to_string(),
                SpecialFolder::Junk => FOLDER_JUNK.to_string(),
                SpecialFolder::Outbox => FOLDER_OUTBOX.to_string(),
            });
        }
    }
    Some(local_folder_for_remote(&raw))
}

/// All Thunderbird mbox files in the profile, with their target folder.
pub fn mailboxes(tb_profile: &Path) -> Vec<MailboxFile> {
    let parsed = parse_accounts(tb_profile);
    let mut out = Vec::new();
    for root in &parsed.mail_roots {
        walk_mailboxes(&root.path, &root.path, &root.owner, &mut out);
    }
    out
}

/// Account id for a Thunderbird mail root owner. Existing Bya accounts
/// are matched by email so the stored id (which may differ from the
/// parse-time candidate) wins; an unimported account falls back to its
/// email as id. `None` is Thunderbird's Local Folders.
fn owner_account_id(profile: &Profile, owner: &Option<String>) -> String {
    match owner {
        Some(email) => profile
            .accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(email))
            .map(|a| a.id.clone())
            .unwrap_or_else(|| email.clone()),
        None => LOCAL_FOLDERS_ACCOUNT_ID.to_string(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ImportedFile {
    folder: String,
    messages: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ImportMarker {
    #[serde(default)]
    profile: String,
    #[serde(default)]
    files: HashMap<String, ImportedFile>,
    #[serde(default)]
    complete: bool,
}

fn marker_path(bya_profile: &Path) -> PathBuf {
    bya_profile.join("thunderbird-import.json")
}

fn load_marker(bya_profile: &Path) -> ImportMarker {
    std::fs::read(marker_path(bya_profile))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_marker(bya_profile: &Path, marker: &ImportMarker) -> std::io::Result<()> {
    std::fs::create_dir_all(bya_profile)?;
    let bytes = serde_json::to_vec_pretty(marker).unwrap_or_default();
    write_atomic(&marker_path(bya_profile), &bytes)
}

/// True when a Thunderbird local-mail import has not completed yet
/// (fresh profile or an interrupted run).
pub fn mail_import_pending(bya_profile: &Path) -> bool {
    !load_marker(bya_profile).complete
}

#[derive(Clone, Debug)]
pub struct MailProgress {
    pub folder: String,
    pub index: usize,
    pub total: usize,
    pub file_messages: usize,
    pub total_messages: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MailImportSummary {
    pub files_imported: usize,
    pub files_skipped: usize,
    pub messages: usize,
    pub folders: Vec<String>,
    pub errors: Vec<String>,
}

/// Stream every not-yet-imported Thunderbird mailbox into Bya Mail's
/// Maildir. Progress is reported after each file; the marker is saved
/// after each file so an interrupted import resumes without duplicates.
pub fn import_mail(
    bya_profile: &Path,
    store: &Store,
    tb_profile: &Path,
    on_progress: &mut dyn FnMut(&MailProgress),
    force: bool,
) -> AppResult<MailImportSummary> {
    let profile = Profile::load(bya_profile);
    let files = mailboxes(tb_profile);
    let total = files.len();
    let mut marker = load_marker(bya_profile);
    marker.profile = tb_profile.display().to_string();
    let mut summary = MailImportSummary::default();
    let mut folders: HashSet<String> = HashSet::new();
    for (idx, mf) in files.iter().enumerate() {
        let key = std::fs::canonicalize(&mf.path)
            .unwrap_or_else(|_| mf.path.clone())
            .display()
            .to_string();
        if !force && marker.files.contains_key(&key) {
            summary.files_skipped += 1;
            continue;
        }
        let folder = scoped_folder(
            &owner_account_id(&profile, &mf.owner),
            &mf.folder,
        );
        let result = (|| -> Result<usize, String> {
            if !store.folder_exists(&folder) {
                store.create_folder(&folder).map_err(|e| e.to_string())?;
            }
            let file = File::open(&mf.path).map_err(|e| e.to_string())?;
            let mut reader = BufReader::with_capacity(64 * 1024, file);
            store
                .import_mbox_reader(&folder, &mut reader)
                .map_err(|e| e.to_string())
        })();
        match result {
            Ok(n) => {
                summary.files_imported += 1;
                summary.messages += n;
                folders.insert(folder.clone());
                marker.files.insert(
                    key,
                    ImportedFile {
                        folder: folder.clone(),
                        messages: n,
                    },
                );
                let _ = save_marker(bya_profile, &marker);
                on_progress(&MailProgress {
                    folder: folder.clone(),
                    index: idx + 1,
                    total,
                    file_messages: n,
                    total_messages: summary.messages,
                });
            }
            Err(e) => {
                summary.errors.push(format!("{}: {}", folder, e));
                on_progress(&MailProgress {
                    folder: folder.clone(),
                    index: idx + 1,
                    total,
                    file_messages: 0,
                    total_messages: summary.messages,
                });
            }
        }
    }
    marker.complete = summary.errors.is_empty();
    let _ = save_marker(bya_profile, &marker);
    let mut folders: Vec<String> = folders.into_iter().collect();
    folders.sort();
    summary.folders = folders;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bya-tb-{}-{}-{}",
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

    #[test]
    fn prefs_parse_strings_and_ints() {
        let prefs = parse_prefs(
            r#"
// comment
user_pref("mail.server.server1.hostname", "imap.example.com");
user_pref("mail.server.server1.port", 993);
user_pref("mail.server.server1.socketType", 3);
user_pref("mail.server.server1.type", "imap");
user_pref("mail.identity.id1.fullName", "Mia \"M\" Hannari");
user_pref("mail.account.account1.server", "server1");
"#,
        );
        assert_eq!(
            prefs_str(&prefs, "mail.server.server1.hostname"),
            Some("imap.example.com")
        );
        assert_eq!(prefs_int(&prefs, "mail.server.server1.port"), Some(993));
        assert_eq!(
            prefs_str(&prefs, "mail.identity.id1.fullName"),
            Some("Mia \"M\" Hannari")
        );
    }

    #[test]
    fn profiles_ini_prefers_install_default() {
        let dir = temp_dir("ini");
        let p1 = dir.join("Profiles/a.default");
        let p2 = dir.join("Profiles/b.default-release");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::write(p1.join("prefs.js"), "").unwrap();
        std::fs::write(p2.join("prefs.js"), "").unwrap();
        let ini = dir.join("profiles.ini");
        std::fs::write(
            &ini,
            format!(
                "[Profile1]\nName=default\nIsRelative=1\nPath=Profiles/a.default\n\n[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/b.default-release\nDefault=1\n\n[InstallABC]\nDefault={}\nLocked=1\n",
                p1.display()
            ),
        )
        .unwrap();
        let found = find_profile(Some(&ini)).unwrap();
        assert_eq!(found, p1);

        // Without Install section, Default=1 wins.
        std::fs::write(
            &ini,
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/b.default-release\nDefault=1\n",
        )
        .unwrap();
        let found = find_profile(Some(&ini)).unwrap();
        assert_eq!(found, p2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_accounts_from_prefs_js() {
        let tb = temp_dir("tb");
        std::fs::create_dir_all(tb.join("ImapMail/imap.example.com")).unwrap();
        std::fs::create_dir_all(tb.join("Mail/Local Folders")).unwrap();
        std::fs::write(
            tb.join("prefs.js"),
            r#"
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.account.account2.server", "server2");
user_pref("mail.account.account2.identities", "id2");
user_pref("mail.identity.id1.useremail", "me@example.com");
user_pref("mail.identity.id1.fullName", "Me");
user_pref("mail.identity.id1.smtpServer", "smtp1");
user_pref("mail.identity.id2.useremail", "gmail@example.com");
user_pref("mail.identity.id2.fullName", "G");
user_pref("mail.identity.id2.smtpServer", "smtp2");
user_pref("mail.server.server1.hostname", "imap.example.com");
user_pref("mail.server.server1.port", 993);
user_pref("mail.server.server1.socketType", 3);
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server1.userName", "me@example.com");
user_pref("mail.server.server1.directory-rel", "[ProfD]ImapMail/imap.example.com");
user_pref("mail.server.server1.authMethod", 3);
user_pref("mail.server.server2.hostname", "imap.gmail.com");
user_pref("mail.server.server2.port", 993);
user_pref("mail.server.server2.socketType", 3);
user_pref("mail.server.server2.type", "imap");
user_pref("mail.server.server2.userName", "gmail@example.com");
user_pref("mail.server.server2.authMethod", 10);
user_pref("mail.smtpserver.smtp1.hostname", "smtp.example.com");
user_pref("mail.smtpserver.smtp1.port", 587);
user_pref("mail.smtpserver.smtp1.try_ssl", 2);
user_pref("mail.smtpserver.smtp1.username", "me@example.com");
user_pref("mail.smtpserver.smtp2.hostname", "smtp.gmail.com");
user_pref("mail.smtpserver.smtp2.port", 465);
user_pref("mail.smtpserver.smtp2.try_ssl", 3);
user_pref("mail.smtpserver.smtp2.authMethod", 10);
"#,
        )
        .unwrap();
        let bya = temp_dir("bya-profile");
        let sum = import_accounts(&bya, &tb).unwrap();
        assert_eq!(sum.imported, 2);
        let profile = Profile::load(&bya);
        assert_eq!(profile.accounts.len(), 2);
        let a = profile
            .accounts
            .iter()
            .find(|a| a.email == "me@example.com")
            .unwrap();
        let imap = a.imap.as_ref().unwrap();
        assert_eq!(
            (imap.host.as_str(), imap.port, imap.security),
            ("imap.example.com", 993, Security::Tls)
        );
        assert_eq!(imap.password_keychain.as_deref(), Some("me@example.com"));
        assert!(imap.oauth.is_none());
        let smtp = a.smtp.as_ref().unwrap();
        assert_eq!(
            (smtp.host.as_str(), smtp.port, smtp.security),
            ("smtp.example.com", 587, Security::StartTls)
        );
        let g = profile
            .accounts
            .iter()
            .find(|a| a.email == "gmail@example.com")
            .unwrap();
        assert_eq!(
            g.imap.as_ref().unwrap().oauth.as_ref().unwrap().provider,
            OAuthProvider::Google
        );
        assert!(g.smtp.as_ref().unwrap().oauth.is_some());
        // Import twice: existing accounts are kept.
        let sum2 = import_accounts(&bya, &tb).unwrap();
        assert_eq!(sum2.imported, 0);
        assert_eq!(sum2.skipped_existing, 2);
        let _ = std::fs::remove_dir_all(&tb);
        let _ = std::fs::remove_dir_all(&bya);
    }

    #[test]
    fn folder_mapping_handles_sbd_and_specials() {
        let root = Path::new("/mail");
        let f = |p: &str| folder_for_mailbox(&root.join(p), root).unwrap();
        assert_eq!(f("INBOX"), "Inbox");
        assert_eq!(f("INBOX.sbd/Sent"), "Sent");
        assert_eq!(f("INBOX.sbd/Junk"), "Junk");
        assert_eq!(f("INBOX.sbd/Archive.sbd/2025"), "Archive/2025");
        assert_eq!(f("Work.sbd/Projects"), "Work/Projects");
        assert_eq!(f("Sent Items"), "Sent");
        assert_eq!(f("Trash"), "Trash");
    }

    #[test]
    fn imports_mail_streaming_and_skips_on_rerun() {
        let tb = temp_dir("tb-mail");
        let root = tb.join("ImapMail/imap.example.com");
        std::fs::create_dir_all(root.join("INBOX.sbd")).unwrap();
        std::fs::write(
            tb.join("prefs.js"),
            r#"
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.identity.id1.useremail", "me@example.com");
user_pref("mail.server.server1.hostname", "imap.example.com");
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server1.directory-rel", "[ProfD]ImapMail/imap.example.com");
"#,
        )
        .unwrap();
        let mbox = concat!(
            "From a@example.com Sat Dec 19 12:00:00 2026\n",
            "From: a@example.com\nTo: me@example.com\nSubject: One\n\nbody one\n",
            "\nFrom b@example.com Sat Dec 19 13:00:00 2026\n",
            "From: b@example.com\nTo: me@example.com\nSubject: Two\n\n>From escaped\n"
        );
        std::fs::write(root.join("INBOX"), mbox).unwrap();
        std::fs::write(
            root.join("INBOX.sbd/Sent"),
            "From me@example.com Sat Dec 19 14:00:00 2026\nFrom: me@example.com\nSubject: Sent\n\nsent\n",
        )
        .unwrap();
        // Index file must be ignored.
        std::fs::write(root.join("INBOX.msf"), "not mbox").unwrap();
        let bya = temp_dir("bya-mail");
        let store = Store::new(bya.join("Mail"));
        store.init().unwrap();
        let mut progress = Vec::new();
        let sum = import_mail(&bya, &store, &tb, &mut |p| progress.push(p.index), false).unwrap();
        assert_eq!(sum.files_imported, 2);
        assert_eq!(sum.messages, 3);
        assert_eq!(progress.len(), 2);
        let inbox = scoped_folder("me@example.com", "Inbox");
        let sent = scoped_folder("me@example.com", "Sent");
        assert_eq!(store.list_messages(&inbox).unwrap().len(), 2);
        assert_eq!(store.list_messages(&sent).unwrap().len(), 1);
        let raw = store.list_messages(&inbox).unwrap();
        assert!(raw.iter().any(|m| m.subject == "One"));
        assert!(raw.iter().any(|m| m.subject == "Two"));
        // Rerun without force skips everything.
        let sum2 = import_mail(&bya, &store, &tb, &mut |_| {}, false).unwrap();
        assert_eq!(sum2.files_imported, 0);
        assert_eq!(sum2.files_skipped, 2);
        assert_eq!(store.list_messages(&inbox).unwrap().len(), 2);
        assert!(!mail_import_pending(&bya));
        let _ = std::fs::remove_dir_all(&tb);
        let _ = std::fs::remove_dir_all(&bya);
    }
    #[test]
    fn import_separates_accounts_and_local_folders() {
        let tb = temp_dir("tb-scoped");
        let a_root = tb.join("ImapMail/a.example");
        let b_root = tb.join("ImapMail/b.example");
        let local_root = tb.join("Mail/Local Folders-1");
        std::fs::create_dir_all(&a_root).unwrap();
        std::fs::create_dir_all(&b_root).unwrap();
        std::fs::create_dir_all(&local_root).unwrap();
        std::fs::write(
            tb.join("prefs.js"),
            r#"
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.account.account2.server", "server2");
user_pref("mail.account.account2.identities", "id2");
user_pref("mail.account.account3.server", "server3");
user_pref("mail.identity.id1.useremail", "me@example.com");
user_pref("mail.identity.id2.useremail", "other@example.com");
user_pref("mail.server.server1.hostname", "a.example");
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server1.directory-rel", "[ProfD]ImapMail/a.example");
user_pref("mail.server.server2.hostname", "b.example");
user_pref("mail.server.server2.type", "imap");
user_pref("mail.server.server2.directory-rel", "[ProfD]ImapMail/b.example");
user_pref("mail.server.server3.type", "none");
user_pref("mail.server.server3.name", "Local Folders");
user_pref("mail.server.server3.directory-rel", "[ProfD]Mail/Local Folders-1");
"#,
        )
        .unwrap();
        let mbox = |subject: &str| {
            format!(
                "From x@example.com Sat Dec 19 12:00:00 2026\nFrom: x@example.com\nTo: me@example.com\nSubject: {subject}\n\nbody\n"
            )
        };
        std::fs::write(a_root.join("INBOX"), mbox("A only")).unwrap();
        std::fs::write(b_root.join("INBOX"), mbox("B only")).unwrap();
        std::fs::write(local_root.join("INBOX"), mbox("Local only")).unwrap();
        let bya = temp_dir("bya-scoped");
        let store = Store::new(bya.join("Mail"));
        store.init().unwrap();
        let mut profile = Profile::default();
        profile.accounts.push(Account {
            id: "jane.doe".into(),
            name: "Me".into(),
            email: "me@example.com".into(),
            imap: None,
            pop3: None,
            smtp: None,
            signature: None,
            sync_exclude_folders: Vec::new(),
        });
        profile.save(&bya).unwrap();
        let sum = import_mail(&bya, &store, &tb, &mut |_| {}, false).unwrap();
        assert_eq!(sum.messages, 3);
        // Account already in Bya keeps its stored id (dots escaped in scope).
        let a_inbox = scoped_folder("jane.doe", "Inbox");
        let b_inbox = scoped_folder("other@example.com", "Inbox");
        let l_inbox = scoped_folder(LOCAL_FOLDERS_ACCOUNT_ID, "Inbox");
        let subjects = |folder: &str| -> Vec<String> {
            store
                .list_messages(folder)
                .unwrap()
                .into_iter()
                .map(|m| m.subject)
                .collect()
        };
        assert_eq!(subjects(&a_inbox), vec!["A only"]);
        assert_eq!(subjects(&b_inbox), vec!["B only"]);
        assert_eq!(subjects(&l_inbox), vec!["Local only"]);
        // The flat unscoped Inbox stays empty.
        assert!(store.list_messages("Inbox").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&tb);
        let _ = std::fs::remove_dir_all(&bya);
    }
}
