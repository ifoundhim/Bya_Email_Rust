// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Settings › Accounts: the account list, the "Add account" chooser
//! (Google / Microsoft browser sign-in, or a manual server setup), the
//! add/edit form they share, and the remove confirmation.
//!
//! The form shows one incoming protocol (IMAP *or* POP3) and one sign-in
//! method at a time; developer-only knobs (password env var, OAuth
//! client, skipped folders) sit behind "Advanced". Passwords typed here
//! go to the system keychain under the account's email address.

use super::*;
use gpui_kit::component::form::{field, h_form};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::tab::{Tab, TabBar};

/// Which Accounts page the Settings sheet shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AccountsPage {
    #[default]
    List,
    /// "Add account": pick Google, Microsoft, or manual setup.
    Choose,
    /// Manual add, or edit of `account_form.editing`.
    Form,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Proto {
    Imap,
    Pop3,
    Smtp,
}

/// Standard port for a protocol and its security mode.
pub(crate) fn default_port(proto: Proto, sec: Security) -> u16 {
    let tls = sec == Security::Tls;
    match proto {
        Proto::Imap if tls => 993,
        Proto::Imap => 143,
        Proto::Pop3 if tls => 995,
        Proto::Pop3 => 110,
        Proto::Smtp if tls => 465,
        Proto::Smtp => 587,
    }
}

/// `host`, or `host:port` when the port is not the standard one for the
/// server's security mode (the form's server field accepts both).
fn hostport(c: &ServerConfig, proto: Proto) -> String {
    if c.port == default_port(proto, c.security) {
        c.host.clone()
    } else {
        format!("{}:{}", c.host, c.port)
    }
}

/// Blank when the username is just the email (the field's placeholder
/// says "Same as email address").
fn user_field(c: &ServerConfig, email: &str) -> String {
    if c.username.eq_ignore_ascii_case(email) {
        String::new()
    } else {
        c.username.clone()
    }
}

fn servers(a: &Account) -> impl Iterator<Item = &ServerConfig> {
    [&a.imap, &a.pop3, &a.smtp].into_iter().flatten()
}

/// Short sign-in / protocol label for an account row.
fn account_kind(a: &Account) -> String {
    if let Some(o) = servers(a).find_map(|c| c.oauth.as_ref()) {
        return o.provider.label().to_string();
    }
    match (&a.imap, &a.pop3, &a.smtp) {
        (Some(_), _, _) => "IMAP".into(),
        (None, Some(_), _) => "POP3".into(),
        (None, None, Some(_)) => "Send only".into(),
        _ => "Not set up".into(),
    }
}

impl AccountForm {
    /// Empty manual-setup form: IMAP, SSL/TLS everywhere, password sign-in.
    pub(crate) fn blank() -> Self {
        AccountForm {
            imap_sec: Security::Tls,
            pop3_sec: Security::Tls,
            smtp_sec: Security::Tls,
            ..Default::default()
        }
    }

    /// Form prefilled from an existing account for editing.
    pub(crate) fn from_account(a: &Account, profile_dir: &Path) -> Self {
        let mut f = AccountForm::blank();
        f.editing = Some(a.id.clone());
        f.email = a.email.clone();
        f.name = if a.name == a.email {
            String::new()
        } else {
            a.name.clone()
        };
        if let Some(c) = &a.imap {
            f.imap_host = hostport(c, Proto::Imap);
            f.imap_user = user_field(c, &a.email);
            f.imap_sec = c.security;
        }
        if let Some(c) = &a.pop3 {
            f.pop3_host = hostport(c, Proto::Pop3);
            f.pop3_user = user_field(c, &a.email);
            f.pop3_sec = c.security;
        }
        if let Some(c) = &a.smtp {
            f.smtp_host = hostport(c, Proto::Smtp);
            f.smtp_user = user_field(c, &a.email);
            f.smtp_sec = c.security;
        }
        f.incoming_pop3 = a.imap.is_none() && a.pop3.is_some();
        f.password_env = servers(a)
            .find_map(|c| c.password_env.clone())
            .unwrap_or_default();
        f.saved_keychain = servers(a).find_map(|c| c.password_keychain.clone());
        if let Some(o) = servers(a).find_map(|c| c.oauth.clone()) {
            f.use_oauth = true;
            // Show only values that differ from the provider defaults.
            let default_id = bya_proto::oauth::default_client_id(o.provider, profile_dir);
            if default_id.as_deref() != Some(o.client_id.as_str()) {
                f.oauth_client_id = o.client_id;
            }
            if o.client_secret_env != bya_proto::oauth::default_secret_env(o.provider) {
                f.oauth_secret_env = o.client_secret_env;
            }
        }
        let oauth_servers: Vec<_> = servers(a).filter(|c| c.oauth.is_some()).collect();
        f.oauth_connected = !oauth_servers.is_empty()
            && oauth_servers
                .iter()
                .all(|c| bya_proto::oauth::has_stored_sign_in(c, profile_dir));
        f.exclude_folders = a.sync_exclude_folders.join(", ");
        f.signature = a
            .signature
            .as_deref()
            .map(|s| s.replace('\n', "\\n"))
            .unwrap_or_default();
        f.show_advanced = !f.password_env.is_empty()
            || !f.oauth_client_id.is_empty()
            || !f.oauth_secret_env.is_empty();
        f
    }

    fn fail(&mut self, field: Option<FieldId>, msg: impl Into<String>) {
        self.error = msg.into();
        self.error_field = field;
    }

    /// Error text for `field`, if the last save failed on it.
    fn error_for(&self, field: FieldId) -> Option<String> {
        (self.error_field == Some(field) && !self.error.is_empty()).then(|| self.error.clone())
    }
}

impl ByaMailApp {
    // ------------------------------------------------------------ navigation

    /// Open Settings › Accounts straight on "Add account".
    pub(crate) fn open_add_account(&mut self) {
        self.show_settings = false;
        self.show_accounts = true;
        self.set_accounts_page(AccountsPage::Choose);
    }

    pub(crate) fn set_accounts_page(&mut self, page: AccountsPage) {
        if page != AccountsPage::Form {
            self.account_form = AccountForm::blank();
        }
        self.accounts_page = page;
        self.blur_fields();
        self.overlay_scroll
            .set_offset(gpui::point(px(0.0), px(0.0)));
    }

    fn edit_account(&mut self, id: &str) {
        let Some(a) = self.profile.accounts.iter().find(|a| a.id == id) else {
            return;
        };
        self.account_form = AccountForm::from_account(a, &self.profile_dir);
        self.set_accounts_page(AccountsPage::Form);
    }

    /// Check every account's incoming and outgoing servers in the
    /// background (no mail is sent). Results land in `account_health` via
    /// `poll_pending`.
    pub(crate) fn check_all_account_health(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .profile
            .accounts
            .iter()
            .map(|a| a.id.clone())
            .collect();
        self.check_accounts_health(ids, cx);
    }

    fn check_accounts_health(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let accounts: Vec<Account> = self
            .profile
            .accounts
            .iter()
            .filter(|a| ids.contains(&a.id))
            .cloned()
            .collect();
        for a in &accounts {
            self.account_health
                .insert(a.id.clone(), AccountHealthState::Checking);
        }
        if accounts.is_empty() {
            return;
        }
        let tx = self.health_tx.clone();
        let profile_dir = self.profile_dir.clone();
        thread::spawn(move || {
            let workers = accounts.len().min(6);
            let ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
            let queue = std::sync::Mutex::new(accounts.into_iter());
            let completed = std::sync::Mutex::new(std::collections::HashSet::new());
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let tx = tx.clone();
                    let profile_dir = profile_dir.clone();
                    let queue = &queue;
                    let completed = &completed;
                    scope.spawn(move || loop {
                        let next = queue
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .next();
                        let Some(account) = next else { break };
                        let health =
                            bya_app::health::check_account_health(&account, &profile_dir);
                        completed
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(account.id.clone());
                        if tx.send((account.id.clone(), health)).is_err() {
                            break;
                        }
                    });
                }
            });
            // Ensure no account stays stuck in Checking if a worker panicked.
            let done = completed.into_inner().unwrap_or_else(|e| e.into_inner());
            for id in ids {
                if !done.contains(&id) {
                    let err = bya_app::health::CheckStatus::Failed("check failed".into());
                    let _ = tx.send((
                        id,
                        bya_app::health::AccountHealth {
                            incoming: err.clone(),
                            outgoing: err,
                        },
                    ));
                }
            }
        });
        self.start_poll(cx);
    }

    fn manual_account(&mut self) {
        self.account_form = AccountForm::blank();
        self.set_accounts_page(AccountsPage::Form);
        self.focus_request = Some(FieldId::AcctName);
    }

    /// Escape on an Accounts sub-page goes back to the list.
    pub(crate) fn accounts_back(&mut self) -> bool {
        if self.confirm_remove_account.is_some() {
            self.confirm_remove_account = None;
            return true;
        }
        if self.show_accounts && self.accounts_page != AccountsPage::List {
            self.set_accounts_page(AccountsPage::List);
            return true;
        }
        false
    }

    /// Called by `poll_pending` when a browser sign-in started from
    /// Accounts finishes; a new account lands back on the list, a failure
    /// stays on the page with the error beside the options.
    pub(crate) fn account_signin_finished(&mut self, result: Result<(), String>) {
        if !std::mem::take(&mut self.account_signin_active) {
            return;
        }
        match result {
            Ok(()) => {
                if self.accounts_page == AccountsPage::Form {
                    self.account_form.oauth_connected = true;
                }
                if self.show_accounts && self.accounts_page == AccountsPage::Choose {
                    self.set_accounts_page(AccountsPage::List);
                }
            }
            Err(e) => self.account_form.fail(None, e),
        }
    }

    // ------------------------------------------------------------------ save

    /// Validate the form and add or update the account. Returns true when
    /// it was saved; otherwise focuses the field the error belongs to.
    pub(crate) fn save_account_form(&mut self, cx: &mut Context<Self>) -> bool {
        let saved = self.try_save_account(cx);
        if !saved {
            self.focus_request = self.account_form.error_field;
        }
        saved
    }

    fn try_save_account(&mut self, cx: &mut Context<Self>) -> bool {
        self.account_form.error.clear();
        self.account_form.error_field = None;
        let f = &self.account_form;
        let email = f.email.trim().to_string();
        if email.is_empty() || !email.contains('@') {
            self.account_form.fail(
                Some(FieldId::AcctEmail),
                "Enter an email address, like you@example.com.",
            );
            return false;
        }
        let existing = f
            .editing
            .as_ref()
            .and_then(|id| self.profile.accounts.iter().find(|a| &a.id == id))
            .cloned();
        if self.profile.accounts.iter().any(|a| {
            a.email.eq_ignore_ascii_case(&email)
                && existing.as_ref().is_none_or(|cur| cur.id != a.id)
        }) {
            self.account_form.fail(
                Some(FieldId::AcctEmail),
                "This address is already set up. Edit it from the account list.",
            );
            return false;
        }
        let user = |u: &str| {
            if u.trim().is_empty() {
                email.clone()
            } else {
                u.trim().to_string()
            }
        };
        let mk = |host: &str, u: &str, sec: Security, proto: Proto| {
            server_from(host, &user(u), sec, default_port(proto, sec), "")
        };
        // An account that had both IMAP and POP3 keeps the one the form
        // is not showing.
        let keep_other = existing
            .as_ref()
            .filter(|a| a.imap.is_some() && a.pop3.is_some());
        let mut imap = if f.incoming_pop3 {
            keep_other.and_then(|a| a.imap.clone())
        } else {
            mk(&f.imap_host, &f.imap_user, f.imap_sec, Proto::Imap)
        };
        let mut pop3 = if f.incoming_pop3 {
            mk(&f.pop3_host, &f.pop3_user, f.pop3_sec, Proto::Pop3)
        } else {
            keep_other.and_then(|a| a.pop3.clone())
        };
        let mut smtp = mk(&f.smtp_host, &f.smtp_user, f.smtp_sec, Proto::Smtp);
        let incoming_field = if f.incoming_pop3 {
            FieldId::Pop3Host
        } else {
            FieldId::ImapHost
        };
        if imap.is_none() && pop3.is_none() && smtp.is_none() {
            self.account_form.fail(
                Some(incoming_field),
                "Enter an incoming or outgoing mail server.",
            );
            return false;
        }

        if f.use_oauth {
            let oauth = match bya_app::accounts::resolve_oauth_config(
                &self.profile_dir,
                form_oauth_provider(f),
                Some(f.oauth_client_id.clone()),
                Some(f.oauth_secret_env.clone()),
            ) {
                Ok(o) => o,
                Err(e) => {
                    self.account_form.show_advanced = true;
                    self.account_form
                        .fail(Some(FieldId::OauthClientId), e.to_string());
                    return false;
                }
            };
            for c in [&mut imap, &mut pop3, &mut smtp].into_iter().flatten() {
                c.oauth = Some(oauth.clone());
                c.password_env = None;
                c.password_keychain = None;
            }
        } else {
            let env = f.password_env.trim().to_string();
            let keychain = if !f.password.is_empty() {
                let label = f.saved_keychain.clone().unwrap_or_else(|| email.clone());
                if let Err(e) = keychain_set(&label, &f.password) {
                    self.account_form.fail(
                        Some(FieldId::AcctPassword),
                        format!("Couldn’t save the password to the keychain: {}", e),
                    );
                    return false;
                }
                Some(label)
            } else if env.is_empty() {
                match f.saved_keychain.clone() {
                    Some(label) => Some(label),
                    None => {
                        self.account_form
                            .fail(Some(FieldId::AcctPassword), "Enter the account’s password.");
                        return false;
                    }
                }
            } else {
                None
            };
            for c in [&mut imap, &mut pop3, &mut smtp].into_iter().flatten() {
                c.oauth = None;
                c.password_keychain = keychain.clone();
                c.password_env = (keychain.is_none() && !env.is_empty()).then(|| env.clone());
            }
        }

        let id = match &existing {
            Some(a) => a.id.clone(),
            None => {
                let base = email.split('@').next().unwrap_or("account").to_string();
                let mut id = base.clone();
                let mut n = 2;
                while self.profile.accounts.iter().any(|a| a.id == id) {
                    id = format!("{}-{}", base, n);
                    n += 1;
                }
                id
            }
        };
        let acc = Account {
            id,
            name: if f.name.trim().is_empty() {
                email.clone()
            } else {
                f.name.trim().to_string()
            },
            email: email.clone(),
            imap,
            pop3,
            smtp,
            signature: sig_from_form(&f.signature),
            sync_exclude_folders: f
                .exclude_folders
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        };
        let is_new = existing.is_none();
        let sign_in = f.use_oauth && is_new;
        if sign_in && self.pending.is_some() {
            self.account_form
                .fail(None, "Sync is running — wait for it to finish before signing in.");
            return false;
        }
        self.profile.upsert_account(acc);
        if let Err(e) = self.profile.save(&self.profile_dir) {
            self.account_form
                .fail(None, format!("Couldn’t save the account: {}", e));
            return false;
        }
        if sign_in {
            // Reads the form, so before it is reset below.
            self.start_oauth_signin(cx);
            if !self.account_form.error.is_empty() {
                return false;
            }
        }
        self.restart_sync_timer(cx);
        self.start_idle_watcher();
        self.set_status(if is_new {
            format!("Added {}", email)
        } else {
            format!("Saved {}", email)
        });
        self.set_accounts_page(AccountsPage::List);
        true
    }

    fn remove_account(&mut self, id: &str) {
        let Some(email) = self
            .profile
            .accounts
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.email.clone())
        else {
            return;
        };
        self.profile.accounts.retain(|a| a.id != id);
        match self.profile.save(&self.profile_dir) {
            Ok(()) => self.set_status(format!("Removed {}", email)),
            Err(e) => self.set_status(format!("Couldn’t remove {}: {}", email, e)),
        }
        self.account_health.remove(id);
        self.confirm_remove_account = None;
        self.set_accounts_page(AccountsPage::List);
    }

    fn reorder_account(&mut self, from_id: &str, to_id: &str) {
        if reorder_accounts(&mut self.profile.accounts, from_id, to_id) {
            self.persist_account_order();
        }
    }

    fn shift_account(&mut self, id: &str, delta: isize) {
        if shift_account(&mut self.profile.accounts, id, delta) {
            self.persist_account_order();
        }
    }

    fn persist_account_order(&mut self) {
        match self.profile.save(&self.profile_dir) {
            Ok(()) => self.set_status("Account order updated"),
            Err(e) => self.set_status(format!("Couldn’t save account order: {}", e)),
        }
    }

    // ---------------------------------------------------------------- render

    pub(crate) fn accounts_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.accounts_page {
            AccountsPage::List => {
                let body = self.accounts_list(cx);
                self.overlay_shell("Settings", SETTINGS_W, SETTINGS_H, cx, body)
            }
            AccountsPage::Choose => {
                let body = self.accounts_choose(cx);
                self.overlay_shell("Add account", SETTINGS_W, SETTINGS_H, cx, body)
            }
            AccountsPage::Form => {
                let (body, footer) = self.account_form_view(cx);
                let title = if self.account_form.editing.is_some() {
                    "Edit account"
                } else {
                    "Add account"
                };
                self.overlay_shell_with_footer(
                    title,
                    SETTINGS_W,
                    SETTINGS_H,
                    cx,
                    body,
                    Some(footer),
                )
            }
        }
    }

    fn back_to_accounts(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .flex()
            // Pull the ghost button's own padding back so its icon sits
            // on the content edge like the headings below it.
            .ml(gpui::rems(-0.5))
            .child(
                Button::new("acct-back")
                    .ghost()
                    .small()
                    .icon(Icon::new(KitIcon::ChevronLeft))
                    .label("Accounts")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.set_accounts_page(AccountsPage::List);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn accounts_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .child(self.settings_tabs(4, cx));

        if self.profile.accounts.is_empty() {
            return body
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .py_12()
                        .child(Icon::new(KitIcon::Mail).large().text_color(p.muted))
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("No accounts yet"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.muted)
                                .child("Add an email account to send and receive mail."),
                        )
                        .child(div().flex().pt_2().child(Self::action_button(
                            "acct-add-empty",
                            KitIcon::Plus,
                            "Add account…",
                            BtnStyle::Normal,
                            true,
                            cx,
                            |app, _cx| app.set_accounts_page(AccountsPage::Choose),
                        ))),
                )
                .into_any_element();
        }

        let any_checking = self
            .account_health
            .values()
            .any(|s| matches!(s, AccountHealthState::Checking));
        let count = self.profile.accounts.len();
        let can_reorder = count > 1;
        if can_reorder {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child("Drag the ☰ handle (or use the arrows) to reorder accounts. This order controls the sidebar; the first account is the default."),
            );
        }
        let mut list = div()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .overflow_hidden();
        for (i, a) in self.profile.accounts.iter().enumerate() {
            let id = a.id.clone();
            let id2 = a.id.clone();
            let drop_id = a.id.clone();
            let up_id = a.id.clone();
            let down_id = a.id.clone();
            let display = if a.name.is_empty() || a.name == a.email {
                a.email.clone()
            } else {
                a.name.clone()
            };
            let show_email = display != a.email;
            let drag_payload = DraggedAccount {
                id: a.id.clone(),
                label: display.clone(),
                bg: p.surface,
                fg: p.fg,
                border: p.accent,
            };
            let drop_accent = p.accent;
            let mut row = div()
                .id(SharedString::from(format!("acct-row-{}", a.id)))
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .when(i > 0, |d| d.border_t_1().border_color(p.border))
                .hover(|s| s.bg(p.hover))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    app.edit_account(&id);
                    cx.notify();
                }));
            if can_reorder {
                let handle = div()
                    .id(SharedString::from(format!("acct-drag-{}", a.id)))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(22.0))
                    .h(px(28.0))
                    .rounded_sm()
                    .cursor(gpui::CursorStyle::OpenHand)
                    .hover(|s| s.bg(p.fg.opacity(0.08)))
                    .on_click(|_ev, _w, cx| cx.stop_propagation())
                    .tooltip(|w, cx| Tooltip::new("Drag to reorder").build(w, cx))
                    .on_drag(drag_payload, |drag, _pos, _w, cx| cx.new(|_| drag.clone()))
                    .child(Icon::new(KitIcon::Menu).size(px(14.0)).text_color(p.muted));
                let arrows = div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        Button::new(SharedString::from(format!("acct-up-{}", a.id)))
                            .ghost()
                            .xsmall()
                            .disabled(i == 0)
                            .icon(Icon::new(KitIcon::ChevronUp).size(px(11.0)))
                            .tooltip("Move up")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.shift_account(&up_id, -1);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("acct-down-{}", a.id)))
                            .ghost()
                            .xsmall()
                            .disabled(i + 1 >= count)
                            .icon(Icon::new(KitIcon::ChevronDown).size(px(11.0)))
                            .tooltip("Move down")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.shift_account(&down_id, 1);
                                cx.notify();
                            })),
                    );
                row = row
                    .drag_over::<DraggedAccount>(move |style, _drag, _w, _cx| {
                        style
                            .border_t_2()
                            .border_color(drop_accent)
                            .bg(drop_accent.opacity(0.08))
                    })
                    .on_drop(cx.listener(move |app, dragged: &DraggedAccount, _w, cx| {
                        app.reorder_account(&dragged.id, &drop_id);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(handle)
                            .child(arrows),
                    );
            }
            list = list.child(
                row.child(self.avatar(&display, 32.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(display),
                                    )
                                    .when(i == 0 && self.profile.accounts.len() > 1, |d| {
                                        d.child(
                                            div()
                                                .flex_none()
                                                .text_xs()
                                                .text_color(p.muted)
                                                .child("Default"),
                                        )
                                    }),
                            )
                            .when(show_email, |d| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.muted)
                                        .child(a.email.clone()),
                                )
                            }),
                    )
                    .child(self.account_health_badge(&a.id, cx))
                    .child(
                        div()
                            .flex_none()
                            .w_20()
                            .text_xs()
                            .text_color(p.muted)
                            .text_right()
                            .child(account_kind(a)),
                    )
                    .child(
                        Button::new(SharedString::from(format!("acct-edit-{}", a.id)))
                            .small()
                            .outline()
                            .label("Edit…")
                            .on_click(cx.listener(move |app, _ev, _w, cx| {
                                cx.stop_propagation();
                                app.edit_account(&id2);
                                cx.notify();
                            })),
                    ),
            );
        }
        body = body
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(Self::action_button(
                        "acct-add",
                        KitIcon::Plus,
                        "Add account…",
                        BtnStyle::Normal,
                        true,
                        cx,
                        |app, _cx| app.set_accounts_page(AccountsPage::Choose),
                    ))
                    .child(Self::action_button(
                        "acct-check",
                        KitIcon::RefreshCw,
                        if any_checking { "Checking…" } else { "Check connections" },
                        BtnStyle::Normal,
                        !any_checking,
                        cx,
                        |app, cx| app.check_all_account_health(cx),
                    )),
            );
        body.into_any_element()
    }

    /// Status badge for one account row in Settings › Accounts: green
    /// "Connected" only when both incoming and outgoing sign-in work;
    /// otherwise amber "Not connected" naming which direction failed.
    fn account_health_badge(&self, account_id: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let state = self.account_health.get(account_id);
        let checking = matches!(state, Some(AccountHealthState::Checking));
        let mut tip: Option<SharedString> = None;
        let (color, label, detail) = match state {
            None => (p.muted, "Not checked".to_string(), None),
            Some(AccountHealthState::Checking) => (p.muted, "Checking…".to_string(), None),
            Some(AccountHealthState::Done(h)) if h.is_connected() => (
                p.success,
                "Connected".to_string(),
                None,
            ),
            Some(AccountHealthState::Done(h)) => {
                let incoming_ok = h.incoming.is_ok();
                let outgoing_ok = h.outgoing.is_ok();
                let detail = match (incoming_ok, outgoing_ok) {
                    (false, false) => "Incoming & outgoing failed",
                    (false, true) => "Incoming failed",
                    (true, false) => "Outgoing failed",
                    (true, true) => "",
                };
                let mut lines = Vec::new();
                if let Some(e) = h.incoming.error() {
                    lines.push(format!("Incoming: {e}"));
                }
                if let Some(e) = h.outgoing.error() {
                    lines.push(format!("Outgoing: {e}"));
                }
                if !lines.is_empty() {
                    tip = Some(lines.join("\n").into());
                }
                (p.warning, "Not connected".to_string(), Some(detail.to_string()))
            }
        };
        let icon = if checking {
            Spinner::new().small().into_any_element()
        } else {
            div()
                .flex_none()
                .size(px(8.0))
                .rounded_full()
                .bg(color)
                .into_any_element()
        };
        let mut badge = div()
            .id(SharedString::from(format!("acct-health-{}", account_id)))
            .flex_none()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(1.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(icon)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .child(label),
                    ),
            );
        if let Some(detail) = detail {
            badge = badge.child(div().text_xs().text_color(p.muted).child(detail));
        }
        if let Some(tip) = tip {
            badge
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .into_any_element()
        } else {
            badge.into_any_element()
        }
    }

    fn accounts_choose(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let busy = self.pending.is_some();
        let waiting = self
            .account_signin_active
            .then_some(self.account_signin_provider);
        let no_client = |provider| {
            bya_proto::oauth::default_client_id(provider, &self.profile_dir).is_none()
        };

        let option = |id: &'static str,
                      title: &'static str,
                      desc: &'static str,
                      waiting_here: bool,
                      unavailable: Option<&'static str>,
                      cx: &mut Context<Self>,
                      f: fn(&mut ByaMailApp, &mut Context<ByaMailApp>)| {
            let enabled = !busy && unavailable.is_none();
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_lg()
                .border_1()
                .border_color(p.border)
                .when(enabled, |d| {
                    d.hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            f(app, cx);
                            cx.notify();
                        }))
                })
                .when(busy && !waiting_here, |d| d.opacity(0.5))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .when(unavailable.is_some(), |d| d.text_color(p.muted))
                                .child(title),
                        )
                        .child(div().text_xs().text_color(p.muted).child(if waiting_here {
                            "Waiting for you to finish signing in, in your browser…"
                        } else {
                            unavailable.unwrap_or(desc)
                        })),
                )
                .child(if waiting_here {
                    Spinner::new().small().into_any_element()
                } else if unavailable.is_some() {
                    div().into_any_element()
                } else {
                    Icon::new(KitIcon::ChevronRight)
                        .small()
                        .text_color(p.muted)
                        .into_any_element()
                })
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .child(self.back_to_accounts(cx))
            .child(
                div()
                    .pb_1()
                    .text_sm()
                    .text_color(p.muted)
                    .child("Choose where your email is hosted."),
            )
            .child(option(
                "acct-choose-google",
                "Google",
                "Gmail and Google Workspace. Sign in with your browser.",
                waiting == Some(OAuthProvider::Google),
                no_client(OAuthProvider::Google).then_some(
                    "Not set up in this build. Add your own Google OAuth client \
                     (GOOGLE_OAUTH_CLIENT_ID and GOOGLE_OAUTH_SECRET) to the profile’s .env file.",
                ),
                cx,
                |app, cx| app.start_account_signin(OAuthProvider::Google, cx),
            ))
            .child(option(
                "acct-choose-microsoft",
                "Microsoft",
                "Microsoft 365, Outlook.com and Hotmail. Sign in with your browser. Mail only.",
                waiting == Some(OAuthProvider::Microsoft),
                no_client(OAuthProvider::Microsoft).then_some(
                    "Not set up in this build. Add MICROSOFT_OAUTH_CLIENT_ID to the profile’s .env file.",
                ),
                cx,
                |app, cx| app.start_account_signin(OAuthProvider::Microsoft, cx),
            ))
            .child(option(
                "acct-choose-manual",
                "Other mail account",
                "Enter IMAP or POP3 and SMTP server settings yourself.",
                false,
                None,
                cx,
                |app, _cx| app.manual_account(),
            ));
        if !self.account_form.error.is_empty() {
            body = body.child(error_line(&p, &self.account_form.error));
        }
        body.into_any_element()
    }

    /// One-click Google / Microsoft account from the chooser.
    fn start_account_signin(&mut self, provider: OAuthProvider, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            self.account_form
                .fail(None, "Sync is running — wait a moment and try signing in again.");
            return;
        }
        self.account_form.error.clear();
        self.start_oauth_oneclick(provider, cx);
        if self.pending.is_some() && self.account_form.error.is_empty() {
            self.account_signin_active = true;
            self.account_signin_provider = provider;
        }
    }

    fn account_form_view(&self, cx: &mut Context<Self>) -> (gpui::AnyElement, gpui::AnyElement) {
        let p = palette(cx);
        let f = &self.account_form;
        let editing = f.editing.is_some();

        let input = |field: FieldId, id: &'static str, cx: &mut Context<Self>| {
            self.text_input(field, id, false, cx)
        };
        let text_field = |label: &'static str,
                          field_id: FieldId,
                          id: &'static str,
                          desc: Option<String>,
                          cx: &mut Context<Self>| {
            let mut fl = field().label(label).child(input(field_id, id, cx));
            if let Some(e) = f.error_for(field_id) {
                fl = fl.error(e);
            } else if let Some(d) = desc {
                fl = fl.description(d);
            }
            fl
        };

        // Identity.
        let identity = h_form()
            .child(text_field(
                "Name",
                FieldId::AcctName,
                "acct-name",
                Some("Shown to people you write to.".into()),
                cx,
            ))
            .child(text_field(
                "Email",
                FieldId::AcctEmail,
                "acct-email",
                None,
                cx,
            ))
            .child(text_field(
                "Signature",
                FieldId::AcctSignature,
                "acct-signature",
                Some("Added below messages you write. Type \\n to start a new line.".into()),
                cx,
            ));

        // Incoming.
        let (in_host, in_user, in_sec, in_proto) = if f.incoming_pop3 {
            (
                FieldId::Pop3Host,
                FieldId::Pop3User,
                f.pop3_sec,
                Proto::Pop3,
            )
        } else {
            (
                FieldId::ImapHost,
                FieldId::ImapUser,
                f.imap_sec,
                Proto::Imap,
            )
        };
        let incoming = h_form()
            .child(field().label("Protocol").child(segmented(
                "acct-proto",
                &["IMAP", "POP3"],
                usize::from(f.incoming_pop3),
                cx,
                |app, ix| app.account_form.incoming_pop3 = ix == 1,
            )))
            .child(text_field(
                "Server",
                in_host,
                if f.incoming_pop3 {
                    "acct-pop3-host"
                } else {
                    "acct-imap-host"
                },
                Some(port_hint(in_proto, in_sec)),
                cx,
            ))
            .child(text_field(
                "Username",
                in_user,
                if f.incoming_pop3 {
                    "acct-pop3-user"
                } else {
                    "acct-imap-user"
                },
                None,
                cx,
            ))
            .child(field().label("Security").child(security_picker(
                if f.incoming_pop3 {
                    "acct-pop3-sec"
                } else {
                    "acct-imap-sec"
                },
                in_sec,
                cx,
                move |app, s| {
                    if app.account_form.incoming_pop3 {
                        app.account_form.pop3_sec = s
                    } else {
                        app.account_form.imap_sec = s
                    }
                },
            )));

        // Outgoing.
        let outgoing = h_form()
            .child(text_field(
                "Server",
                FieldId::SmtpHost,
                "acct-smtp-host",
                Some(port_hint(Proto::Smtp, f.smtp_sec)),
                cx,
            ))
            .child(text_field(
                "Username",
                FieldId::SmtpUser,
                "acct-smtp-user",
                None,
                cx,
            ))
            .child(field().label("Security").child(security_picker(
                "acct-smtp-sec",
                f.smtp_sec,
                cx,
                |app, s| app.account_form.smtp_sec = s,
            )));

        // Sign-in.
        let provider = form_oauth_provider(f).label();
        let mut signin = h_form().child(field().label("Method").child(segmented(
            "acct-auth",
            &["Password", "Browser sign-in"],
            usize::from(f.use_oauth),
            cx,
            |app, ix| app.account_form.use_oauth = ix == 1,
        )));
        if f.use_oauth {
            if editing {
                let signing_in = self.pending.is_some()
                    && self.account_signin_active
                    && self.account_signin_provider == form_oauth_provider(f);
                let (status_label, status_color) = if signing_in {
                    ("Signing in…", p.warning)
                } else if f.oauth_connected {
                    ("Connected", p.success)
                } else {
                    ("Not connected", p.warning)
                };
                let status_icon = if signing_in {
                    Spinner::new().small().into_any_element()
                } else {
                    div()
                        .flex_none()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(status_color)
                        .into_any_element()
                };
                let status = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(status_icon)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(status_color)
                            .child(status_label),
                    );
                let (desc, button_label, button_style) = if signing_in {
                    (
                        "Waiting for browser sign-in — finish it in your browser.".to_string(),
                        "Signing in…",
                        BtnStyle::Normal,
                    )
                } else if f.oauth_connected {
                    (
                        format!(
                            "Signed in with {}. Your password never reaches Bya Mail.",
                            provider
                        ),
                        "Sign in again…",
                        BtnStyle::Normal,
                    )
                } else {
                    (
                        format!(
                            "Not connected yet. Sign in with {} in your browser — your password never reaches Bya Mail.",
                            provider
                        ),
                        "Sign in…",
                        BtnStyle::Primary,
                    )
                };
                signin = signin
                    .child(field().label("Status").child(status))
                    .child(
                        field().description(desc).child(div().flex().child(self.button(
                            "acct-oauth",
                            button_label,
                            button_style,
                            self.pending.is_none(),
                            cx,
                            |app, cx| app.start_oauth_signin(cx),
                        ))),
                    );
            } else {
                let desc = format!(
                    "Sign in with {} in your browser when you save. Your password never reaches Bya Mail.",
                    provider
                );
                signin = signin.child(field().description(desc).child(div()));
            }
        } else {
            let desc = if !f.password_env.trim().is_empty() && f.saved_keychain.is_none() {
                format!(
                    "Read from ${} when mail syncs. Enter a password to keep it in the system keychain instead.",
                    f.password_env.trim()
                )
            } else if f.saved_keychain.is_some() {
                "Saved in the system keychain. Leave blank to keep it.".to_string()
            } else {
                "Saved in the system keychain, never in Bya Mail’s files.".to_string()
            };
            signin = signin.child(text_field(
                "Password",
                FieldId::AcctPassword,
                "acct-password",
                Some(desc),
                cx,
            ));
        }

        // Advanced.
        let advanced_toggle = Button::new("acct-advanced")
            .ghost()
            .small()
            .icon(Icon::new(if f.show_advanced {
                KitIcon::ChevronDown
            } else {
                KitIcon::ChevronRight
            }))
            .label("Advanced")
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.account_form.show_advanced = !app.account_form.show_advanced;
                cx.notify();
            }));
        let mut advanced = h_form();
        if f.use_oauth {
            advanced = advanced
                .child(text_field(
                    "OAuth client ID",
                    FieldId::OauthClientId,
                    "acct-oauth-id",
                    Some(format!("Leave blank to use the default {} client.", provider)),
                    cx,
                ))
                .child(text_field(
                    "Secret variable",
                    FieldId::OauthSecretEnv,
                    "acct-oauth-secret",
                    Some("Environment variable holding the client secret. Leave blank for the default.".into()),
                    cx,
                ));
        } else {
            advanced = advanced.child(text_field(
                "Password variable",
                FieldId::PasswordEnv,
                "acct-pw-env",
                Some(
                    "Read the password from this environment variable instead of the keychain."
                        .into(),
                ),
                cx,
            ));
        }
        advanced = advanced.child(text_field(
            "Skip folders",
            FieldId::ExcludeFolders,
            "acct-exclude",
            Some("Folders not to sync, separated by commas.".into()),
            cx,
        ));

        let section = |title: &'static str, content: gpui::AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(content)
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap_6()
            .p_5()
            .child(self.back_to_accounts(cx))
            .child(section("Identity", identity.into_any_element()))
            .child(section("Incoming mail", incoming.into_any_element()))
            .child(section("Outgoing mail (SMTP)", outgoing.into_any_element()))
            .child(section("Sign-in", signin.into_any_element()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().flex().ml(gpui::rems(-0.5)).child(advanced_toggle))
                    .when(f.show_advanced, |d| d.child(advanced)),
            );

        if let Some(id) = f.editing.clone() {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_4()
                    .pt_4()
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Remove account"))
                            .child(div().text_xs().text_color(p.muted).child(
                                "Stops syncing and sending from this account. Nothing is deleted from the server.",
                            )),
                    )
                    .child(self.button("acct-remove", "Remove…", BtnStyle::Danger, true, cx, move |app, _cx| {
                        app.confirm_remove_account = Some(id.clone());
                    })),
            );
        }

        let commit = match (editing, f.use_oauth) {
            (true, _) => "Save",
            (false, true) => "Add and sign in…",
            (false, false) => "Add account",
        };
        let general_error =
            (f.error_field.is_none() && !f.error.is_empty()).then(|| f.error.clone());
        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when_some(general_error, |d, e| d.child(error_line(&p, &e))),
            )
            .child(self.button(
                "acct-cancel",
                "Cancel",
                BtnStyle::Normal,
                true,
                cx,
                |app, _cx| app.set_accounts_page(AccountsPage::List),
            ))
            .child(self.button(
                "acct-save",
                commit,
                BtnStyle::Primary,
                self.pending.is_none() || !f.use_oauth,
                cx,
                |app, cx| {
                    app.save_account_form(cx);
                },
            ));
        (body.into_any_element(), footer.into_any_element())
    }

    pub(crate) fn confirm_remove_account_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        let id = self.confirm_remove_account.clone().unwrap_or_default();
        let email = self
            .profile
            .accounts
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.email.clone())
            .unwrap_or_default();
        let body = div()
            .p_5()
            .text_sm()
            .text_color(p.muted)
            .child("Bya Mail stops syncing and sending from this account. Messages already downloaded stay on this computer, and nothing is deleted from the server.");
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap_2()
            .child(self.button(
                "acct-remove-cancel",
                "Cancel",
                BtnStyle::Normal,
                true,
                cx,
                |app, _cx| app.confirm_remove_account = None,
            ))
            .child(self.button(
                "acct-remove-yes",
                "Remove",
                BtnStyle::Danger,
                true,
                cx,
                move |app, _cx| app.remove_account(&id),
            ));
        self.overlay_shell_with_footer(
            &format!("Remove “{}”?", truncate(&email, 40)),
            460.0,
            220.0,
            cx,
            body.into_any_element(),
            Some(footer.into_any_element()),
        )
    }
}

fn port_hint(proto: Proto, sec: Security) -> String {
    format!(
        "Uses port {}. Add :port to the server for a different one.",
        default_port(proto, sec)
    )
}

fn error_line(p: &Palette, msg: &str) -> gpui::AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(p.danger)
        .child(Icon::new(KitIcon::CircleAlert).xsmall())
        .child(div().min_w_0().child(msg.to_string()))
        .into_any_element()
}

/// Small segmented choice; `set` gets the clicked index.
fn segmented(
    id: &'static str,
    labels: &[&'static str],
    selected: usize,
    cx: &mut Context<ByaMailApp>,
    set: impl Fn(&mut ByaMailApp, usize) + 'static,
) -> gpui::AnyElement {
    let app = cx.weak_entity();
    let mut bar = TabBar::new(id).segmented().small().selected_index(selected);
    for l in labels {
        bar = bar.child(Tab::new().label(*l));
    }
    div()
        .flex()
        .child(bar.on_click(move |ix, _w, cx| {
            let ix = *ix;
            let _ = app.update(cx, |app, cx| {
                app.account_form.error.clear();
                app.account_form.error_field = None;
                set(app, ix);
                cx.notify();
            });
        }))
        .into_any_element()
}

fn security_picker(
    id: &'static str,
    current: Security,
    cx: &mut Context<ByaMailApp>,
    set: impl Fn(&mut ByaMailApp, Security) + 'static,
) -> gpui::AnyElement {
    const OPTIONS: [Security; 3] = [Security::Tls, Security::StartTls, Security::Plain];
    let selected = OPTIONS.iter().position(|s| *s == current).unwrap_or(0);
    segmented(
        id,
        &["SSL/TLS", "STARTTLS", "None"],
        selected,
        cx,
        move |app, ix| set(app, OPTIONS[ix]),
    )
}

#[derive(Clone)]
struct DraggedAccount {
    id: String,
    label: String,
    bg: gpui::Hsla,
    fg: gpui::Hsla,
    border: gpui::Hsla,
}

impl Render for DraggedAccount {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py(px(6.0))
            .rounded_md()
            .border_1()
            .border_color(self.border)
            .bg(self.bg.opacity(0.95))
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.fg)
            .shadow_md()
            .child(Icon::new(KitIcon::Menu).size(px(14.0)).text_color(self.border))
            .child(self.label.clone())
    }
}

/// Move account `from_id` to the current index of `to_id`. Returns `true`
/// if the slice order actually changed.
pub(crate) fn reorder_accounts(accounts: &mut Vec<Account>, from_id: &str, to_id: &str) -> bool {
    if from_id == to_id {
        return false;
    }
    let Some(from) = accounts.iter().position(|a| a.id == from_id) else {
        return false;
    };
    let Some(to) = accounts.iter().position(|a| a.id == to_id) else {
        return false;
    };
    let acc = accounts.remove(from);
    accounts.insert(to, acc);
    true
}

/// Move account `id` up (`delta = -1`) or down (`delta = 1`) one slot.
pub(crate) fn shift_account(accounts: &mut Vec<Account>, id: &str, delta: isize) -> bool {
    let Some(from) = accounts.iter().position(|a| a.id == id) else {
        return false;
    };
    let target = from as isize + delta;
    if target < 0 || target as usize >= accounts.len() || target as usize == from {
        return false;
    }
    accounts.swap(from, target as usize);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srv(host: &str, port: u16, sec: Security, user: &str) -> ServerConfig {
        ServerConfig {
            host: host.into(),
            port,
            security: sec,
            username: user.into(),
            password_env: None,
            password_keychain: Some("me@example.com".into()),
            oauth: None,
        }
    }

    #[test]
    fn form_round_trips_account_fields() {
        let a = Account {
            id: "me".into(),
            name: "Me".into(),
            email: "me@example.com".into(),
            imap: Some(srv(
                "imap.example.com",
                993,
                Security::Tls,
                "me@example.com",
            )),
            pop3: None,
            smtp: Some(srv("smtp.example.com", 2525, Security::StartTls, "other")),
            signature: Some("Bye\nMe".into()),
            sync_exclude_folders: vec!["Spam".into(), "Old".into()],
        };
        let f = AccountForm::from_account(&a, Path::new("/nonexistent"));
        assert_eq!(f.editing.as_deref(), Some("me"));
        assert_eq!(f.imap_host, "imap.example.com");
        assert_eq!(
            f.imap_user, "",
            "username equal to email shows the placeholder"
        );
        assert_eq!(f.smtp_host, "smtp.example.com:2525");
        assert_eq!(f.smtp_user, "other");
        assert_eq!(f.smtp_sec, Security::StartTls);
        assert!(!f.incoming_pop3);
        assert!(!f.use_oauth);
        assert_eq!(f.saved_keychain.as_deref(), Some("me@example.com"));
        assert_eq!(f.signature, "Bye\\nMe");
        assert_eq!(f.exclude_folders, "Spam, Old");
    }

    #[test]
    fn pop3_only_account_selects_pop3() {
        let a = Account {
            id: "w".into(),
            name: "w@x.com".into(),
            email: "w@x.com".into(),
            imap: None,
            pop3: Some(srv("pop.x.com", 110, Security::StartTls, "w")),
            smtp: None,
            signature: None,
            sync_exclude_folders: vec![],
        };
        let f = AccountForm::from_account(&a, Path::new("/nonexistent"));
        assert!(f.incoming_pop3);
        assert_eq!(f.name, "", "name equal to email is left blank");
        assert_eq!(f.pop3_host, "pop.x.com");
        assert_eq!(account_kind(&a), "POP3");
    }

    fn dummy_acc(id: &str) -> Account {
        Account {
            id: id.into(),
            name: id.into(),
            email: format!("{id}@example.com"),
            imap: None,
            pop3: None,
            smtp: None,
            signature: None,
            sync_exclude_folders: vec![],
        }
    }

    #[test]
    fn reorder_and_shift_accounts() {
        let mut list = vec![dummy_acc("a"), dummy_acc("b"), dummy_acc("c"), dummy_acc("d")];
        fn ids(xs: &[Account]) -> Vec<&str> { xs.iter().map(|a| a.id.as_str()).collect() }

        assert!(reorder_accounts(&mut list, "c", "a"));
        assert_eq!(ids(&list), vec!["c", "a", "b", "d"]);

        assert!(reorder_accounts(&mut list, "c", "d"));
        assert_eq!(ids(&list), vec!["a", "b", "d", "c"]);

        assert!(!reorder_accounts(&mut list, "a", "a"));
        assert!(!reorder_accounts(&mut list, "missing", "a"));

        assert!(shift_account(&mut list, "d", -1));
        assert_eq!(ids(&list), vec!["a", "d", "b", "c"]);
        assert!(!shift_account(&mut list, "a", -1));
        assert!(!shift_account(&mut list, "c", 1));
        assert!(shift_account(&mut list, "a", 1));
        assert_eq!(ids(&list), vec!["d", "a", "b", "c"]);
    }
}
