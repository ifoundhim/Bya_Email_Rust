// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Live account connection checks for Settings › Accounts.
//!
//! "Connected" means both directions work with the account's saved
//! credentials: incoming (IMAP/POP3 login + mailbox access) and outgoing
//! (SMTP EHLO + login, the same auth path a real send uses). No test
//! message is sent. Each direction reports its own failure so the UI can
//! say whether incoming or outgoing mail is the problem.

use bya_core::{Account, ServerConfig};
use bya_proto::{
    authenticate_imap, authenticate_pop3, authenticate_smtp, connect_imap_timeout,
    connect_pop3_timeout, connect_smtp_timeout, ProtoError, ProtoResult,
};
use std::path::Path;
use std::time::Duration;

/// Per-operation timeout for a health check (connect, TLS handshake,
/// each read/write).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Outcome of one direction (incoming or outgoing) of an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    NotConfigured,
    Failed(String),
}

impl CheckStatus {
    pub fn is_ok(&self) -> bool {
        matches!(self, CheckStatus::Ok)
    }

    /// Human-readable failure reason, when there is one.
    pub fn error(&self) -> Option<&str> {
        match self {
            CheckStatus::Ok => None,
            CheckStatus::NotConfigured => Some("not configured"),
            CheckStatus::Failed(e) => Some(e),
        }
    }
}

/// Result of checking an account's incoming and outgoing servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountHealth {
    pub incoming: CheckStatus,
    pub outgoing: CheckStatus,
}

impl AccountHealth {
    /// Connected only when both receiving and sending work.
    pub fn is_connected(&self) -> bool {
        self.incoming.is_ok() && self.outgoing.is_ok()
    }
}

/// Check one account without sending mail. Blocking; call off the UI
/// thread (one check opens at most two short-lived connections).
pub fn check_account_health(account: &Account, profile_dir: &Path) -> AccountHealth {
    let incoming = if let Some(imap) = &account.imap {
        check_imap(imap, profile_dir)
    } else if let Some(pop3) = &account.pop3 {
        check_pop3(pop3, profile_dir)
    } else {
        CheckStatus::NotConfigured
    };
    let outgoing = match &account.smtp {
        Some(smtp) => check_smtp(smtp, profile_dir),
        None => CheckStatus::NotConfigured,
    };
    AccountHealth { incoming, outgoing }
}

fn status(result: ProtoResult<()>) -> CheckStatus {
    match result {
        Ok(()) => CheckStatus::Ok,
        Err(ProtoError::Io(e)) => {
            let msg = match e.kind() {
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
                    "connection timed out".to_string()
                }
                _ => e.to_string(),
            };
            CheckStatus::Failed(msg)
        }
        Err(e) => CheckStatus::Failed(e.to_string()),
    }
}

fn check_imap(cfg: &ServerConfig, profile_dir: &Path) -> CheckStatus {
    let result: ProtoResult<()> = (|| {
        let mut c = connect_imap_timeout(cfg, CHECK_TIMEOUT)?;
        authenticate_imap(&mut c, cfg, profile_dir)?;
        c.select("INBOX")?;
        let _ = c.logout();
        Ok(())
    })();
    status(result)
}

fn check_pop3(cfg: &ServerConfig, profile_dir: &Path) -> CheckStatus {
    let result: ProtoResult<()> = (|| {
        let mut c = connect_pop3_timeout(cfg, CHECK_TIMEOUT)?;
        authenticate_pop3(&mut c, cfg, profile_dir)?;
        c.list()?;
        let _ = c.quit();
        Ok(())
    })();
    status(result)
}

fn check_smtp(cfg: &ServerConfig, profile_dir: &Path) -> CheckStatus {
    let result: ProtoResult<()> = (|| {
        let mut c = connect_smtp_timeout(cfg, CHECK_TIMEOUT)?;
        c.ehlo("bya.local")?;
        if cfg.oauth.is_some() || !cfg.username.is_empty() {
            authenticate_smtp(&mut c, cfg, profile_dir)?;
        }
        let _ = c.quit();
        Ok(())
    })();
    status(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_requires_both_directions() {
        let both = AccountHealth {
            incoming: CheckStatus::Ok,
            outgoing: CheckStatus::Ok,
        };
        assert!(both.is_connected());
        assert!(!AccountHealth {
            incoming: CheckStatus::Failed("auth failed".into()),
            outgoing: CheckStatus::Ok,
        }
        .is_connected());
        assert!(!AccountHealth {
            incoming: CheckStatus::Ok,
            outgoing: CheckStatus::NotConfigured,
        }
        .is_connected());
        assert_eq!(CheckStatus::Failed("x".into()).error(), Some("x"));
        assert_eq!(CheckStatus::NotConfigured.error(), Some("not configured"));
    }
}
