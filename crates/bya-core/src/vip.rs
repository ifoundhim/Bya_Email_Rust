// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! VIP correspondents (`<profile>/vip-senders.json`): sender addresses
//! the user marked as VIP, each with a highlight color. Mail from a VIP
//! is never filed into Junk automatically (it wins over the adaptive
//! Bayesian filter, message filters and the explicit junk-sender list),
//! and the GUI highlights it in the chosen color.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::{write_atomic, MailAddress, Message};

/// Highlight used when a VIP is added without choosing a color.
pub const DEFAULT_VIP_COLOR: &str = "#f2b705";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VipSender {
    pub email: String,
    #[serde(default = "default_color")]
    pub color: String,
}

fn default_color() -> String {
    DEFAULT_VIP_COLOR.to_string()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VipSet {
    #[serde(default)]
    pub senders: Vec<VipSender>,
}

impl VipSet {
    fn path(dir: &Path) -> PathBuf {
        dir.join("vip-senders.json")
    }

    pub fn load(dir: &Path) -> VipSet {
        match std::fs::read(Self::path(dir)) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_default(),
            Err(_) => VipSet::default(),
        }
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        write_atomic(&Self::path(dir), &serde_json::to_vec_pretty(self).unwrap())
    }

    fn normalize(email: &str) -> String {
        email.trim().to_ascii_lowercase()
    }

    pub fn get(&self, email: &str) -> Option<&VipSender> {
        let e = Self::normalize(email);
        if e.is_empty() {
            return None;
        }
        self.senders.iter().find(|s| s.email == e)
    }

    pub fn contains(&self, email: &str) -> bool {
        self.get(email).is_some()
    }

    pub fn color_for(&self, email: &str) -> Option<&str> {
        self.get(email).map(|s| s.color.as_str())
    }

    /// Add `email` as VIP with `color`, or update its color when it is
    /// already listed. Returns false for an invalid address.
    pub fn add(&mut self, email: &str, color: &str) -> bool {
        let e = Self::normalize(email);
        let Some((local, domain)) = e.split_once('@') else {
            return false;
        };
        if local.is_empty() || domain.is_empty() || domain.contains(char::is_whitespace) {
            return false;
        }
        let color = if color.trim().is_empty() {
            DEFAULT_VIP_COLOR.to_string()
        } else {
            color.trim().to_ascii_lowercase()
        };
        if let Some(v) = self.senders.iter_mut().find(|s| s.email == e) {
            v.color = color;
        } else {
            self.senders.push(VipSender { email: e, color });
        }
        true
    }

    pub fn set_color(&mut self, email: &str, color: &str) -> bool {
        let Some(v) = self.senders.iter_mut().find(|s| s.email == Self::normalize(email)) else {
            return false;
        };
        v.color = if color.trim().is_empty() {
            DEFAULT_VIP_COLOR.to_string()
        } else {
            color.trim().to_ascii_lowercase()
        };
        true
    }

    pub fn remove(&mut self, email: &str) -> bool {
        let e = Self::normalize(email);
        let before = self.senders.len();
        self.senders.retain(|s| s.email != e);
        self.senders.len() != before
    }

    /// The VIP entry matching any From address of `msg`.
    pub fn sender_of_message(&self, msg: &Message) -> Option<&VipSender> {
        msg.from.iter().find_map(|a| self.get(&a.email))
    }

    pub fn is_vip(&self, msg: &Message) -> bool {
        self.sender_of_message(msg).is_some()
    }

    pub fn color_for_message(&self, msg: &Message) -> Option<&str> {
        self.sender_of_message(msg).map(|s| s.color.as_str())
    }

    pub fn add_message(&mut self, msg: &Message, color: &str) {
        for a in &msg.from {
            if !a.email.trim().is_empty() {
                self.add(&a.email, color);
            }
        }
    }

    pub fn remove_message(&mut self, msg: &Message) {
        for a in &msg.from {
            self.remove(&a.email);
        }
    }

    pub fn add_address(&mut self, addr: &MailAddress, color: &str) -> bool {
        self.add(&addr.email, color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MailAddress;

    #[test]
    fn vip_set_persists_colors_and_matches_case_insensitively() {
        let dir = std::env::temp_dir().join(format!("bya-vip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut vip = VipSet::default();
        assert!(!vip.add("not-an-email", "#f2b705"));
        assert!(vip.add("Maria@Example.com", "#FF8A00"));
        assert!(vip.contains("maria@example.com"));
        assert_eq!(vip.color_for("MARIA@EXAMPLE.COM"), Some("#ff8a00"));
        // Adding again updates the color instead of duplicating.
        assert!(vip.add("maria@example.com", "#3b82f6"));
        assert_eq!(vip.senders.len(), 1);
        assert_eq!(vip.color_for("maria@example.com"), Some("#3b82f6"));
        vip.save(&dir).unwrap();
        let loaded = VipSet::load(&dir);
        assert!(loaded.contains("maria@example.com"));
        assert_eq!(loaded.color_for("maria@example.com"), Some("#3b82f6"));

        let msg = Message {
            from: vec![MailAddress::named("Maria", "Maria@Example.com")],
            ..Default::default()
        };
        assert!(loaded.is_vip(&msg));
        assert_eq!(loaded.color_for_message(&msg), Some("#3b82f6"));
        let mut loaded = loaded;
        assert!(loaded.remove("maria@example.com"));
        assert!(!loaded.is_vip(&msg));
        assert!(!loaded.remove("maria@example.com"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
