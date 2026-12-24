// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compose-window state and pure helpers (reply/forward prefill,
//! recipient parsing). The window itself lives in main.rs; everything
//! testable without a display is here.

use bya_core::*;
use bya_store::Store;
use std::path::PathBuf;
use std::sync::Arc;

/// A compose attachment held by reference, never by copied bytes:
/// files stay on disk, forwarded attachments stay in the store and are
/// decoded only when the message is built for sending. Cloning a
/// `ComposeAttachment` is metadata-only.
#[derive(Clone, Debug)]
pub enum ComposeAttachment {
    /// Picked from disk; read at send time.
    File { path: PathBuf, size: u64 },
    /// Carried over from a stored message; decoded via the store at
    /// send time by part index.
    Stored {
        folder: String,
        id: String,
        part_index: usize,
        filename: Option<String>,
        size: u64,
    },
    /// Already-materialized attachment (e.g. from an in-memory message).
    Memory(Arc<Attachment>),
}

impl ComposeAttachment {
    pub fn from_path(path: PathBuf) -> Self {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        ComposeAttachment::File { path, size }
    }

    pub fn filename(&self) -> Option<&str> {
        match self {
            ComposeAttachment::File { path, .. } => path.file_name().and_then(|s| s.to_str()),
            ComposeAttachment::Stored { filename, .. } => filename.as_deref(),
            ComposeAttachment::Memory(a) => a.filename.as_deref(),
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            ComposeAttachment::File { size, .. } => *size,
            ComposeAttachment::Stored { size, .. } => *size,
            ComposeAttachment::Memory(a) => a.size(),
        }
    }

    /// Materialize bytes for `build_message` (send/draft time only).
    pub fn resolve(&self, store: &Store) -> Result<Attachment, String> {
        match self {
            ComposeAttachment::File { path, .. } => {
                let data =
                    std::fs::read(path).map_err(|e| format!("read {}: {}", path.display(), e))?;
                Ok(Attachment {
                    filename: path.file_name().map(|s| s.to_string_lossy().into_owned()),
                    content_type: "application/octet-stream".into(),
                    data,
                    content_id: None,
                    decoded_size: None,
                    part_index: None,
                })
            }
            ComposeAttachment::Stored {
                folder,
                id,
                part_index,
                ..
            } => store
                .read_attachment(folder, id, *part_index)
                .map_err(|e| e.to_string()),
            ComposeAttachment::Memory(a) => Ok((**a).clone()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComposeState {
    pub account_id: String,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub show_bcc: bool,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<ComposeAttachment>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    /// (folder, key) of the message being replied to, set on
    /// successful send so it gains \Answered.
    pub reply_source: Option<(String, String)>,
    pub error: String,
}

impl ComposeState {
    pub fn new(account_id: String) -> Self {
        ComposeState {
            account_id,
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            show_bcc: false,
            subject: String::new(),
            body: String::new(),
            attachments: Vec::new(),
            error: String::new(),
            in_reply_to: None,
            references: Vec::new(),
            reply_source: None,
        }
    }

    /// Apply a template: subject fills only an empty subject; body
    /// replaces an empty body, otherwise appends after a blank line.
    pub fn apply_template(&mut self, t: &Template) {
        if self.subject.trim().is_empty() && !t.subject.is_empty() {
            self.subject = t.subject.clone();
        }
        if self.body.trim().is_empty() {
            self.body = t.body.clone();
        } else if !t.body.trim().is_empty() {
            self.body = format!("{}\n\n{}", self.body.trim_end(), t.body.trim_end());
        }
    }

    pub fn recipients(&self) -> (Vec<MailAddress>, Vec<MailAddress>, Vec<MailAddress>) {
        (
            bya_mime::parse_address_list(&self.to),
            bya_mime::parse_address_list(&self.cc),
            bya_mime::parse_address_list(&self.bcc),
        )
    }

    pub fn to_message(&self, account: &Account, store: &Store) -> Result<ComposeMessage, String> {
        let (to, cc, bcc) = self.recipients();
        let ts = bya_mime::now_unix();
        let mut attachments = Vec::with_capacity(self.attachments.len());
        for a in &self.attachments {
            attachments.push(a.resolve(store)?);
        }
        Ok(ComposeMessage {
            from: account.identity(),
            to,
            cc,
            bcc,
            subject: self.subject.clone(),
            text_body: self.body.clone(),
            html_body: None,
            attachments,
            date: Some(ts),
            message_id: Some({
                use std::sync::atomic::{AtomicU64, Ordering};
                static MSG_ID_SEQ: AtomicU64 = AtomicU64::new(0);
                let ns = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                let seq = MSG_ID_SEQ.fetch_add(1, Ordering::Relaxed);
                let nonce = (ts as u64)
                    .wrapping_mul(0x9E3779B97F4A7C15)
                    ^ ns
                    ^ seq.rotate_left(17)
                    ^ (std::process::id() as u64).rotate_left(33);
                bya_mime::make_message_id(ts, nonce, &account.email)
            }),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
            signature: account.signature.clone(),
        })
    }
}

/// The recipient token currently being typed in a To/Cc/Bcc field:
/// text after the last comma/semicolon (trimmed).
pub fn recipient_query(text: &str) -> &str {
    let cut = text
        .rfind(|c| c == ',' || c == ';')
        .map(|i| i + 1)
        .unwrap_or(0);
    text[cut..].trim()
}

/// Lowercase and strip common Latin diacritics so "jose" matches "José".
pub fn fold_search(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.to_lowercase().chars() {
        let mapped = match ch {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
            'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
            'í' | 'ì' | 'î' | 'ï' | 'ī' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            'ý' | 'ÿ' => 'y',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// Contacts matching `query` (all whitespace-separated terms must appear
/// in the name or an address), ranked prefix-first and sorted by name.
/// Returns at most `limit` contacts.
pub fn match_contacts<'a>(contacts: &'a [Contact], query: &str, limit: usize) -> Vec<&'a Contact> {
    let q = fold_search(query.trim());
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let terms: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(u8, String, &Contact)> = Vec::new();
    for c in contacts {
        let name = fold_search(&c.name);
        let emails: Vec<String> = c.emails.iter().map(|e| fold_search(e)).collect();
        if !terms
            .iter()
            .all(|t| name.contains(t) || emails.iter().any(|e| e.contains(t)))
        {
            continue;
        }
        let rank = if name.starts_with(&q) || emails.iter().any(|e| e.starts_with(&q)) {
            0
        } else if name
            .split(|ch: char| !ch.is_alphanumeric())
            .any(|w| !w.is_empty() && w.starts_with(&q))
            || emails.iter().any(|e| {
                e.split(|ch: char| !ch.is_alphanumeric())
                    .any(|w| !w.is_empty() && w.starts_with(&q))
            })
        {
            1
        } else {
            2
        };
        scored.push((rank, name, c));
    }
    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.emails.cmp(&b.2.emails))
    });
    scored.into_iter().take(limit).map(|(_, _, c)| c).collect()
}

/// Render a contact for insertion into a recipient field: `Name <addr>`
/// when there is a real display name, otherwise just the address.
pub fn format_contact(contact: &Contact) -> String {
    let email = contact.emails.first().map(String::as_str).unwrap_or("");
    let name = contact.name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(email) || name.contains('@') {
        email.to_string()
    } else if name.chars().any(|c| ",;\"<>()".contains(c)) {
        format!("\"{}\" <{}>", name.replace('"', "\\\""), email)
    } else {
        format!("{} <{}>", name, email)
    }
}

/// Replace the token currently being typed in a recipient field with the
/// chosen contact, preserving earlier recipients and adding `", "` so
/// the next recipient can be typed right away.
pub fn insert_contact_text(text: &str, contact: &Contact) -> String {
    let formatted = format_contact(contact);
    let cut = text.rfind(|c| c == ',' || c == ';').map(|i| i + 1).unwrap_or(0);
    let prefix = text[..cut]
        .trim_end()
        .trim_end_matches(|c| c == ',' || c == ';')
        .trim_end();
    if prefix.is_empty() {
        format!("{formatted}, ")
    } else {
        format!("{prefix}, {formatted}, ")
    }
}

fn quote_body(msg: &Message) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "On {} {} wrote:\n",
        msg.date.map(bya_mime::format_date).unwrap_or_default(),
        format_addresses(&msg.from)
    ));
    for line in msg.text_body.lines() {
        out.push_str("> ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Reply prefill: To = original sender, Subject = "Re: …", body quoted.
pub fn reply_state(account_id: String, msg: &Message, reply_all: bool) -> ComposeState {
    let mut s = ComposeState::new(account_id);
    s.to = format_addresses(&msg.from);
    if reply_all {
        let mut cc: Vec<MailAddress> = Vec::new();
        for a in msg.to.iter().chain(msg.cc.iter()) {
            if !cc.contains(a) {
                cc.push(a.clone());
            }
        }
        s.cc = format_addresses(&cc);
    }
    s.subject = if msg.subject.to_ascii_lowercase().starts_with("re:") {
        msg.subject.clone()
    } else {
        format!("Re: {}", msg.subject)
    };
    s.body = format!("\n\n{}", quote_body(msg));
    let (in_reply_to, references) = reply_threading(msg);
    s.in_reply_to = in_reply_to;
    s.references = references;
    s.reply_source = Some((msg.folder.clone(), msg.id.clone()));
    s
}

/// Forward prefill: original headers + body inline, attachments carried over.
pub fn forward_state(account_id: String, msg: &Message) -> ComposeState {
    let mut s = ComposeState::new(account_id);
    s.subject = format!("Fwd: {}", msg.subject);
    let mut body = String::from("---------- Forwarded message ----------\n");
    body.push_str(&format!(
        "From: {}\nTo: {}\n",
        format_addresses(&msg.from),
        format_addresses(&msg.to)
    ));
    if let Some(d) = msg.date {
        body.push_str(&format!("Date: {}\n", bya_mime::format_date(d)));
    }
    body.push_str(&format!("Subject: {}\n\n", msg.subject));
    body.push_str(&msg.text_body);
    s.body = body;
    // Carry attachments by reference: stored messages decode on demand
    // at send time; in-memory ones wrap once in an Arc.
    s.attachments = msg
        .attachments
        .iter()
        .map(|a| {
            if a.is_lazy() && !msg.id.is_empty() && !msg.folder.is_empty() {
                ComposeAttachment::Stored {
                    folder: msg.folder.clone(),
                    id: msg.id.clone(),
                    part_index: a.part_index.unwrap_or(0),
                    filename: a.filename.clone(),
                    size: a.size(),
                }
            } else {
                ComposeAttachment::Memory(Arc::new(a.clone()))
            }
        })
        .collect();
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Message {
        Message {
            from: vec![MailAddress::named("Alice A", "alice@example.com")],
            to: vec![MailAddress::plain("me@example.com")],
            cc: vec![MailAddress::plain("carol@example.com")],
            subject: "Hello there".into(),
            date: Some(880127706),
            text_body: "first line\nsecond line".into(),
            attachments: vec![Attachment {
                filename: Some("a.txt".into()),
                content_type: "text/plain".into(),
                data: b"data".to_vec(),
                content_id: None,
                decoded_size: None,
                part_index: None,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn reply_prefill() {
        let m = sample();
        let s = reply_state("me".into(), &m, false);
        assert_eq!(s.to, "Alice A <alice@example.com>");
        assert_eq!(s.subject, "Re: Hello there");
        assert!(s.body.contains("> first line"));
        assert!(s.body.contains("Alice A <alice@example.com> wrote"));
        assert!(s.cc.is_empty());

        let all = reply_state("me".into(), &m, true);
        assert!(all.cc.contains("me@example.com"), "cc={}", all.cc);
        assert!(all.cc.contains("carol@example.com"));

        let mut m2 = sample();
        m2.subject = "Re: already".into();
        assert_eq!(reply_state("me".into(), &m2, false).subject, "Re: already");
    }

    #[test]
    fn reply_threading_and_template_apply() {
        let mut m = sample();
        m.message_id = Some("parent@x".into());
        m.headers = vec![("References".into(), "<gp@x> <parent@x>".into())];
        let s = reply_state("me".into(), &m, false);
        assert_eq!(s.in_reply_to.as_deref(), Some("parent@x"));
        assert_eq!(
            s.references,
            vec!["gp@x".to_string(), "parent@x".to_string()]
        );

        let mut c = ComposeState::new("me".into());
        c.apply_template(&Template {
            name: "greet".into(),
            subject: "Hello".into(),
            body: "template body".into(),
        });
        assert_eq!(c.subject, "Hello");
        assert_eq!(c.body, "template body");
        // Non-empty subject/body are preserved; template body appends.
        c.apply_template(&Template {
            name: "sig".into(),
            subject: "Other".into(),
            body: "extra".into(),
        });
        assert_eq!(c.subject, "Hello");
        assert_eq!(c.body, "template body\n\nextra");
    }

    #[test]
    fn forward_prefill() {
        let m = sample();
        let s = forward_state("me".into(), &m);
        assert_eq!(s.subject, "Fwd: Hello there");
        assert!(s.body.contains("Forwarded message"));
        assert!(s.body.contains("first line"));
        assert_eq!(s.attachments.len(), 1);
        assert_eq!(s.attachments[0].filename(), Some("a.txt"));
    }

    #[test]
    fn recipients_parse_and_message_build() {
        let mut s = ComposeState::new("me".into());
        s.to = "alice@example.com, Bob <bob@example.com>".into();
        s.cc = "carol@example.com".into();
        s.bcc = "hidden@example.com".into();
        s.subject = "Hi".into();
        s.body = "body".into();
        let (to, cc, bcc) = s.recipients();
        assert_eq!(to.len(), 2);
        assert_eq!(cc.len(), 1);
        assert_eq!(bcc.len(), 1);
        let acc = Account {
            id: "me".into(),
            name: "Me".into(),
            email: "me@example.com".into(),
            imap: None,
            pop3: None,
            smtp: None,
            signature: None,
            sync_exclude_folders: vec![],
        };
        let msg = s
            .to_message(&acc, &Store::new(std::env::temp_dir()))
            .unwrap();
        let raw = bya_mime::build_message(&msg);
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.contains("hidden@example.com"));
        assert!(text.contains("Subject: Hi"));
    }

    fn contact(name: &str, email: &str) -> Contact {
        Contact {
            id: String::new(),
            name: name.into(),
            emails: vec![email.into()],
            phones: vec![],
            org: None,
            notes: None,
        }
    }

    #[test]
    fn contact_suggestions_match_name_email_and_accents() {
        let contacts = vec![
            contact("José da Silva", "jose@silva.com"),
            contact("Maria Souza", "maria@souza.com"),
            contact("joao@x.com", "joao@x.com"),
        ];
        let hits = match_contacts(&contacts, "jose", 8);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].emails[0], "jose@silva.com");

        let hits = match_contacts(&contacts, "souza", 8);
        assert_eq!(hits[0].emails[0], "maria@souza.com");

        let hits = match_contacts(&contacts, "maria@sou", 8);
        assert_eq!(hits[0].emails[0], "maria@souza.com");

        let hits = match_contacts(&contacts, "jo", 8);
        assert_eq!(hits.len(), 2, "José and joao@x.com both start with jo");
        assert_eq!(match_contacts(&contacts, "", 8).len(), 0);
    }

    #[test]
    fn insert_contact_replaces_current_token_only() {
        let c = contact("Maria Souza", "maria@souza.com");
        assert_eq!(insert_contact_text("", &c), "Maria Souza <maria@souza.com>, ");
        assert_eq!(
            insert_contact_text("ma", &c),
            "Maria Souza <maria@souza.com>, "
        );
        assert_eq!(
            insert_contact_text("Joao <joao@x.com>, ma", &c),
            "Joao <joao@x.com>, Maria Souza <maria@souza.com>, "
        );
        assert_eq!(
            insert_contact_text("Joao <joao@x.com>;", &c),
            "Joao <joao@x.com>, Maria Souza <maria@souza.com>, "
        );
        let bare = contact("joao@x.com", "joao@x.com");
        assert_eq!(insert_contact_text("", &bare), "joao@x.com, ");
    }

}
