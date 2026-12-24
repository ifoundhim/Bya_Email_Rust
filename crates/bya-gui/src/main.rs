// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// UI behaviour modelled on Mozilla Thunderbird's mail tab (XUL mail
// tab / jsaccount) (MPL-2.0); see NOTICE.

//! Bya Mail GUI: a Thunderbird-style desktop mail client built with GPUI
//! (Zed's GPU-accelerated UI framework) on top of the same
//! bya-core/mime/store/proto crates as the CLI.
//!
//! Layout mirrors a modern desktop mail client: toolbar on top, folder
//! pane left, message list centre, reading pane right, status bar bottom.
//! Compose, address book, and account settings are modal overlays.

// Release builds on Windows are GUI-subsystem apps (no console window).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod accounts_view;
mod calendar_view;
mod compose;
mod filters_view;
mod folder_icons;
mod html_view;
mod remote_images;
mod tags_view;
mod thread_list;
mod vip_view;
mod webview;

// GPUI Kit re-exports GPUI at its root; aliasing it as `gpui` keeps every
// existing `gpui::` path (and GPUI macro output) resolving to Kit's GPUI.
extern crate gpui_kit as gpui;

use calendar_view::CalMode;
use compose::*;
use gpui::{
    div, hsla, img, prelude::FluentBuilder, px, rgb, size, App, AppContext, Bounds, Context,
    Entity, FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Subscription, TaskExt, Window,
    WindowAppearance, WindowBounds, WindowOptions,
};
use gpui_kit::assets::IconName as KitIcon;
use gpui_kit::component::{
    avatar::Avatar,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt, DropdownMenu},
    switch::Switch,
    theme::{Theme, ThemeConfig, ThemeMode},
    ActiveTheme, Disableable, Icon, Sizable, TitleBar,
};
use bya_app::sync::{CalendarSync, SyncEvent, SyncOptions};
use bya_calendar::{imip, CalendarEvent, CalendarStore, StoredCalendar};
use bya_core::*;
use bya_store::Store;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// Application icon, embedded and served as `icons/icon.png` (see `AppAssets`).
/// In-app icon at display size (128px): the 1024px master stays only
/// as the source for `.icns`, not as a decoded GPU texture.
const APP_ICON: &[u8] = include_bytes!("../assets/icon-small.png");

/// Asset source: GPUI Kit's bundled assets plus the application icon.
struct AppAssets;

impl gpui::AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == "icons/icon.png" {
            return Ok(Some(std::borrow::Cow::Borrowed(APP_ICON)));
        }
        let folder_icon: Option<&'static [u8]> = match path {
            "icons/folder-icons/inbox.png" => Some(include_bytes!("../assets/folder-icons/inbox.png")),
            "icons/folder-icons/drafts.png" => Some(include_bytes!("../assets/folder-icons/drafts.png")),
            "icons/folder-icons/sent.png" => Some(include_bytes!("../assets/folder-icons/sent.png")),
            "icons/folder-icons/spam.png" => Some(include_bytes!("../assets/folder-icons/spam.png")),
            "icons/folder-icons/trash.png" => Some(include_bytes!("../assets/folder-icons/trash.png")),
            "icons/folder-icons/archive.png" => Some(include_bytes!("../assets/folder-icons/archive.png")),
            "icons/folder-icons/outbox.png" => Some(include_bytes!("../assets/folder-icons/outbox.png")),
            "icons/folder-icons/clock.png" => Some(include_bytes!("../assets/folder-icons/clock.png")),
            "icons/folder-icons/folder.png" => Some(include_bytes!("../assets/folder-icons/folder.png")),
            "icons/folder-icons/account.png" => Some(include_bytes!("../assets/folder-icons/account.png")),
            _ => None,
        };
        if let Some(bytes) = folder_icon {
            return Ok(Some(std::borrow::Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::AllAssets.list(path)?;
        if path.is_empty() || path == "icons" {
            paths.push(SharedString::from("icons/icon.png"));
        }
        if path.is_empty() || path == "icons/folder-icons" {
            for name in [
                "account", "archive", "clock", "drafts", "folder", "inbox", "outbox", "sent",
                "spam", "trash",
            ] {
                paths.push(SharedString::from(format!(
                    "icons/folder-icons/{name}.png"
                )));
            }
        }
        Ok(paths)
    }
}

/// The application icon as a rounded square of `size_px` pixels.
fn app_icon(id: &'static str, size_px: f32, radius_px: f32) -> gpui::Stateful<gpui::Img> {
    img("icons/icon.png")
        .id(id)
        .w(px(size_px))
        .h(px(size_px))
        .rounded(px(radius_px))
        .object_fit(ObjectFit::Cover)
}

// ---------------------------------------------------------------- commands
/// Menu-bar commands. Each is an Action so the menu, its shortcut and any
/// button share one handler; the root view registers a handler only while
/// the command applies, which is also what enables its menu item.
mod cmd {
    gpui::actions!(
        bya,
        [
            About,
            OpenSettings,
            Quit,
            HideApp,
            HideOthers,
            ShowAll,
            NewMessage,
            ImportMailboxes,
            ExportMailbox,
            CloseWindow,
            FindInFolder,
            TogglePlainText,
            ToggleHtmlSource,
            ToggleThreads,
            ExpandAllThreads,
            CollapseAllThreads,
            ShowMail,
            ShowCalendar,
            GetNewMail,
            MarkAllRead,
            ApplyRules,
            NewFolder,
            DeleteFolder,
            Reply,
            ReplyAll,
            Forward,
            Archive,
            MoveToJunk,
            DeleteMessage,
            ToggleFlag,
            ToggleRead,
            Minimize,
            Zoom,
            ShowContacts,
        ]
    );
}

/// Key context of the main view; plain-key bindings (Delete) live here so
/// a focused text field, a deeper context, always wins them.
const MAIN_CONTEXT: &str = "ByaMail";

/// Shortcuts follow Apple Mail. Bindings also label the menu items.
fn bind_command_keys(cx: &mut App) {
    use gpui::KeyBinding;
    let ctx = Some(MAIN_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("cmd-q", cmd::Quit, None),
        KeyBinding::new("cmd-,", cmd::OpenSettings, None),
        KeyBinding::new("cmd-h", cmd::HideApp, None),
        KeyBinding::new("alt-cmd-h", cmd::HideOthers, None),
        KeyBinding::new("cmd-n", cmd::NewMessage, None),
        KeyBinding::new("cmd-w", cmd::CloseWindow, None),
        KeyBinding::new("cmd-f", cmd::FindInFolder, None),
        KeyBinding::new("alt-cmd-u", cmd::ToggleHtmlSource, None),
        KeyBinding::new("cmd-1", cmd::ShowMail, None),
        KeyBinding::new("cmd-2", cmd::ShowCalendar, None),
        KeyBinding::new("shift-cmd-n", cmd::GetNewMail, None),
        KeyBinding::new("alt-cmd-l", cmd::ApplyRules, None),
        KeyBinding::new("cmd-r", cmd::Reply, None),
        KeyBinding::new("shift-cmd-r", cmd::ReplyAll, None),
        KeyBinding::new("shift-cmd-f", cmd::Forward, None),
        KeyBinding::new("ctrl-cmd-a", cmd::Archive, None),
        KeyBinding::new("shift-cmd-j", cmd::MoveToJunk, None),
        KeyBinding::new("backspace", cmd::DeleteMessage, ctx),
        KeyBinding::new("delete", cmd::DeleteMessage, ctx),
        KeyBinding::new("shift-cmd-l", cmd::ToggleFlag, None),
        KeyBinding::new("shift-cmd-u", cmd::ToggleRead, None),
        KeyBinding::new("cmd-m", cmd::Minimize, None),
        KeyBinding::new("alt-cmd-c", cmd::ShowContacts, None),
    ]);
    cx.on_action(|_: &cmd::Quit, cx| cx.quit());
    cx.on_action(|_: &cmd::HideApp, cx| cx.hide());
    cx.on_action(|_: &cmd::HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &cmd::ShowAll, cx| cx.unhide_other_apps());
}

/// Menu-bar state that changes item labels or check marks.
#[derive(Clone, Copy, PartialEq)]
struct MenuState {
    view: AppView,
    plain_text: bool,
    html_source: bool,
    threaded: bool,
}

/// The macOS menu bar, laid out like Apple Mail's. Rarely used commands
/// (import, export, rules, folders) live here instead of on screen.
fn app_menus(st: MenuState) -> Vec<gpui::Menu> {
    use gpui::{Menu, MenuItem, OsAction, SystemMenuType};
    use gpui_kit::component::input as edit;
    vec![
        Menu::new("Bya Mail").items([
            MenuItem::action("About Bya Mail", cmd::About),
            MenuItem::separator(),
            MenuItem::action("Settings…", cmd::OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Bya Mail", cmd::HideApp),
            MenuItem::action("Hide Others", cmd::HideOthers),
            MenuItem::action("Show All", cmd::ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Bya Mail", cmd::Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Message", cmd::NewMessage),
            MenuItem::separator(),
            MenuItem::action("Import Mailboxes…", cmd::ImportMailboxes),
            MenuItem::action("Export Mailbox…", cmd::ExportMailbox),
            MenuItem::separator(),
            MenuItem::action("Close Window", cmd::CloseWindow),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", edit::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", edit::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", edit::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", edit::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", edit::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", edit::SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Find…", cmd::FindInFolder),
        ]),
        Menu::new("View").items([
            MenuItem::action("Mail", cmd::ShowMail).checked(st.view == AppView::Mail),
            MenuItem::action("Calendar", cmd::ShowCalendar).checked(st.view == AppView::Calendar),
            MenuItem::separator(),
            MenuItem::action("Plain Text Only", cmd::TogglePlainText).checked(st.plain_text),
            MenuItem::action("HTML Source", cmd::ToggleHtmlSource).checked(st.html_source),
            MenuItem::separator(),
            MenuItem::action("Threaded", cmd::ToggleThreads).checked(st.threaded),
            MenuItem::action("Expand All Threads", cmd::ExpandAllThreads),
            MenuItem::action("Collapse All Threads", cmd::CollapseAllThreads),
        ]),
        Menu::new("Mailbox").items([
            MenuItem::action("Get New Mail", cmd::GetNewMail),
            MenuItem::separator(),
            MenuItem::action("Mark All as Read", cmd::MarkAllRead),
            MenuItem::action("Apply Rules", cmd::ApplyRules),
            MenuItem::separator(),
            MenuItem::action("New Folder…", cmd::NewFolder),
            MenuItem::action("Delete Folder…", cmd::DeleteFolder),
        ]),
        Menu::new("Message").items([
            MenuItem::action("Reply", cmd::Reply),
            MenuItem::action("Reply All", cmd::ReplyAll),
            MenuItem::action("Forward", cmd::Forward),
            MenuItem::separator(),
            MenuItem::action("Archive", cmd::Archive),
            MenuItem::action("Move to Junk", cmd::MoveToJunk),
            MenuItem::action("Delete", cmd::DeleteMessage),
            MenuItem::separator(),
            MenuItem::action("Flag", cmd::ToggleFlag),
            MenuItem::action("Mark as Read / Unread", cmd::ToggleRead),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", cmd::Minimize),
            MenuItem::action("Zoom", cmd::Zoom),
            MenuItem::separator(),
            MenuItem::action("Contacts", cmd::ShowContacts),
        ]),
    ]
}

// ------------------------------------------------------------------ layout
/// Fixed pane widths in logical px. One source for the layout and for the
/// text-fit budgets (`ellipsize`) that must agree with it. The
/// reading pane takes the surplus.
const RAIL_W: f32 = 46.0;
const FOLDER_PANE_W: f32 = 286.0;
/// Bounds for the draggable sidebar width and message-list height.
const MIN_SIDEBAR_W: f32 = 180.0;
const MIN_CONTENT_W: f32 = 360.0;
const MIN_LIST_H: f32 = 120.0;
/// Message-list table columns.
const STATUS_COL_W: f32 = 76.0;
const MIN_SENDER_COL_W: f32 = 90.0;
const MIN_SUBJECT_COL_W: f32 = 120.0;
const MIN_DATE_COL_W: f32 = 96.0;
/// Legacy width used by the compact list/toolbar budgets; the message
/// list now spans the full content column, so only the ellipsize
/// estimate falls back to it when no window width is available.
const LIST_PANE_W: f32 = 340.0;
/// Default height of the message list above the full-width reading pane.
const LIST_PANE_H: f32 = 386.0;
/// Settings sheet size, shared by its General and Accounts tabs so
/// switching tabs doesn't resize the sheet.
const SETTINGS_W: f32 = 780.0;
const SETTINGS_H: f32 = 640.0;

// ------------------------------------------------------------------ palette
/// Theme-aware colours, resolved from the active GPUI Kit theme each render
/// (system light/dark included) instead of hardcoded hex values.
#[derive(Clone, Copy)]
struct Palette {
    fg: Hsla,
    muted: Hsla,
    faint: Hsla,
    border: Hsla,
    input: Hsla,
    sidebar: Hsla,
    sidebar_selected: Hsla,
    rail: Hsla,
    hover: Hsla,
    danger: Hsla,
    danger_bg: Hsla,
    warning: Hsla,
    success: Hsla,
    accent: Hsla,
    accent_fg: Hsla,
    surface: Hsla,
    soft: Hsla,
    canvas: Hsla,
}

fn palette(cx: &App) -> Palette {
    let t = cx.theme();
    Palette {
        fg: t.foreground,
        muted: t.muted_foreground,
        faint: t.muted_foreground.opacity(0.65),
        border: t.border,
        input: t.input,
        sidebar: t.sidebar,
        sidebar_selected: t.sidebar_accent,
        rail: t.muted,
        hover: t.list_hover,
        danger: t.danger,
        danger_bg: t.danger.opacity(0.12),
        warning: t.warning,
        success: t.success,
        accent: t.primary,
        accent_fg: t.primary_foreground,
        surface: t.background,
        soft: t.secondary,
        canvas: t.secondary,
    }
}

fn folder_icon(name: &str) -> KitIcon {
    let n = name.to_ascii_lowercase();
    if n.contains("inbox") {
        KitIcon::Inbox
    } else if n.contains("sent") {
        KitIcon::Send
    } else if n.contains("draft") {
        KitIcon::PenLine
    } else if n.contains("trash") {
        KitIcon::Trash
    } else if n.contains("junk") || n.contains("spam") {
        KitIcon::MailWarning
    } else if n.contains("archive") {
        KitIcon::Archive
    } else if n.contains("outbox") {
        KitIcon::Clock
    } else {
        KitIcon::Folder
    }
}
/// "Tue 16 Dec 09:30–10:30" for the invitation bar.
fn invite_when(start: i64, end: i64, all_day: bool) -> String {
    let day = |ts: i64| {
        let f = bya_mime::format_date(ts);
        let t: Vec<&str> = f.split(' ').collect();
        (
            format!("{} {} {}", t[0].trim_end_matches(','), t[1], t[2]),
            t.get(4)
                .map(|s| s.get(..5).unwrap_or(s).to_string())
                .unwrap_or_default(),
        )
    };
    let (sd, st) = day(start);
    if all_day {
        return sd;
    }
    let (ed, et) = day(end);
    if sd == ed {
        format!("{} {}–{}", sd, st, et)
    } else {
        format!("{} {} – {} {}", sd, st, ed, et)
    }
}
/// Localised display name for a folder path (pt-BR Thunderbird labels for
/// the special folders, original leaf for everything else).
fn folder_ui_name(folder: &str) -> String {
    let rel = unscoped_folder(folder);
    let (prefix, leaf) = match rel.rsplit_once('/') {
        Some((p, l)) => (Some(p), l),
        None => (None, rel),
    };
    let mapped = match leaf.trim().to_ascii_lowercase().as_str() {
        "inbox" => "Entrada",
        "drafts" | "draft" => "Rascunhos",
        "sent" => "Enviadas",
        "sent mail" | "sent messages" | "sent items" | "e-mails enviados" => "E-mails enviados",
        "trash" | "deleted messages" | "deleted items" | "bin" => "Lixeira",
        "junk" | "spam" => "Spam",
        "archive" | "archives" => "Arquivo Morto",
        _ => leaf,
    };
    match prefix {
        Some(p) => format!("{p}/{mapped}"),
        None => mapped.to_string(),
    }
}

fn format_count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

fn fmt_size(n: u64) -> String {
    if n < 1024 {
        format!("{} B", n)
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

/// What a message-row context-menu item does.
#[derive(Clone, Debug)]
enum MsgMenuAction {
    Reply(bool),
    Forward,
    /// An `act_selected` op: read, flag, archive, junk, notjunk,
    /// delete, or `move:<folder>`.
    Op(String),
}

/// Row state the context menu is built from (captured at render).
#[derive(Clone, Debug)]
struct MsgMenuCtx {
    id: String,
    folder: String,
    unread: bool,
    flagged: bool,
    in_junk: bool,
    /// (stored folder path, display label) for Move To.
    folders: Vec<(String, String)>,
    tags: Vec<tags_view::TagMenuItem>,
    /// Sender address + current VIP color for the VIP submenu.
    vip_email: Option<String>,
    vip_color: Option<String>,
}

/// Snapshot the reading-pane "More" (⋯) menu acts on, captured at render.
#[derive(Clone)]
struct ReaderMoreState {
    unread: bool,
    flagged: bool,
    html_available: bool,
    show_source: bool,
    tag_items: Vec<tags_view::TagMenuItem>,
    targets: Vec<(String, String)>,
    vip_email: Option<String>,
    vip_color: Option<String>,
}

/// One row of the folder pane: a real folder (index into the list) or
/// a group header for a parent path that is not a folder itself (e.g.
/// Gmail's non-selectable `[Gmail]`), so nested folders never look
/// like children of the folder drawn above them.
#[derive(Debug, PartialEq, Eq)]
enum FolderRow {
    Folder(usize),
    Group(String),
}

fn folder_rows(names: &[&str]) -> Vec<FolderRow> {
    let mut out = Vec::with_capacity(names.len());
    let mut shown: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (i, name) in names.iter().enumerate() {
        let segs: Vec<&str> = name.split('/').collect();
        for d in 1..segs.len() {
            let parent = segs[..d].join("/");
            let is_folder = names.iter().any(|n| n.eq_ignore_ascii_case(&parent));
            if !is_folder && shown.insert(parent.to_ascii_lowercase()) {
                out.push(FolderRow::Group(parent));
            }
        }
        shown.insert(name.to_ascii_lowercase());
        out.push(FolderRow::Folder(i));
    }
    out
}

#[derive(Clone, Default)]
struct FolderInfo {
    name: String,
    unread: usize,
    total: usize,
}

/// Background Thunderbird local-mail import events (first run).
enum TbImportEvent {
    Progress(bya_app::thunderbird::MailProgress),
    Done(Result<bya_app::thunderbird::MailImportSummary, String>),
}

/// Result of the deferred startup load (folders, inbox metas, calendars),
/// computed on a background thread so the first frame isn't blocked on it.
struct StartupData {
    folder: String,
    folders: Vec<FolderInfo>,
    metas: Vec<MessageMeta>,
    calendars: Vec<StoredCalendar>,
}

/// Background startup load: the selected folder's metas first (its
/// folder stats derive from them, no second directory scan), then the
/// remaining folders' stats and all calendars. Spawned from `main`
/// before platform construction so the scan overlaps AppKit/Metal
/// startup instead of starting only after the first window build.
fn spawn_startup_load(store: Store, profile_dir: PathBuf, folder: String) -> Receiver<StartupData> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let metas = store.list_messages(&folder).unwrap_or_default();
        let sel_total = metas.len();
        let sel_unread = metas.iter().filter(|m| m.is_unread()).count();
        let folders = store
            .list_folders()
            .unwrap_or_default()
            .iter()
            .map(|n| {
                let (total, unread) = if n == &folder {
                    (sel_total, sel_unread)
                } else {
                    store.folder_stats(n).unwrap_or((0, 0))
                };
                FolderInfo {
                    name: n.clone(),
                    unread,
                    total,
                }
            })
            .collect();
        let cal_store = CalendarStore::new(&profile_dir);
        let mut calendars = cal_store.list();
        if calendars.is_empty() {
            calendars = vec![cal_store.ensure_default()];
        }
        let _ = tx.send(StartupData {
            folder,
            folders,
            metas,
            calendars,
        });
    });
    rx
}

/// (to, cc, bcc, subject, body, attachment count) of a compose.
type ComposeFingerprint = (String, String, String, String, String, usize);

fn compose_fingerprint(c: &ComposeState) -> ComposeFingerprint {
    (
        c.to.clone(),
        c.cc.clone(),
        c.bcc.clone(),
        c.subject.clone(),
        c.body.clone(),
        c.attachments.len(),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum ComposeAction {
    Send,
    Draft,
    Later,
}

#[derive(Default)]
struct AccountForm {
    email: String,
    name: String,
    imap_host: String,
    imap_user: String,
    imap_sec: Security,
    pop3_host: String,
    pop3_user: String,
    pop3_sec: Security,
    smtp_host: String,
    smtp_user: String,
    smtp_sec: Security,
    password_env: String,
    password: String,
    oauth_client_id: String,
    oauth_secret_env: String,
    exclude_folders: String,
    signature: String,
    error: String,
    /// Field the error belongs to; `None` shows it in the footer.
    error_field: Option<FieldId>,
    /// Id of the account being edited; `None` adds a new one.
    editing: Option<String>,
    /// Keychain entry the edited account already uses (blank password
    /// field = keep it).
    saved_keychain: Option<String>,
    /// Incoming protocol shown: POP3 instead of IMAP.
    incoming_pop3: bool,
    /// Browser (OAuth) sign-in instead of a password.
    use_oauth: bool,
    /// A refresh token for the edited account's OAuth servers is on disk.
    oauth_connected: bool,
    show_advanced: bool,
}

/// OAuth provider implied by the form's servers: Microsoft-hosted
/// (office365 / outlook.com) → Microsoft, anything else → Google.
fn form_oauth_provider(f: &AccountForm) -> OAuthProvider {
    let host = [&f.imap_host, &f.smtp_host, &f.pop3_host]
        .into_iter()
        .map(|h| h.trim())
        .find(|h| !h.is_empty())
        .unwrap_or("");
    // Strip an optional ":port".
    OAuthProvider::for_host(host.rsplit_once(':').map_or(host, |(h, _)| h))
}

fn endpoint(hostport: &str, default_port: u16) -> (String, u16) {
    let s = hostport.trim();
    match s.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            (h.trim().to_string(), p.parse().unwrap_or(default_port))
        }
        _ => (s.to_string(), default_port),
    }
}

fn server_from(
    hostport: &str,
    user: &str,
    sec: Security,
    default_port: u16,
    pw_env: &str,
) -> Option<ServerConfig> {
    if hostport.trim().is_empty() {
        return None;
    }
    let (host, port) = endpoint(hostport, default_port);
    Some(ServerConfig {
        host,
        port,
        security: sec,
        username: user.trim().to_string(),
        password_env: if pw_env.trim().is_empty() {
            None
        } else {
            Some(pw_env.trim().to_string())
        },
        password_keychain: None,
        oauth: None,
    })
}

/// Signature from the single-line account field: literal `\n` =
/// line break, blank field = no signature.
fn sig_from_form(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.replace("\\n", "\n"))
    }
}

fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn today_days() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local_naive = bya_calendar::tz::local_tzid()
        .and_then(|z| bya_calendar::tz::utc_to_local(&z, now))
        .unwrap_or(now);
    local_naive.div_euclid(86400)
}

fn format_ymd(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn format_day_label(days: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (y, m, d) = civil_from_days(days);
    format!(
        "{}, {} {} {}",
        DAYS[weekday_from_days(days)],
        d,
        MONTHS[(m.clamp(1, 12) - 1) as usize],
        y
    )
}

fn parse_hm(s: &str) -> Option<i64> {
    let (h, m) = s.trim().split_once(':')?;
    let h: i64 = h.parse().ok()?;
    let m: i64 = m.parse().ok()?;
    if (0..24).contains(&h) && (0..60).contains(&m) {
        Some(h * 3600 + m * 60)
    } else {
        None
    }
}

fn format_hm(ts: i64) -> String {
    let tod = ts.rem_euclid(86400);
    format!("{:02}:{:02}", tod / 3600, (tod % 3600) / 60)
}

#[derive(Clone)]
struct CalForm {
    title: String,
    date: String,
    start_time: String,
    end_time: String,
    /// Multi-day duration preserved across edits (all-day: ≥1, timed: ≥0).
    span_days: i64,
    location: String,
    description: String,
    all_day: bool,
    /// "", "DAILY", "WEEKLY", "MONTHLY", "YEARLY"
    freq: String,
    error: String,
    editing_uid: Option<String>,
    /// Calendar the event is saved into.
    calendar_id: String,
    /// Calendar the edited event came from (moves between calendars).
    orig_calendar: Option<String>,
    /// Full RRULE of the edited event, kept when the frequency is unchanged.
    orig_rrule: Option<String>,
    /// IANA zone of the edited event, if any; editor wall times are in
    /// this zone (or the system local zone for new events).
    tzid: Option<String>,
}

impl CalForm {
    fn new_for_day(day: i64) -> CalForm {
        CalForm {
            title: String::new(),
            date: format_ymd(day),
            start_time: "09:00".into(),
            end_time: "10:00".into(),
            span_days: 0,
            location: String::new(),
            description: String::new(),
            all_day: false,
            freq: String::new(),
            error: String::new(),
            editing_uid: None,
            calendar_id: String::new(),
            orig_calendar: None,
            orig_rrule: None,
            tzid: None,
        }
    }
}
/// UTC timestamp → local wall-clock seconds (same basis as `today_days`).
/// The zone is resolved once: list rows call this every frame.
fn local_ts(utc: i64) -> i64 {
    static TZ: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    TZ.get_or_init(bya_calendar::tz::local_tzid)
        .as_deref()
        .and_then(|z| bya_calendar::tz::utc_to_local(z, utc))
        .unwrap_or(utc)
}

/// Message-list date for a UTC timestamp (see `date_friendly_local`).
fn date_friendly(ts: Option<i64>) -> String {
    date_friendly_local(ts.map(local_ts))
}

/// Reading-pane date for a UTC timestamp: "Today at 19:24",
/// "Yesterday at 09:10", "Monday at 14:02" within the week,
/// "16 Dec at 14:02" within the year, "16 Dec 2025 at 14:02" otherwise.
#[allow(dead_code)]
fn date_long(utc: i64) -> String {
    date_long_local(local_ts(utc), today_days())
}

#[allow(dead_code)]
fn date_long_local(t: i64, today: i64) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let day = t.div_euclid(86400);
    let time = format_hm(t);
    if day == today {
        return format!("Today at {time}");
    }
    if day == today - 1 {
        return format!("Yesterday at {time}");
    }
    if day < today && today - day < 7 {
        return format!("{} at {time}", DAYS[weekday_from_days(day)]);
    }
    let (y, m, d) = civil_from_days(day);
    let month = MONTHS[(m.clamp(1, 12) - 1) as usize];
    if y == civil_from_days(today).0 {
        format!("{d} {month} at {time}")
    } else {
        format!("{d} {month} {y} at {time}")
    }
}

/// Local folder for an imported mailbox file, or `None` for files that
/// are not mailboxes (Thunderbird's `.msf` indexes and friends).
/// `Sent` → Sent, `Work.sbd/Projects` → `Work/Projects`, `inbox.mbox` →
/// Inbox; special-folder spellings map to Bya Mail's own folders.
fn mailbox_folder_for(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    if matches!(
        ext.as_deref(),
        Some("msf" | "dat" | "json" | "sqlite" | "html" | "js" | "db")
    ) {
        return None;
    }
    let stem = match ext.as_deref() {
        Some("mbox" | "mbx" | "txt") => path.file_stem()?,
        _ => path.file_name()?,
    }
    .to_string_lossy()
    .to_string();
    let mut parts = vec![stem];
    let mut dir = path.parent();
    while let Some(d) = dir {
        let name = d.file_name()?.to_string_lossy().to_string();
        match name.strip_suffix(".sbd") {
            Some(parent) => parts.push(parent.to_string()),
            None => break,
        }
        dir = d.parent();
    }
    parts.reverse();
    let name = parts.join("/");
    Some(match special_folder(&name).filter(|_| parts.len() == 1) {
        Some(SpecialFolder::Inbox) => FOLDER_INBOX.into(),
        Some(SpecialFolder::Sent) => FOLDER_SENT.into(),
        Some(SpecialFolder::Drafts) => FOLDER_DRAFTS.into(),
        Some(SpecialFolder::Trash) => FOLDER_TRASH.into(),
        Some(SpecialFolder::Archive) => FOLDER_ARCHIVE.into(),
        Some(SpecialFolder::Junk) => FOLDER_JUNK.into(),
        Some(SpecialFolder::Outbox) => FOLDER_OUTBOX.into(),
        None => name,
    })
}

/// Split a raw address-list header on top-level commas (not inside
/// quotes or angle brackets).
fn split_addresses(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut quoted, mut angle, mut start) = (false, false, 0);
    for (i, ch) in raw.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                out.push(&raw[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&raw[start..]);
    out.into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Display name of one raw address: `"Maya L" <m@x>` → `Maya L`;
/// `<m@x>` or `m@x` → `m@x`.
fn one_display_name(addr: &str) -> &str {
    let addr = addr.trim();
    match addr.rfind('<') {
        Some(lt) => {
            let name = addr[..lt].trim().trim_matches('"').trim();
            if name.is_empty() {
                addr[lt + 1..].trim_end_matches('>').trim()
            } else {
                name
            }
        }
        None => addr.trim_matches('"'),
    }
}

/// People, not headers: the display names of a raw `From`/`To` value,
/// comma-joined (`GitHub <n@github.com>` → `GitHub`).
fn display_names(raw: &str) -> String {
    split_addresses(raw)
        .into_iter()
        .map(one_display_name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Case-insensitive text order for sorting sender/subject columns.
fn cmp_text_ci(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ai = a.trim().chars().flat_map(char::to_lowercase);
    let mut bi = b.trim().chars().flat_map(char::to_lowercase);
    loop {
        match (ai.next(), bi.next()) {
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
            }
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

/// Message-list date for a local wall-clock timestamp: time for today,
/// `dd/mm/yyyy, HH:MM` otherwise (Thunderbird's pt-BR list format).
fn date_friendly_local(ts: Option<i64>) -> String {
    let Some(t) = ts else { return String::new() };
    let day = t.div_euclid(86400);
    let today = today_days();
    if day == today {
        return format_hm(t);
    }
    let time = format_hm(t);
    let (y, m, d) = civil_from_days(day);
    format!("{d:02}/{m:02}/{y:04}, {time}")
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Approximate advance width of a character, in ems (proportional-font
/// model used only to bound display lines to the pane width).
fn char_em(c: char) -> f32 {
    match c {
        ' ' => 0.30,
        'i' | 'l' | 'j' | 't' | 'f' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' | '(' | ')'
        | '[' | ']' | '{' | '}' => 0.32,
        'W' | 'M' | '@' => 0.88,
        'A'..='Z' => 0.68,
        '0'..='9' => 0.55,
        c if (c as u32) >= 0x2E80 => 1.0,
        _ => 0.52,
    }
}

/// Wrap one display line to `max_em` ems: soft-break at whitespace when
/// possible, hard-break overlong tokens (URLs, base64). GPUI text in this
/// flex/scroll layout does not reliably wrap on its own, so the reading
/// pane wraps by measured pane width instead. Tabs expand to 4 spaces.
/// Escape text for embedding in the reading pane's HTML views.
fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Ellipsize `s` to fit `max_em` (char_em model), appending `…` when cut.
/// GPUI's `.truncate()` does not ellipsize inside `uniform_list` rows:
/// items are probed at max-content width to measure row height, and the
/// text-layout cache reuses those untruncated lines at paint time, so
/// overlong sender/subject text overflows the row and pushes the date
/// and marker icons off the pane edge.
fn ellipsize(s: &str, max_em: f32) -> String {
    if s.chars().map(char_em).sum::<f32>() <= max_em {
        return s.to_string();
    }
    let ellipsis_em = char_em('…');
    let mut out = String::new();
    let mut em = 0.0f32;
    for c in s.chars() {
        let w = char_em(c);
        if em + w + ellipsis_em > max_em {
            break;
        }
        out.push(c);
        em += w;
    }
    out.push('…');
    out
}

// --------------------------------------------------------------- text input
/// Every editable string in the UI. Keystrokes are routed here by the
/// root view's `on_key_down` handler (active field = last clicked input).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum FieldId {
    Search,
    AccountFilter,
    ComposeTo,
    ComposeCc,
    ComposeBcc,
    ComposeSubject,
    ComposeBody,
    AddrSearch,
    ContactName,
    ContactEmail,
    ContactPhone,
    AcctName,
    AcctEmail,
    ImapHost,
    ImapUser,
    Pop3Host,
    Pop3User,
    SmtpHost,
    SmtpUser,
    PasswordEnv,
    OauthClientId,
    OauthSecretEnv,
    ExcludeFolders,
    AcctSignature,
    AcctPassword,
    CalNewName,
    NewFolderName,
    CalTitle,
    CalDate,
    CalStart,
    CalEnd,
    CalLocation,
    CalDesc,
    // Message filter editor (see filters_view).
    FilterName,
    FilterFolder,
    FilterValue(u8),
    FilterHeader(u8),
    // Settings › Tags (see tags_view).
    TagName,
    // Settings › VIP (see vip_view).
    VipEmail,
}

impl FieldId {
    const SINGLE_LINE: [FieldId; 32] = [
        FieldId::Search,
        FieldId::AccountFilter,
        FieldId::ComposeTo,
        FieldId::ComposeCc,
        FieldId::ComposeBcc,
        FieldId::ComposeSubject,
        FieldId::AddrSearch,
        FieldId::ContactName,
        FieldId::ContactEmail,
        FieldId::ContactPhone,
        FieldId::AcctName,
        FieldId::AcctEmail,
        FieldId::ImapHost,
        FieldId::ImapUser,
        FieldId::Pop3Host,
        FieldId::Pop3User,
        FieldId::SmtpHost,
        FieldId::SmtpUser,
        FieldId::PasswordEnv,
        FieldId::OauthClientId,
        FieldId::OauthSecretEnv,
        FieldId::ExcludeFolders,
        FieldId::CalNewName,
        FieldId::NewFolderName,
        FieldId::CalTitle,
        FieldId::CalDate,
        FieldId::AcctSignature,
        FieldId::AcctPassword,
        FieldId::CalStart,
        FieldId::CalEnd,
        FieldId::CalLocation,
        FieldId::CalDesc,
    ];

    fn placeholder(self) -> &'static str {
        match self {
            FieldId::Search => "Pesquisar...",
            FieldId::AccountFilter => "Filtrar contas…",
            FieldId::ComposeTo => "name@example.com, …",
            FieldId::ComposeBody => "Write your message…",
            FieldId::AddrSearch => "Search contacts",
            FieldId::ContactName => "Name",
            FieldId::ContactEmail => "Email",
            FieldId::ContactPhone => "Phone",
            FieldId::AcctName => "Jane Doe",
            FieldId::AcctEmail => "you@example.com",
            FieldId::ImapHost => "imap.example.com",
            FieldId::Pop3Host => "pop.example.com",
            FieldId::SmtpHost => "smtp.example.com",
            FieldId::ImapUser | FieldId::Pop3User | FieldId::SmtpUser => "Same as email address",
            FieldId::PasswordEnv => "e.g. MAIL_PASSWORD",
            FieldId::OauthClientId | FieldId::OauthSecretEnv => "Default",
            FieldId::ExcludeFolders => "e.g. [Gmail]/All Mail, Spam",
            FieldId::AcctSignature => "Optional",
            FieldId::CalNewName => "New calendar…",
            FieldId::NewFolderName => "Folder name (use / to nest)",
            FieldId::CalTitle => "Add a title",
            FieldId::CalDate => "YYYY-MM-DD",
            FieldId::CalStart | FieldId::CalEnd => "HH:MM",
            FieldId::CalLocation => "Add a location",
            FieldId::CalDesc => "Add a description",
            FieldId::FilterName => "e.g. Mailing lists",
            FieldId::FilterFolder => "Folder, e.g. Lists/Rust",
            FieldId::FilterValue(_) => "value",
            FieldId::FilterHeader(_) => "e.g. List-Id",
            FieldId::TagName => "New tag name",
            FieldId::VipEmail => "email@exemplo.com",
            _ => "",
        }
    }

    fn is_compose(self) -> bool {
        matches!(
            self,
            FieldId::ComposeTo
                | FieldId::ComposeCc
                | FieldId::ComposeBcc
                | FieldId::ComposeSubject
                | FieldId::ComposeBody
        )
    }
}

/// Sort column of the message list (Thunderbird thread pane header).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
enum SortCol {
    Sender,
    Subject,
    #[default]
    Date,
}

/// Appearance preference: follow OS light/dark, or force one mode.
/// Persisted in settings.json; old files without the field default to System.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePref {
    fn resolve(self, appearance: WindowAppearance) -> ThemeMode {
        match self {
            ThemePref::System => ThemeMode::from(appearance),
            ThemePref::Light => ThemeMode::Light,
            ThemePref::Dark => ThemeMode::Dark,
        }
    }
}

/// Bya Mail's brand accent, written into both registered theme configs.
/// Any later reload of a config (a mode switch, a theme-file reload, the
/// UI driver's `appearance` command) re-applies it, instead of dropping a
/// colour patched onto the live theme afterwards. Raw values are allowed
/// here: this is the theme definition, not a call site. Dark mode uses a
/// lighter blue so links in the reading pane keep their contrast.
fn install_brand_theme(cx: &mut App) {
    fn brand(
        cfg: &std::rc::Rc<ThemeConfig>,
        base: &str,
        hover: &str,
        active: &str,
    ) -> std::rc::Rc<ThemeConfig> {
        let mut c = (**cfg).clone();
        let col = &mut c.colors;
        col.primary = Some(base.into());
        col.primary_hover = Some(hover.into());
        col.primary_active = Some(active.into());
        col.primary_foreground = Some("#ffffff".into());
        col.button_primary = Some(base.into());
        col.button_primary_hover = Some(hover.into());
        col.button_primary_active = Some(active.into());
        col.button_primary_foreground = Some("#ffffff".into());
        std::rc::Rc::new(c)
    }
    /// Mozilla Thunderbird light palette: neutral chrome, white surfaces,
    /// hairline cool-grey borders and a vivid blue accent.
    fn mozilla_light(cfg: &std::rc::Rc<ThemeConfig>) -> std::rc::Rc<ThemeConfig> {
        let mut c = (**cfg).clone();
        let col = &mut c.colors;
        let set = |slot: &mut Option<SharedString>, value: &str| *slot = Some(value.into());
        set(&mut col.background, "#ffffff");
        set(&mut col.foreground, "#15141a");
        set(&mut col.muted_foreground, "#5b5b66");
        set(&mut col.border, "#d3d3da");
        set(&mut col.muted, "#f4f4f7");
        set(&mut col.secondary, "#f0f0f3");
        set(&mut col.secondary_hover, "#e7e7ed");
        set(&mut col.secondary_active, "#dedee6");
        set(&mut col.secondary_foreground, "#1c1c24");
        set(&mut col.sidebar, "#fbfbfd");
        set(&mut col.sidebar_foreground, "#15141a");
        set(&mut col.sidebar_border, "#d3d3da");
        set(&mut col.sidebar_accent, "#cfe0f7");
        set(&mut col.sidebar_accent_foreground, "#15141a");
        set(&mut col.list, "#ffffff");
        set(&mut col.list_hover, "#e9e9ef");
        set(&mut col.list_even, "#ffffff");
        set(&mut col.list_head, "#fbfbfd");
        set(&mut col.list_active, "#cfe0f7");
        set(&mut col.list_active_border, "#b6cff1");
        set(&mut col.popover, "#ffffff");
        set(&mut col.popover_foreground, "#15141a");
        set(&mut col.input, "#c9c9d3");
        set(&mut col.title_bar, "#eeeef2");
        set(&mut col.title_bar_border, "#d3d3da");
        set(&mut col.status_bar, "#f7f7fa");
        set(&mut col.status_bar_border, "#d3d3da");
        set(&mut col.tab_bar, "#eeeef2");
        set(&mut col.tab_bar_segmented, "#e4e4ea");
        set(&mut col.tab, "#f4f4f7");
        set(&mut col.tab_active, "#ffffff");
        set(&mut col.tab_active_foreground, "#15141a");
        set(&mut col.tab_foreground, "#5b5b66");
        set(&mut col.button, "#f1f1f5");
        set(&mut col.button_hover, "#e7e7ed");
        set(&mut col.button_active, "#dedee6");
        set(&mut col.button_foreground, "#1c1c24");
        set(&mut col.link, "#0b6be6");
        set(&mut col.link_hover, "#095bc4");
        set(&mut col.link_active, "#084fa8");
        set(&mut col.ring, "#4b93f0");
        set(&mut col.selection, "#0b6be633");
        set(&mut col.switch, "#c6c6cf");
        set(&mut col.scrollbar_thumb, "#b9b9c3cc");
        set(&mut col.scrollbar_thumb_hover, "#9d9daa");
        c.name = "Bya Mozilla Light".into();
        std::rc::Rc::new(c)
    }
    /// Neutral dark counterpart so the Mozilla light redesign does not break
    /// users who prefer a dark window appearance.
    fn mozilla_dark(cfg: &std::rc::Rc<ThemeConfig>) -> std::rc::Rc<ThemeConfig> {
        let mut c = (**cfg).clone();
        let col = &mut c.colors;
        let set = |slot: &mut Option<SharedString>, value: &str| *slot = Some(value.into());
        set(&mut col.background, "#1b1b20");
        set(&mut col.foreground, "#f2f2f5");
        set(&mut col.muted_foreground, "#b4b4c0");
        set(&mut col.border, "#3a3a44");
        set(&mut col.muted, "#26262d");
        set(&mut col.secondary, "#2b2b33");
        set(&mut col.secondary_hover, "#34343d");
        set(&mut col.secondary_active, "#3f3f49");
        set(&mut col.secondary_foreground, "#ececf1");
        set(&mut col.sidebar, "#202026");
        set(&mut col.sidebar_foreground, "#f2f2f5");
        set(&mut col.sidebar_border, "#35353e");
        set(&mut col.sidebar_accent, "#1d3557");
        set(&mut col.sidebar_accent_foreground, "#f4f8ff");
        set(&mut col.list, "#1b1b20");
        set(&mut col.list_hover, "#292932");
        set(&mut col.list_even, "#1b1b20");
        set(&mut col.list_head, "#202026");
        set(&mut col.list_active, "#1d3d68");
        set(&mut col.list_active_border, "#2f6fc4");
        set(&mut col.popover, "#23232a");
        set(&mut col.popover_foreground, "#f2f2f5");
        set(&mut col.input, "#444450");
        set(&mut col.title_bar, "#23232a");
        set(&mut col.title_bar_border, "#35353e");
        set(&mut col.status_bar, "#202026");
        set(&mut col.status_bar_border, "#35353e");
        set(&mut col.tab_bar, "#23232a");
        set(&mut col.tab_bar_segmented, "#2b2b33");
        set(&mut col.tab, "#26262d");
        set(&mut col.tab_active, "#2b2b33");
        set(&mut col.tab_active_foreground, "#ffffff");
        set(&mut col.tab_foreground, "#b4b4c0");
        set(&mut col.button, "#2b2b33");
        set(&mut col.button_hover, "#35353f");
        set(&mut col.button_active, "#40404b");
        set(&mut col.button_foreground, "#ececf1");
        set(&mut col.link, "#5aa2ff");
        set(&mut col.link_hover, "#79b4ff");
        set(&mut col.link_active, "#4b8fe6");
        set(&mut col.ring, "#3a7bd5");
        set(&mut col.selection, "#3a7bd566");
        set(&mut col.switch, "#4a4a56");
        set(&mut col.scrollbar_thumb, "#555562cc");
        set(&mut col.scrollbar_thumb_hover, "#6a6a78");
        c.name = "Bya Mozilla Dark".into();
        std::rc::Rc::new(c)
    }
    Theme::update(cx, |theme| {
        let light = mozilla_light(&theme.light_theme);
        let dark = mozilla_dark(&theme.dark_theme);
        theme.light_theme = brand(&light, "#0b6be6", "#095bc4", "#084fa8");
        theme.dark_theme = brand(&dark, "#3a8dff", "#58a0ff", "#2b7ae6");
    });
}

/// Switch the kit theme to `mode` (its config carries the brand accent,
/// see `install_brand_theme`) and force/clear the native window-chrome
/// appearance to match (`None` = follow the OS, for the System preference).
fn apply_theme_mode(mode: ThemeMode, pref: ThemePref, cx: &mut App) {
    Theme::change(mode, None, cx);
    cx.set_window_appearance(match pref {
        ThemePref::System => None,
        ThemePref::Light => Some(WindowAppearance::Light),
        ThemePref::Dark => Some(WindowAppearance::Dark),
    });
}

/// GUI-only preferences, persisted as `<profile>/settings.json`.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct GuiSettings {
    /// Opening a message marks it read (Thunderbird default).
    mark_read_on_open: bool,
    /// Ask before deleting a message.
    confirm_delete: bool,
    /// Sync all accounts once when the app starts.
    auto_sync_on_startup: bool,
    /// Background sync: default interval in minutes for accounts without
    /// a custom per-account override; 0 = off.
    #[serde(default)]
    sync_interval_minutes: u32,
    /// Account scopes kept collapsed in the sidebar across restarts.
    #[serde(default)]
    collapsed_accounts: Vec<String>,
    /// Optional per-account sync interval overrides in minutes keyed by
    /// account id; accounts absent from this map use `sync_interval_minutes`.
    #[serde(default)]
    account_sync_intervals: std::collections::BTreeMap<String, u32>,
    /// Show desktop notifications when a background sync finds new mail.
    #[serde(default = "default_true")]
    desktop_notifications_enabled: bool,
    /// Automatically fetch remote images in HTML mail (default: always load).
    #[serde(default = "default_true")]
    auto_load_remote_images: bool,
    /// Delay in seconds before marking an opened message as read (0 = immediate).
    #[serde(default)]
    mark_read_delay_secs: u32,
    /// Expand the HTML-source block in the reading pane by default.
    show_html_default: bool,
    /// Reading pane body view: false = render the HTML part when present
    /// (Thunderbird "Original HTML", default), true = always show the
    /// plain-text part ("Plain Text"). Plain-only mail is unaffected.
    #[serde(default)]
    body_as_plain_text: bool,
    /// Adaptive junk filter on new mail (see `bya_core::spam`).
    #[serde(default = "default_junk_enabled")]
    junk_filter_enabled: bool,
    /// Background IMAP IDLE watcher on INBOX (push-triggered sync).
    #[serde(default = "default_junk_enabled")]
    idle_watch_enabled: bool,
    /// Appearance: System (OS light/dark) or forced Light/Dark.
    #[serde(default)]
    theme: ThemePref,
    /// Last calendar layout (Month/Week/Day).
    #[serde(default)]
    cal_mode: CalMode,
    /// Calendar ids hidden from the calendar view.
    #[serde(default)]
    hidden_calendars: Vec<String>,
    /// Section shown at startup (last one used).
    #[serde(default)]
    view: AppView,
    /// Message list grouped into conversation threads (View › Threaded).
    #[serde(default = "default_junk_enabled")]
    threaded: bool,
    /// Folder-pane width in px (draggable divider).
    #[serde(default = "default_sidebar_w")]
    sidebar_w: f32,
    /// Message-list height in px (draggable divider).
    #[serde(default = "default_list_h")]
    list_h: f32,
    /// Sender column width in px (draggable header border).
    #[serde(default = "default_sender_col_w")]
    col_sender_w: f32,
    /// Date column width in px (draggable header border).
    #[serde(default = "default_date_col_w")]
    col_date_w: f32,
    /// Active message-list sort column and direction.
    #[serde(default)]
    sort_col: SortCol,
    #[serde(default = "default_sort_desc")]
    sort_desc: bool,
}

fn default_sender_col_w() -> f32 {
    330.0
}

fn default_date_col_w() -> f32 {
    132.0
}

fn default_sort_desc() -> bool {
    true
}

fn default_sidebar_w() -> f32 {
    FOLDER_PANE_W
}

fn default_list_h() -> f32 {
    LIST_PANE_H
}

/// Active tab inside the Settings overlay.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum SettingsTab {
    #[default]
    General,
    Sync,
    Privacy,
    FiltersTags,
    Vip,
}

/// Top-level section shown in the main window (picked in the nav rail).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
enum AppView {
    #[default]
    Mail,
    Calendar,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            mark_read_on_open: true,
            confirm_delete: true,
            auto_sync_on_startup: true,
            sync_interval_minutes: 5,
            collapsed_accounts: Vec::new(),
            account_sync_intervals: std::collections::BTreeMap::new(),
            desktop_notifications_enabled: true,
            auto_load_remote_images: true,
            mark_read_delay_secs: 0,
            show_html_default: false,
            body_as_plain_text: false,
            junk_filter_enabled: true,
            idle_watch_enabled: true,
            theme: ThemePref::System,
            cal_mode: CalMode::Month,
            hidden_calendars: Vec::new(),
            view: AppView::Mail,
            threaded: true,
            sidebar_w: FOLDER_PANE_W,
            list_h: LIST_PANE_H,
            col_sender_w: 310.0,
            col_date_w: 156.0,
            sort_col: SortCol::Date,
            sort_desc: true,
        }
    }
}

fn default_junk_enabled() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn fmt_sync_interval(minutes: u32) -> String {
    if minutes == 0 {
        "Off".to_string()
    } else {
        format!("{} min", minutes)
    }
}

/// When an account has a live IMAP IDLE session, new INBOX mail arrives by
/// push; the periodic full sync only remains as a slow safety fallback
/// (flags/folder changes made elsewhere).
const IDLE_SAFETY_SYNC_MINUTES: u32 = 6 * 60;

fn interval_with_idle(minutes: u32, idle_active: bool) -> u32 {
    if minutes > 0 && idle_active {
        minutes.max(IDLE_SAFETY_SYNC_MINUTES)
    } else {
        minutes
    }
}

impl GuiSettings {
    fn load(profile_dir: &Path) -> Self {
        std::fs::read_to_string(profile_dir.join("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, profile_dir: &Path) {
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(profile_dir.join("settings.json"), s);
        }
    }
}

/// Result of a background job (sync / send / sign-in) delivered over
/// the `pending` channel. `new_mail` carries per-account new-message
/// counts from a sync; `notify` asks for a desktop notification when
/// they are non-zero (background syncs only — a manual Get Messages
/// stays quiet, like Thunderbird's biff).
struct PendingResult {
    text: String,
    new_mail: Vec<(String, usize)>,
    /// Newly arrived unread message IDs per scoped local folder.
    new_unread: Vec<(String, Vec<String>)>,
    /// Non-fatal per-account sync errors `(account_id, message)`.
    sync_errors: Vec<(String, String)>,
    /// Account IDs covered by a sync run (used to clear stale errors).
    synced_accounts: Vec<String>,
    notify: bool,
}

/// Live per-account progress emitted while a sync is running.
enum SyncProgress {
    Started {
        account_id: String,
        name: String,
        index: usize,
        total: usize,
    },
}

/// Live connection state of one account in Settings › Accounts.
#[derive(Clone, Debug)]
enum AccountHealthState {
    /// A background check is connecting to the account's servers.
    Checking,
    /// Last completed check: incoming and outgoing results.
    Done(bya_app::health::AccountHealth),
}
/// Cached reading-pane rendering for one message: the body as display
/// HTML for the rich text view (sanitized HTML, or plain text converted),
/// the subject wrapped at one pane width, and the HTML source capped at
/// 64 KiB.
struct ReadingCache {
    folder: String,
    id: String,
    width_bucket: i32,
    body_html: SharedString,
    /// Complete standalone HTML document for the native WebKit renderer.
    web_html: Option<SharedString>,
    /// Cache generation used as the WebKit reload key.
    web_rev: u64,
    /// Remote images the HTML body would load (blocked until asked).
    remote_urls: std::sync::Arc<Vec<String>>,
    subject: SharedString,
    html: Option<SharedString>,
    html_truncated: bool,
    /// First `text/calendar` attachment parsed as an iTIP invitation.
    invitation: Option<imip::Invitation>,
    /// Local response recorded for it, if any.
    invite_partstat: Option<String>,
}

const HTML_SOURCE_CAP: usize = 64 * 1024;
/// Remote images loaded on request for one message.
struct RemoteImagesState {
    folder: String,
    id: String,
    total: usize,
    loading: bool,
    images: html_view::InlineImages,
    failed: usize,
}

/// Upper bound on inline (cid:) image bytes decoded for one message.
const INLINE_IMAGES_CAP: usize = 16 * 1024 * 1024;

/// Display HTML for a message body: sanitized HTML (with the message's
/// own `cid:` images inlined) when there is an HTML part, otherwise the
/// plain text converted.
fn build_body_html(
    store: &Store,
    msg: &Message,
    remote: Option<&html_view::InlineImages>,
    plain_text_only: bool,
) -> (String, Option<String>) {
    let Some(html) = html_view::select_html(msg.html_body.as_deref(), plain_text_only) else {
        return (html_view::text_to_html(&msg.text_body), None);
    };
    let mut inline = html_view::InlineImages::new();
    let mut budget = INLINE_IMAGES_CAP;
    let referenced = html.to_ascii_lowercase();
    for (idx, att) in msg.attachments.iter().enumerate() {
        let Some(cid) = att.content_id.as_deref() else {
            continue;
        };
        let cid = cid.trim().trim_matches(['<', '>']).to_string();
        if !att.content_type.to_ascii_lowercase().starts_with("image/")
            || !referenced.contains(&format!("cid:{}", cid.to_ascii_lowercase()))
            || att.size() as usize > budget
        {
            continue;
        }
        let data = if att.is_lazy() {
            match store.read_attachment(&msg.folder, &msg.id, idx) {
                Ok(a) => a.data,
                Err(_) => continue,
            }
        } else {
            att.data.clone()
        };
        budget = budget.saturating_sub(data.len());
        inline.insert(cid, (att.content_type.to_ascii_lowercase(), data));
    }
    if let Some(remote) = remote {
        inline.extend(remote.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    (
        html_view::display_html(html, &inline),
        Some(html_view::display_html_web(html, &inline)),
    )
}

/// Decode `%XX` escapes (and `+` as space is NOT applied: RFC 6068).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Links the reading pane hands to the OS: web and a few safe schemes.
/// `file:`, `javascript:` and custom app schemes are never opened.
fn is_openable_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "tel:", "sms:", "webcal://"]
        .iter()
        .any(|p| lower.starts_with(p))
}

/// Background first-message load result: (folder, message id, read result).
type LoadedMessage = (String, String, Result<Message, String>);

#[derive(Clone, Copy)]
enum ResizeDrag {
    Sidebar { start_x: f32, start_w: f32 },
    List { start_y: f32, start_h: f32 },
    Column {
        which: ColResize,
        start_x: f32,
        start_w: f32,
        aux_w: f32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColResize {
    Sender,
    Date,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DomainFilter {
    Gmail,
    FourInMaster,
    EmissorGratis,
    BusinessClinic,
    Bya,
}

impl DomainFilter {
    const ALL: [DomainFilter; 5] = [
        DomainFilter::Gmail,
        DomainFilter::FourInMaster,
        DomainFilter::EmissorGratis,
        DomainFilter::BusinessClinic,
        DomainFilter::Bya,
    ];

    fn id(self) -> &'static str {
        match self {
            DomainFilter::Gmail => "df-gmail",
            DomainFilter::FourInMaster => "df-4inmaster",
            DomainFilter::EmissorGratis => "df-emissor",
            DomainFilter::BusinessClinic => "df-businessclinic",
            DomainFilter::Bya => "df-bya",
        }
    }

    fn label(self) -> &'static str {
        match self {
            DomainFilter::Gmail => "Gmail",
            DomainFilter::FourInMaster => "4inmaster",
            DomainFilter::EmissorGratis => "Emissor Grátis",
            DomainFilter::BusinessClinic => "Business Clinic",
            DomainFilter::Bya => "Bya",
        }
    }

    fn matches_email(self, email: &str) -> bool {
        let Some((_, domain)) = email.trim().rsplit_once('@') else {
            return false;
        };
        let d = domain.to_ascii_lowercase();
        match self {
            DomainFilter::Gmail => d == "gmail.com",
            DomainFilter::FourInMaster => d == "4inmaster.com" || d == "4inmaster.com.br",
            DomainFilter::EmissorGratis => d == "emissor.gratis",
            DomainFilter::BusinessClinic => d == "businessclinic.com.br",
            DomainFilter::Bya => d == "bya.ia.br",
        }
    }
}

/// Case-insensitive substring match for the sidebar "Filtrar contas" box.
/// Every whitespace-separated term must appear in the account's email or
/// name, so "hotmail" keeps all @hotmail accounts while a full address or
/// domain narrows the sidebar to that account.
fn account_matches_filter(email: &str, name: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let hay = format!("{} {}", email, name).to_lowercase();
    q.split_whitespace().all(|term| hay.contains(term))
}

struct ByaMailApp {
    profile_dir: PathBuf,
    store: Store,
    profile: Profile,
    address_book: AddressBook,
    folders: Vec<FolderInfo>,
    selected_folder: String,
    /// Account scopes whose folder groups are collapsed in the sidebar.
    collapsed_accounts: HashSet<String>,
    /// Session-scoped newly arrived unread message IDs per local folder
    /// (Thunderbird `.new-messages`: blue highlight + dot until visited).
    new_unread: HashMap<String, HashSet<String>>,
    /// Folder with new mail currently being viewed; cleared when leaving it.
    viewed_new_folder: Option<String>,
    /// Last sync error per account id (shown as a warning icon in sidebar).
    sync_errors: HashMap<String, String>,
    /// Live sidebar width and list height, changed by dragging the dividers.
    sidebar_w: f32,
    /// Whether the folder pane is hidden with the rail's collapse button.
    folder_collapsed: bool,
    list_h: f32,
    col_sender_w: f32,
    col_date_w: f32,
    resize_drag: Option<ResizeDrag>,
    metas: Vec<MessageMeta>,
    /// Threads of `metas` (empty = flat list; see thread_list).
    threads: Vec<bya_core::threads::Thread>,
    /// `metas` index → `threads` index.
    thread_of: Vec<usize>,
    /// Visible message-list rows.
    rows: Vec<thread_list::ListRow>,
    /// Root message ids of expanded threads.
    expanded_threads: HashSet<String>,
    selected_id: Option<String>,
    message: Option<Message>,
    search: String,
    /// Text filter for the Accounts sidebar (matches name, email, protocol).
    account_filter: String,
    domain_filter: Option<DomainFilter>,
    status: String,
    /// Address copied to the clipboard recently: drives the inline
    /// "✓ Copiado" label and the transient notice in the status bar.
    copy_notice: Option<(String, Instant)>,
    compose: Option<ComposeState>,
    show_accounts: bool,
    accounts_page: accounts_view::AccountsPage,
    /// Account id awaiting the "Remove …?" confirmation.
    confirm_remove_account: Option<String>,
    /// A browser sign-in started from Settings › Accounts is running.
    account_signin_active: bool,
    account_signin_provider: OAuthProvider,
    /// Live incoming/outgoing connection checks for Settings › Accounts,
    /// keyed by account id; filled asynchronously by
    /// [`Self::check_accounts_health`].
    account_health: HashMap<String, AccountHealthState>,
    health_tx: std::sync::mpsc::Sender<(String, bya_app::health::AccountHealth)>,
    health_rx: Receiver<(String, bya_app::health::AccountHealth)>,
    show_addrbook: bool,
    /// Message Filters dialog (list, or the editor when `filter_editing`).
    show_filters: bool,
    filters: Vec<bya_core::filters::FilterRule>,
    filter_form: filters_view::FilterForm,
    filter_editing: bool,
    /// Import result / save error shown above the filter list.
    filter_notice: String,
    show_about: bool,
    show_settings: bool,
    settings_tab: SettingsTab,
    confirm_delete: bool,
    /// Exact `(folder, id, subject)` captured when opening the delete dialog.
    confirm_delete_target: Option<(String, String, String)>,
    auto_sync_done: bool,
    /// ThemeMode currently applied by the renderer; None forces re-apply.
    applied_mode: Option<ThemeMode>,
    /// Dock badge label last set (None = cleared / not yet set).
    dock_badge: Option<String>,
    settings: GuiSettings,
    view: AppView,
    show_event_editor: bool,
    calendars: Vec<StoredCalendar>,
    selected_calendar: String,
    cal_year: i64,
    cal_month: u32,
    cal_selected_day: i64,
    cal_form: CalForm,
    cal_new_name: String,
    show_html_source: bool,
    account_form: AccountForm,
    addr_search: String,
    contact_name: String,
    contact_email: String,
    contact_phone: String,
    pending: Option<Receiver<PendingResult>>,
    /// Live per-account progress updates for the running sync.
    sync_progress_rx: Option<Receiver<SyncProgress>>,
    /// `(account_id, display_name)` entries currently syncing.
    syncing_accounts: Vec<(String, String)>,
    /// `(account_id, display_name)` entries remaining in the active sync run.
    sync_queue: Vec<(String, String)>,
    /// Current `(1-based index, total)` position in the active sync run.
    sync_progress: Option<(usize, usize)>,
    /// Outgoing message delivery runs independently of sync jobs, so
    /// clicking Send during a background sync is never silently ignored.
    send_rx: Option<Receiver<PendingResult>>,
    /// Fingerprint of the compose draft being delivered by `send_rx`, so
    /// completion never clears a newer or edited draft.
    compose_send_snapshot: Option<ComposeFingerprint>,
    /// True while a background polling loop is active (prevents duplicates).
    poll_active: bool,
    /// Contact harvest (senders from mail) runs off the UI thread.
    contacts_rx: Option<Receiver<Vec<Contact>>>,
    contacts_harvest_started: bool,
    /// Mail moved to/from Junk or a sync finished: harvest again on the
    /// next frame.
    contacts_dirty: bool,
    pending_label: String,
    /// The running sync is a background push of local changes: its
    /// result only reaches the status bar on error or new mail.
    pending_quiet: bool,
    /// A local change (delete, move, flag, read…) awaits a push to the
    /// server; turned into a debounced background sync on next render.
    push_requested: bool,
    /// Debounce generation for [`Self::schedule_push`].
    push_gen: u64,
    /// A push was requested while another sync ran: push again after.
    push_after_pending: bool,
    /// Generation of the background-sync timer loop; each restart
    /// bumps it and the previous loop exits on its next tick.
    sync_timer_gen: u64,
    /// Generation and pending target for delayed mark-as-read on open.
    mark_read_gen: u64,
    pending_mark_read: Option<(String, String)>,
    /// Wrapped reading-pane paragraphs for the open message, rebuilt
    /// only when the message or pane width changes (not per frame).
    reading_cache: Option<ReadingCache>,
    /// mailto: link clicked in the reading pane (set from the link
    /// handler, which must be Send; consumed on the next render).
    pending_mailto: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// Native WebKit renderer for HTML mail (macOS) + link queue fed by
    /// its navigation handler.
    webview: webview::MailWebView,
    web_links: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    web_link_task: bool,
    /// Set by the reading pane during a frame when the native HTML view is
    /// part of the current layout; render decides actual visibility.
    web_shown: bool,
    /// Bumped whenever `reading_cache` is rebuilt, so the WebKit view
    /// reloads exactly when the prepared document changed.
    reading_build_gen: u64,
    /// Remote images the user chose to load for the open message.
    remote: Option<RemoteImagesState>,
    /// Debounced-search generation + background result channel.
    search_gen: u64,
    search_rx: Option<Receiver<(u64, Vec<MessageMeta>)>>,
    idle_rx: Option<Receiver<bya_app::sync::IdleEvent>>,
    idle_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Accounts currently holding an active IMAP IDLE session; their
    /// periodic full sync is relaxed to the safety fallback.
    idle_active_accounts: std::collections::BTreeSet<String>,
    /// Account IDs pushed by IMAP IDLE while another sync was active.
    pending_idle_accounts: Vec<String>,
    /// Deferred startup load channel (see `start_startup_load`).
    startup_rx: Option<Receiver<StartupData>>,
    /// Background Thunderbird local-mail import channel (first run).
    tb_import_rx: Option<Receiver<TbImportEvent>>,
    /// Background first-message load (startup/search applies): the
    /// reading-pane body is fetched off the UI thread so the list can
    /// paint before the parse/wrap work lands.
    message_rx: Option<Receiver<LoadedMessage>>,
    /// Set on the first render; the startup load is only applied
    /// after that, so the first frame presents (empty skeleton)
    /// without waiting for — or being repainted by — the data.
    first_frame_rendered: bool,
    next_frame_armed: bool,
    /// This window shows one message on its own (opened by double-click
    /// in the list): only the reading pane, no sync timers or IDLE watcher.
    is_message_window: bool,
    // GPUI state
    focus_handle: FocusHandle,
    /// Field whose kit input holds keyboard focus (refreshed each render).
    active_field: Option<FieldId>,
    /// Kit input state per single-line field; mirrored to/from the Strings.
    inputs: HashMap<FieldId, Entity<InputState>>,
    /// Multi-line compose body.
    body_input: Option<Entity<TextareaState>>,
    _input_subs: Vec<Subscription>,
    /// Focus this field's input on the next render (needs a Window).
    focus_request: Option<FieldId>,
    /// Compose contents as first rendered; Escape/close only discards a
    /// compose that still matches it (see `close_compose`).
    compose_baseline: Option<ComposeFingerprint>,
    /// Menu bar as last installed; rebuilt when labels/checks change.
    menu_state: Option<MenuState>,
    /// "New Folder" dialog and its name field.
    show_new_folder: bool,
    new_folder_name: String,
    /// Folder awaiting "Delete Folder" confirmation.
    confirm_delete_folder: Option<String>,
    /// When the last Get Messages finished cleanly (sidebar status).
    last_sync_at: Option<i64>,
    /// Move focus off any input on the next render.
    blur_request: bool,
    list_scroll: gpui::UniformListScrollHandle,
    folder_scroll: ScrollHandle,
    reading_scroll: ScrollHandle,
    overlay_scroll: ScrollHandle,
    cal_scroll: ScrollHandle,
    /// Scroll the week/day time grid to working hours on next render.
    cal_scroll_pending: std::cell::Cell<bool>,
    /// Tag definitions (`<profile>/tags.json`, shared with the CLI).
    tag_defs: TagSet,
    /// Settings › Tags add row.
    new_tag_name: String,
    new_tag_color: String,
    /// VIP correspondents (`<profile>/vip-senders.json`).
    vip_set: VipSet,
    /// Settings › VIP add row.
    new_vip_email: String,
    new_vip_color: String,
}

impl Focusable for ByaMailApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ByaMailApp {
    fn new(
        profile_dir: PathBuf,
        cx: &mut Context<Self>,
        startup_rx: Option<Receiver<StartupData>>,
    ) -> ByaMailApp {
        Self::new_window(profile_dir, cx, startup_rx, None)
    }

    /// Standalone window opened by double-clicking a message: it reuses the
    /// reading pane to show only that e-mail, without syncing or scanning
    /// the mailbox in the background.
    fn new_message_window(
        profile_dir: PathBuf,
        folder: String,
        id: String,
        cx: &mut Context<Self>,
    ) -> ByaMailApp {
        let mut app = Self::new_window(profile_dir, cx, None, Some((folder, id)));
        app.load_selected(false);
        app
    }

    fn new_window(
        profile_dir: PathBuf,
        cx: &mut Context<Self>,
        startup_rx: Option<Receiver<StartupData>>,
        standalone_message: Option<(String, String)>,
    ) -> ByaMailApp {
        let store = Store::new(profile_dir.join("Mail"));
        let _ = store.init();
        let profile = Profile::load(&profile_dir);
        let _ = store.ensure_account_folders(&profile.accounts);
        let standalone = standalone_message.is_some();
        let initial_folder = match &standalone_message {
            Some((folder, _)) => folder.clone(),
            None => profile
                .accounts
                .first()
                .map(|a| scoped_folder(&a.id, FOLDER_INBOX))
                .unwrap_or_else(|| FOLDER_INBOX.to_string()),
        };
        let initial_selected = standalone_message.as_ref().map(|(_, id)| id.clone());
        let address_book = AddressBook::load(&profile_dir);
        let settings = GuiSettings::load(&profile_dir);
        let calendars = {
            let store = CalendarStore::new(&profile_dir);
            vec![store.ensure_default()]
        };
        let cal_selected_day = today_days();
        let (cal_year, cal_month, _) = civil_from_days(cal_selected_day);
        let selected_calendar = calendars
            .first()
            .map(|c| c.id.clone())
            .unwrap_or_else(|| "calendar".into());
        let cal_form = CalForm::new_for_day(cal_selected_day);
        let tag_defs = TagSet::load(&profile_dir);
        let vip_set = VipSet::load(&profile_dir);
        let (health_tx, health_rx) = channel();
        let mut app = ByaMailApp {
            profile_dir,
            store,
            profile,
            address_book,
            folders: Vec::new(),
            selected_folder: initial_folder,
            collapsed_accounts: settings.collapsed_accounts.iter().cloned().collect(),
            new_unread: HashMap::new(),
            viewed_new_folder: None,
            sync_errors: HashMap::new(),
            sidebar_w: settings.sidebar_w,
            folder_collapsed: false,
            list_h: settings.list_h,
            col_sender_w: settings.col_sender_w,
            col_date_w: settings.col_date_w,
            resize_drag: None,
            metas: Vec::new(),
            threads: Vec::new(),
            thread_of: Vec::new(),
            rows: Vec::new(),
            expanded_threads: HashSet::new(),
            selected_id: initial_selected,
            message: None,
            search: String::new(),
            account_filter: String::new(),
            domain_filter: None,
            status: "Loading…".to_string(),
            copy_notice: None,
            compose: None,
            show_accounts: false,
            show_addrbook: false,
            show_filters: false,
            filters: Vec::new(),
            filter_form: filters_view::FilterForm::default(),
            filter_editing: false,
            filter_notice: String::new(),
            show_about: false,
            show_settings: false,
            settings_tab: SettingsTab::General,
            view: settings.view,
            show_event_editor: false,
            calendars,
            selected_calendar,
            cal_year,
            cal_month,
            cal_selected_day,
            cal_form,
            cal_new_name: String::new(),
            confirm_delete: false,
            confirm_delete_target: None,
            auto_sync_done: standalone,
            settings,
            applied_mode: None,
            dock_badge: None,
            show_html_source: false,
            account_form: AccountForm::blank(),
            accounts_page: Default::default(),
            confirm_remove_account: None,
            account_signin_active: false,
            account_signin_provider: OAuthProvider::Google,
            account_health: HashMap::new(),
            health_tx,
            health_rx,
            addr_search: String::new(),
            contact_name: String::new(),
            contact_email: String::new(),
            contact_phone: String::new(),
            pending: None,
            sync_progress_rx: None,
            syncing_accounts: Vec::new(),
            sync_queue: Vec::new(),
            sync_progress: None,
            send_rx: None,
            compose_send_snapshot: None,
            poll_active: false,
            contacts_rx: None,
            contacts_harvest_started: false,
            contacts_dirty: false,
            idle_rx: None,
            idle_stop: None,
            idle_active_accounts: std::collections::BTreeSet::new(),
            pending_idle_accounts: Vec::new(),
            pending_label: String::new(),
            pending_quiet: false,
            push_requested: false,
            push_gen: 0,
            push_after_pending: false,
            sync_timer_gen: 0,
            mark_read_gen: 0,
            pending_mark_read: None,
            reading_cache: None,
            pending_mailto: Default::default(),
            webview: Default::default(),
            web_links: Default::default(),
            web_link_task: false,
            web_shown: false,
            reading_build_gen: 0,
            remote: None,
            search_gen: 0,
            search_rx: None,
            startup_rx: None,
            tb_import_rx: None,
            message_rx: None,
            first_frame_rendered: false,
            next_frame_armed: false,
            is_message_window: standalone,
            focus_handle: cx.focus_handle(),
            active_field: None,
            inputs: HashMap::new(),
            body_input: None,
            _input_subs: Vec::new(),
            focus_request: None,
            compose_baseline: None,
            menu_state: None,
            show_new_folder: false,
            new_folder_name: String::new(),
            confirm_delete_folder: None,
            last_sync_at: None,
            blur_request: false,
            folder_scroll: ScrollHandle::new(),
            list_scroll: gpui::UniformListScrollHandle::new(),
            reading_scroll: ScrollHandle::new(),
            overlay_scroll: ScrollHandle::new(),
            cal_scroll: ScrollHandle::new(),
            cal_scroll_pending: std::cell::Cell::new(true),
            tag_defs,
            new_tag_name: String::new(),
            new_tag_color: String::new(),
            vip_set,
            new_vip_email: String::new(),
            new_vip_color: String::new(),
        };
        app.new_tag_color = tags_view::unused_color(&app.tag_defs).to_string();
        app.new_vip_color = vip_view::default_color().to_string();
        if !standalone {
            app.start_tb_import();
            app.start_startup_load(cx, startup_rx);
            app.restart_sync_timer(cx);
        }
        if webview::SUPPORTED {
            app.start_web_link_poll(cx);
        }
        app
    }

    /// Drain links clicked in the native HTML renderer and forward them
    /// to the OS (or the in-app composer for `mailto:`).
    fn start_web_link_poll(&mut self, cx: &mut Context<Self>) {
        if !webview::SUPPORTED || self.web_link_task {
            return;
        }
        self.web_link_task = true;
        let links = self.web_links.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let urls: Vec<String> = match links.lock() {
                    Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
                    _ => Vec::new(),
                };
                let alive = this.update(cx, |app, cx| {
                    let mut changed = false;
                    for url in urls {
                        let url = url.trim();
                        if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
                            app.compose_mailto(&url[7..]);
                            changed = true;
                        } else if is_openable_url(url) {
                            cx.open_url(url);
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// First run: import local mailboxes from the detected Thunderbird
    /// profile in the background (accounts were imported before startup).
    /// The resumable marker prevents duplicate messages on later runs.
    fn start_tb_import(&mut self) {
        if self.tb_import_rx.is_some()
            || !bya_app::thunderbird::mail_import_pending(&self.profile_dir)
        {
            return;
        }
        let Some(tb) = bya_app::thunderbird::find_profile(None) else {
            return;
        };
        let (tx, rx) = channel();
        let store = self.store.clone();
        let pdir = self.profile_dir.clone();
        thread::spawn(move || {
            let tx_progress = tx.clone();
            let mut progress = move |p: &bya_app::thunderbird::MailProgress| {
                let _ = tx_progress.send(TbImportEvent::Progress(p.clone()));
            };
            let res = bya_app::thunderbird::import_mail(&pdir, &store, &tb, &mut progress, false)
                .map_err(|e| e.to_string());
            let _ = tx.send(TbImportEvent::Done(res));
        });
        self.tb_import_rx = Some(rx);
        self.status = "Importing mail from Thunderbird…".to_string();
    }

    /// Background startup load: folders+stats, the selected folder's metas
    /// and all calendars, off the UI thread so the first frame shows
    /// immediately. Results are applied in `poll_pending`.
    fn start_idle_watcher(&mut self) {
        if self.idle_rx.is_some() || !self.settings.idle_watch_enabled {
            return;
        }
        if !self.profile.accounts.iter().any(|a| a.imap.is_some()) {
            return;
        }
        let (tx, rx) = channel();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = stop.clone();
        let dir = self.profile_dir.clone();
        let profile = self.profile.clone();
        thread::spawn(move || bya_app::sync::watch_imap(&dir, &profile, tx, stop_bg));
        self.idle_stop = Some(stop);
        self.idle_rx = Some(rx);
    }

    fn start_startup_load(&mut self, cx: &mut Context<Self>, rx: Option<Receiver<StartupData>>) {
        self.startup_rx = Some(rx.unwrap_or_else(|| {
            spawn_startup_load(
                self.store.clone(),
                self.profile_dir.clone(),
                self.selected_folder.clone(),
            )
        }));
        self.start_poll(cx);
        self.start_idle_watcher();
    }

    /// Effective sync interval in minutes for `account_id`: custom override
    /// if set, otherwise the global default `sync_interval_minutes`.
    fn effective_sync_interval(&self, account_id: &str) -> u32 {
        self.settings
            .account_sync_intervals
            .get(account_id)
            .copied()
            .unwrap_or(self.settings.sync_interval_minutes)
    }

    /// Interval actually used by the timer: accounts with an active IDLE
    /// session fall back to a slower safety sweep instead of polling.
    fn scheduled_sync_interval(&self, account_id: &str) -> u32 {
        interval_with_idle(
            self.effective_sync_interval(account_id),
            self.idle_active_accounts.contains(account_id),
        )
    }

    /// Background sync scheduler supporting a global default interval plus
    /// optional per-account overrides. Each restart bumps `sync_timer_gen`
    /// so any previous loop exits cleanly.
    fn restart_sync_timer(&mut self, cx: &mut Context<Self>) {
        self.sync_timer_gen += 1;
        let gen = self.sync_timer_gen;
        let has_enabled = self
            .profile
            .accounts
            .iter()
            .any(|a| self.scheduled_sync_interval(&a.id) > 0);
        if !has_enabled {
            return;
        }
        let now = std::time::Instant::now();
        let mut due: HashMap<String, std::time::Instant> = self
            .profile
            .accounts
            .iter()
            .filter_map(|a| {
                let m = self.scheduled_sync_interval(&a.id);
                (m > 0).then(|| (a.id.clone(), now + Duration::from_secs(u64::from(m) * 60)))
            })
            .collect();
        cx.spawn(async move |this, cx| {
            loop {
                let now = std::time::Instant::now();
                let next_wait = due
                    .values()
                    .map(|t| t.saturating_duration_since(now))
                    .min()
                    .map(|d| d.max(Duration::from_secs(5)));
                let Some(wait) = next_wait else {
                    break;
                };
                cx.background_executor().timer(wait).await;
                let alive = this
                    .update(cx, |app, cx| {
                        if app.sync_timer_gen != gen {
                            return false;
                        }
                        let now = std::time::Instant::now();
                        let mut due_ids: Vec<String> = Vec::new();
                        let mut next_due: HashMap<String, std::time::Instant> = HashMap::new();
                        for acct in &app.profile.accounts {
                            let m = app.scheduled_sync_interval(&acct.id);
                            if m == 0 {
                                continue;
                            }
                            let interval = Duration::from_secs(u64::from(m) * 60);
                            let t = due.get(&acct.id).copied().unwrap_or(now + interval);
                            if t <= now {
                                due_ids.push(acct.id.clone());
                                next_due.insert(acct.id.clone(), now + interval);
                            } else {
                                next_due.insert(acct.id.clone(), t);
                            }
                        }
                        if due_ids.is_empty() {
                            due = next_due;
                            return !due.is_empty();
                        }
                        if app.pending.is_none() {
                            due = next_due;
                            app.start_sync_accounts(cx, true, Some(due_ids));
                        } else {
                            // Keep overdue accounts queued until the active sync finishes.
                            for id in due_ids {
                                next_due.insert(id, now + Duration::from_secs(5));
                            }
                            due = next_due;
                        }
                        !due.is_empty()
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_sync_interval(&mut self, minutes: u32, cx: &mut Context<Self>) {
        self.settings.sync_interval_minutes = minutes;
        self.save_settings();
        self.restart_sync_timer(cx);
    }

    fn apply_sync_interval_to_all(&mut self, cx: &mut Context<Self>) {
        let minutes = self.settings.sync_interval_minutes;
        self.settings.account_sync_intervals.clear();
        self.save_settings();
        self.restart_sync_timer(cx);
        self.set_status(format!(
            "Sync interval set to {} for all accounts",
            fmt_sync_interval(minutes)
        ));
    }

    fn set_account_sync_interval(
        &mut self,
        account_id: String,
        minutes: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        match minutes {
            Some(m) => {
                self.settings.account_sync_intervals.insert(account_id, m);
            }
            None => {
                self.settings.account_sync_intervals.remove(&account_id);
            }
        }
        self.save_settings();
        self.restart_sync_timer(cx);
    }

    fn save_settings(&self) {
        self.settings.save(&self.profile_dir);
    }

    fn set_theme_pref(&mut self, pref: ThemePref, _cx: &mut Context<Self>) {
        self.settings.theme = pref;
        self.save_settings();
        // Re-resolve against the live window appearance on next render.
        self.applied_mode = None;
    }

    fn set_status(&mut self, s: impl Into<String>) {
        self.status = s.into();
    }

    /// Scan all mail folders on a background thread and build contacts
    /// from the people who sent mail (spam senders excluded). The result
    /// is merged into the address book when it lands in `poll_pending`.
    fn spawn_contacts_harvest(&mut self) {
        if self.contacts_rx.is_some() || self.is_message_window {
            return;
        }
        let store = self.store.clone();
        let accounts = self.profile.accounts.clone();
        let (tx, rx) = channel::<Vec<Contact>>();
        thread::spawn(move || {
            let contacts = bya_app::contacts::harvest_sender_contacts(&store, &accounts);
            let _ = tx.send(contacts);
        });
        self.contacts_rx = Some(rx);
    }

    fn start_contacts_harvest(&mut self, cx: &mut Context<Self>) {
        if self.contacts_rx.is_some() {
            return;
        }
        self.spawn_contacts_harvest();
        self.start_poll(cx);
        cx.notify();
    }

    /// Contacts matching the token being typed in a To/Cc/Bcc field.
    fn recipient_suggestions(&self, field: FieldId) -> Vec<Contact> {
        if self.compose.is_none() {
            return Vec::new();
        }
        let q = recipient_query(self.field_text(field));
        if q.is_empty() {
            return Vec::new();
        }
        match_contacts(&self.address_book.contacts, q, 8)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Put a chosen contact into the recipient field, replacing only the
    /// token currently being typed and keeping earlier recipients.
    fn pick_contact(&mut self, field: FieldId, contact: &Contact, cx: &mut Context<Self>) {
        if self.compose.is_none() {
            return;
        }
        let current = self.field_text(field).to_string();
        let updated = insert_contact_text(&current, contact);
        *self.field_text_mut(field) = updated;
        self.focus_request = Some(field);
        cx.notify();
    }

    /// Enter on an open suggestion list accepts the first match.
    fn accept_first_suggestion(&mut self, field: FieldId, cx: &mut Context<Self>) -> bool {
        if let Some(c) = self.recipient_suggestions(field).into_iter().next() {
            self.pick_contact(field, &c, cx);
            true
        } else {
            false
        }
    }

    fn suggestion_list(
        &self,
        field: FieldId,
        prefix: &'static str,
        suggestions: Vec<Contact>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        let len = suggestions.len();
        let mut list = div()
            .id(SharedString::from(format!("sug-list-{prefix}")))
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .overflow_hidden();
        for (i, c) in suggestions.into_iter().enumerate() {
            let contact = c.clone();
            let email = c.emails.first().cloned().unwrap_or_default();
            let show_email = !c.name.eq_ignore_ascii_case(&email);
            let row = div()
                .id(SharedString::from(format!("sug-{prefix}-{i}")))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px(px(10.0))
                .py(px(5.0))
                .cursor_pointer()
                .hover(|s| s.bg(p.hover))
                .when(i + 1 < len, |d| d.border_b_1().border_color(p.border))
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg)
                        .child(c.name.clone()),
                )
                .when(show_email && !email.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(p.muted)
                            .child(email.clone()),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.pick_contact(field, &contact, cx);
                    }),
                );
            list = list.child(row);
        }
        list.into_any_element()
    }

    fn copied_recently(&self, email: &str) -> bool {
        self.copy_notice
            .as_ref()
            .is_some_and(|(addr, _)| addr.eq_ignore_ascii_case(email))
    }

    /// Copy a sender address to the clipboard and show transient feedback
    /// inline ("✓ Copiado") and in the status bar. Does nothing when no
    /// address can be extracted from `raw`.
    /// Inline clickable entries for a To/Cc list in the reading-pane
    /// header. Each shows the display name (or bare address); clicking
    /// copies that mailbox's address and temporarily swaps its label to
    /// "✓ Copiado".
    fn recipient_elems(
        &self,
        addrs: &[MailAddress],
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let p = palette(cx);
        let hover_bg = p.accent.opacity(0.12);
        let mut out = Vec::with_capacity(addrs.len() * 2);
        for (idx, a) in addrs.iter().enumerate() {
            let label = a
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(&a.email)
                .to_string();
            let email = extract_email(&a.email);
            let copied = email
                .as_deref()
                .is_some_and(|e| self.copied_recently(e));
            let mut el = div()
                .id(SharedString::from(format!("copy-{prefix}-{idx}")))
                .min_w_0()
                .max_w(px(340.0))
                .truncate()
                .px(px(4.0))
                .py(px(1.0))
                .mx(px(-4.0))
                .rounded(px(4.0))
                .text_size(px(12.0))
                .font_weight(if copied {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if copied { p.success } else { p.fg })
                .child(if copied {
                    "✓ Copiado".to_string()
                } else {
                    label
                });
            if let Some(email) = email {
                el = el
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.copy_address(&email, cx);
                    }));
            }
            out.push(el.into_any_element());
            if idx + 1 < addrs.len() {
                out.push(
                    div()
                        .flex_none()
                        .text_size(px(12.0))
                        .text_color(p.fg)
                        .child(",")
                        .into_any_element(),
                );
            }
        }
        out
    }

    fn copy_address(&mut self, raw: &str, cx: &mut Context<Self>) {
        let Some(email) = extract_email(raw) else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(email.clone()));
        let stamp = Instant::now();
        self.copy_notice = Some((email, stamp));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1800))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app
                    .copy_notice
                    .as_ref()
                    .is_some_and(|(_, t)| *t == stamp)
                {
                    app.copy_notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_folders(&mut self) {
        let _ = self.store.ensure_account_folders(&self.profile.accounts);
        let names = self.store.list_folders().unwrap_or_default();
        self.folders = names
            .iter()
            .map(|n| {
                let (total, unread) = self.store.folder_stats(n).unwrap_or((0, 0));
                FolderInfo {
                    name: n.clone(),
                    unread,
                    total,
                }
            })
            .collect();
        if !self.folders.iter().any(|f| f.name == self.selected_folder) {
            let previous_scope = account_scope_of(&self.selected_folder).map(str::to_string);
            let fallback = self
                .profile
                .accounts
                .iter()
                .find(|a| Some(account_scope(&a.id)) == previous_scope)
                .map(|a| scoped_folder(&a.id, FOLDER_INBOX))
                .filter(|f| self.folders.iter().any(|x| &x.name == f))
                .or_else(|| {
                    self.profile
                        .accounts
                        .first()
                        .map(|a| scoped_folder(&a.id, FOLDER_INBOX))
                        .filter(|f| self.folders.iter().any(|x| &x.name == f))
                })
                .or_else(|| self.folders.first().map(|f| f.name.clone()));
            if let Some(f) = fallback {
                self.selected_folder = f;
            }
        }
    }

    fn inbox_unread(&self) -> usize {
        self.folders
            .iter()
            .filter(|f| special_folder(&f.name) == Some(SpecialFolder::Inbox))
            .map(|f| f.unread)
            .sum()
    }

    fn refresh_messages(&mut self) {
        let folder = self.selected_folder.clone();
        // Store listings/searches are already newest-first; no re-sort.
        let metas = if self.search.trim().is_empty() {
            self.store.list_messages(&folder).unwrap_or_default()
        } else {
            let q = SearchQuery::parse(&self.search);
            self.store.search_folder(&folder, &q).unwrap_or_default()
        };
        self.apply_metas(metas);
    }

    /// Replace the listing; returns true when the selection changed
    /// and the newly selected message still needs loading.
    fn apply_metas_inner(&mut self, metas: Vec<MessageMeta>) -> bool {
        // Remember where the selected row sat before the listing changed.
        // If the selected message vanished (deleted, junked, archived,
        // moved, filtered), fall back to that slot — the next row below —
        // or to the last row when it was at the bottom, instead of
        // jumping back to the top of the list.
        let old_pos = self
            .selected_id
            .as_deref()
            .and_then(|id| self.rows.iter().position(|r| self.metas[r.meta].id == id));
        self.metas = metas;
        self.sort_metas();
        self.rebuild_threads();
        let still = self
            .selected_id
            .as_ref()
            .map(|id| self.metas.iter().any(|m| &m.id == id))
            .unwrap_or(false);
        if !still {
            let next = old_pos
                .and_then(|pos| selection_after_removal(pos, self.rows.len()))
                .and_then(|i| self.rows.get(i))
                .or_else(|| self.rows.first())
                .map(|r| self.metas[r.meta].id.clone());
            self.selected_id = next;
            self.message = None;
            self.reading_cache = None;
            if let Some(id) = self.selected_id.clone() {
                if let Some(i) = self.rows.iter().position(|r| self.metas[r.meta].id == id) {
                    self.list_scroll
                        .scroll_to_item(i, gpui::ScrollStrategy::Nearest);
                }
            }
            return self.selected_id.is_some();
        }
        self.reveal_selected();
        false
    }

    fn apply_metas(&mut self, metas: Vec<MessageMeta>) {
        if self.apply_metas_inner(metas) {
            self.load_selected(false);
        }
    }

    /// Startup/search applies: populate the list now, fetch the first
    /// message's body on a background thread (see `message_rx`).
    fn apply_metas_deferred(&mut self, metas: Vec<MessageMeta>, cx: &mut Context<Self>) {
        if self.apply_metas_inner(metas) {
            self.load_selected_async(cx);
        }
    }

    fn load_selected_async(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_id.clone() else {
            return;
        };
        let folder = self.selected_folder.clone();
        let store = self.store.clone();
        let (tx, rx) = channel();
        self.message_rx = Some(rx);
        thread::spawn(move || {
            let res = store.read_message(&folder, &id).map_err(|e| e.to_string());
            let _ = tx.send((folder, id, res));
        });
        self.start_poll(cx);
    }

    fn folder_new_count(&self, folder: &str) -> usize {
        self.new_unread.get(folder).map_or(0, HashSet::len)
    }

    fn account_new_count(&self, scope: &str) -> usize {
        self.new_unread
            .iter()
            .filter(|(f, _)| account_scope_of(f) == Some(scope))
            .map(|(_, ids)| ids.len())
            .sum()
    }

    fn is_message_new(&self, folder: &str, id: &str) -> bool {
        self.new_unread
            .get(folder)
            .is_some_and(|ids| ids.contains(id))
    }

    fn clear_new_message(&mut self, folder: &str, id: &str) {
        let mut empty = false;
        if let Some(ids) = self.new_unread.get_mut(folder) {
            ids.remove(id);
            empty = ids.is_empty();
        }
        if empty {
            self.new_unread.remove(folder);
            if self.viewed_new_folder.as_deref() == Some(folder) {
                self.viewed_new_folder = None;
            }
        }
    }

    fn save_collapsed_accounts(&mut self) {
        let mut list: Vec<String> = self.collapsed_accounts.iter().cloned().collect();
        list.sort();
        self.settings.collapsed_accounts = list;
        self.save_settings();
    }

    fn select_folder(&mut self, name: &str) {
        if let Some(prev) = self.viewed_new_folder.take() {
            if prev != name {
                self.new_unread.remove(&prev);
            }
        }
        if self.new_unread.contains_key(name) {
            self.viewed_new_folder = Some(name.to_string());
        }
        self.mark_read_gen += 1;
        self.pending_mark_read = None;
        self.selected_folder = name.to_string();
        self.selected_id = None;
        self.message = None;
        self.reading_cache = None;
        self.list_scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        self.refresh_messages();
    }

    fn load_selected(&mut self, mark_seen: bool) {
        self.message_rx = None;
        let Some(id) = self.selected_id.clone() else {
            self.message = None;
            return;
        };
        let folder = self.selected_folder.clone();
        match self.store.read_message(&folder, &id) {
            Ok(mut m) => {
                if mark_seen && m.flags.is_unread() {
                    if self.store.toggle_flags(&folder, &id, Flags::SEEN).is_ok() {
                        m.flags.insert(Flags::SEEN);
                        self.push_requested = true;
                        if let Some(info) = self.folders.iter_mut().find(|f| f.name == folder) {
                            info.unread = info.unread.saturating_sub(1);
                        }
                        self.clear_new_message(&folder, &id);
                    }
                    for meta in self.metas.iter_mut() {
                        if meta.id == id {
                            meta.flags.insert(Flags::SEEN);
                        }
                    }
                }
                if self
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.folder != m.folder || r.id != m.id)
                {
                    self.remote = None;
                }
                self.message = Some(m);
                self.reading_cache = None;
                self.show_html_source = self.settings.show_html_default;
            }
            Err(e) => {
                self.set_status(format!("Cannot read message: {}", e));
                self.message = None;
            }
        }
    }

    fn select_message(&mut self, id: &str) {
        self.mark_read_gen += 1;
        self.pending_mark_read = None;
        self.selected_id = Some(id.to_string());
        self.reveal_selected();
        let delay = self.settings.mark_read_delay_secs;
        if self.settings.mark_read_on_open && delay == 0 {
            self.load_selected(true);
        } else {
            self.load_selected(false);
            if self.settings.mark_read_on_open
                && self.message.as_ref().is_some_and(|m| m.flags.is_unread())
            {
                self.pending_mark_read = Some((self.selected_folder.clone(), id.to_string()));
            }
        }
    }

    /// Open the selected message in its own window (double-click in the
    /// list), showing only that e-mail.
    fn open_message_window(&mut self, id: &str, cx: &mut Context<Self>) {
        let folder = self.selected_folder.clone();
        let id = id.to_string();
        let profile_dir = self.profile_dir.clone();
        let subject = self
            .message
            .as_ref()
            .filter(|m| m.folder == folder && m.id == id)
            .map(|m| m.subject.trim().to_string())
            .unwrap_or_default();
        let title = if subject.is_empty() {
            "Bya Mail".to_string()
        } else {
            format!("{} — Bya Mail", truncate(&subject, 64))
        };
        let bounds = Bounds::centered(None, size(px(900.0), px(700.0)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(420.0), px(320.0))),
                app_id: Some("com.byamail.ByaMail".into()),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(SharedString::from(title)),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            },
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    let mut app = ByaMailApp::new_message_window(
                        profile_dir.clone(),
                        folder.clone(),
                        id.clone(),
                        cx,
                    );
                    app.init_inputs(window, cx);
                    app
                })
            },
        )
        .detach_and_log_err(cx);
    }

    fn mark_message_read(&mut self, folder: &str, id: &str) -> bool {
        let unread = self
            .message
            .as_ref()
            .is_some_and(|m| m.folder == folder && m.id == id && m.flags.is_unread());
        if !unread {
            return false;
        }
        if self.store.toggle_flags(folder, id, Flags::SEEN).is_err() {
            return false;
        }
        if let Some(m) = self
            .message
            .as_mut()
            .filter(|m| m.folder == folder && m.id == id)
        {
            m.flags.insert(Flags::SEEN);
        }
        self.push_requested = true;
        if let Some(info) = self.folders.iter_mut().find(|f| f.name == folder) {
            info.unread = info.unread.saturating_sub(1);
        }
        self.clear_new_message(folder, id);
        for meta in self.metas.iter_mut() {
            if meta.id == id {
                meta.flags.insert(Flags::SEEN);
            }
        }
        true
    }

    fn schedule_mark_read(&mut self, folder: String, id: String, cx: &mut Context<Self>) {
        let delay = self.settings.mark_read_delay_secs;
        if !self.settings.mark_read_on_open {
            return;
        }
        if delay == 0 {
            self.mark_message_read(&folder, &id);
            return;
        }
        let gen = self.mark_read_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(u64::from(delay)))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.mark_read_gen != gen || !app.settings.mark_read_on_open {
                    return;
                }
                if app.selected_folder == folder
                    && app.selected_id.as_deref() == Some(id.as_str())
                    && app.mark_message_read(&folder, &id)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Select a row for a context-menu action without marking it read
    /// (right-click acts on a message; it does not open it).
    fn select_for_action(&mut self, id: &str) {
        if self.selected_id.as_deref() != Some(id) || self.message.is_none() {
            self.selected_id = Some(id.to_string());
            self.load_selected(false);
        }
    }

    /// Right-click menu for a message row (Thunderbird's thread-pane
    /// context menu): every item selects the row first, then runs the
    /// same action as the reading-pane toolbar.
    /// Right-click menu on an account header: fetch new mail for just
    /// this account instead of every configured account, or jump to its
    /// settings.
    fn account_context_menu(
        menu: gpui_kit::component::menu::PopupMenu,
        app: gpui::WeakEntity<ByaMailApp>,
        account_id: String,
        busy: bool,
    ) -> gpui_kit::component::menu::PopupMenu {
        use gpui_kit::component::menu::PopupMenuItem;
        let sync = {
            let app = app.clone();
            PopupMenuItem::new("Verificar novas mensagens".to_string())
                .icon(Icon::new(KitIcon::RefreshCw))
                .disabled(busy)
                .on_click(move |_ev, _w, cx| {
                    let id = account_id.clone();
                    let _ = app.update(cx, move |app, cx| {
                        app.blur_fields();
                        app.start_sync_accounts(cx, false, Some(vec![id]));
                        cx.notify();
                    });
                })
        };
        let settings = PopupMenuItem::new("Configurações da conta…".to_string())
            .icon(Icon::new(KitIcon::Settings))
            .on_click(move |_ev, _w, cx| {
                let _ = app.update(cx, |app, cx| {
                    app.blur_fields();
                    app.close_top_overlay();
                    app.show_accounts = true;
                    cx.notify();
                });
            });
        menu.item(sync).separator().item(settings)
    }

    /// Right-click menu on a folder row. Each command first selects the
    /// folder, so the list shows what the command acted on.
    fn folder_context_menu(
        menu: gpui_kit::component::menu::PopupMenu,
        app: gpui::WeakEntity<ByaMailApp>,
        folder: String,
        has_unread: bool,
        busy: bool,
    ) -> gpui_kit::component::menu::PopupMenu {
        use gpui_kit::component::menu::PopupMenuItem;
        let item = |label: &str,
                    icon: KitIcon,
                    enabled: bool,
                    f: fn(&mut ByaMailApp, &str, &mut Context<ByaMailApp>)| {
            let app = app.clone();
            let folder = folder.clone();
            PopupMenuItem::new(label.to_string())
                .icon(Icon::new(icon))
                .disabled(!enabled)
                .on_click(move |_ev, _window, cx| {
                    let folder = folder.clone();
                    let _ = app.update(cx, move |app, cx| {
                        app.blur_fields();
                        if app.selected_folder != folder {
                            app.select_folder(&folder);
                        }
                        f(app, &folder, cx);
                        cx.notify();
                    });
                })
        };
        menu.item(item(
            "Mark All as Read",
            KitIcon::MailOpen,
            has_unread,
            |app, _, _| app.mark_all_read(),
        ))
        .item(item("Apply Rules", KitIcon::Funnel, !busy, |app, _, cx| {
            app.run_filters_on_folder(cx)
        }))
        .item(item(
            "Export Mailbox…",
            KitIcon::Download,
            true,
            |app, f, _| app.export_folder(f),
        ))
        .separator()
        .item(item(
            "New Folder…",
            KitIcon::FolderPlus,
            true,
            |app, _, _| app.open_new_folder(),
        ))
        .item(item(
            "Delete Folder…",
            KitIcon::Trash,
            Self::can_delete_folder(&folder),
            |app, f, _| app.request_delete_folder(f),
        ))
    }

    fn message_context_menu(
        menu: gpui_kit::component::menu::PopupMenu,
        window: &mut Window,
        cx: &mut Context<gpui_kit::component::menu::PopupMenu>,
        app: gpui::WeakEntity<ByaMailApp>,
        ctx: MsgMenuCtx,
    ) -> gpui_kit::component::menu::PopupMenu {
        use gpui_kit::component::menu::PopupMenuItem;
        let row_id = ctx.id.clone();
        let tag_app = app.clone();
        let item = move |label: &str, icon: KitIcon, action: MsgMenuAction| {
            let app = app.clone();
            let id = row_id.clone();
            PopupMenuItem::new(label.to_string())
                .icon(Icon::new(icon))
                .on_click(move |_ev, _window, cx| {
                    let action = action.clone();
                    let id = id.clone();
                    let _ = app.update(cx, move |app, cx| {
                        app.blur_fields();
                        app.select_for_action(&id);
                        match action {
                            MsgMenuAction::Reply(all) => app.compose_reply(all),
                            MsgMenuAction::Forward => app.compose_forward(),
                            MsgMenuAction::Op(op) => app.act_selected(&op),
                        }
                        cx.notify();
                    });
                })
        };
        let op = |s: &str| MsgMenuAction::Op(s.to_string());
        let mut menu = menu
            .item(item("Reply", KitIcon::Reply, MsgMenuAction::Reply(false)))
            .item(item(
                "Reply All",
                KitIcon::ReplyAll,
                MsgMenuAction::Reply(true),
            ))
            .item(item("Forward", KitIcon::Forward, MsgMenuAction::Forward))
            .separator()
            .item(if ctx.unread {
                item("Mark as Read", KitIcon::MailOpen, op("read"))
            } else {
                item("Mark as Unread", KitIcon::Mail, op("read"))
            })
            .item(item(
                if ctx.flagged { "Remove Star" } else { "Star" },
                KitIcon::Star,
                op("flag"),
            ))
            .separator();
        let targets: Vec<(String, String)> = ctx
            .folders
            .iter()
            .filter(|(f, _)| !f.eq_ignore_ascii_case(&ctx.folder))
            .cloned()
            .collect();
        if !targets.is_empty() {
            let item = item.clone();
            menu = menu.submenu("Move To", window, cx, move |mut sub, _w, _cx| {
                for (f, label) in &targets {
                    sub = sub.item(item(
                        label,
                        folder_icon(f),
                        MsgMenuAction::Op(format!("move:{}", f)),
                    ));
                }
                sub
            });
        }
        {
            let app = tag_app.clone();
            let tags = ctx.tags.clone();
            let id = ctx.id.clone();
            menu = menu.submenu("Tag", window, cx, move |sub, _w, _cx| {
                ByaMailApp::fill_tag_menu(sub, app.clone(), tags.clone(), Some(id.clone()))
            });
        }
        {
            let app = tag_app;
            let email = ctx.vip_email.clone();
            let color = ctx.vip_color.clone();
            let id = ctx.id.clone();
            menu = menu.submenu("VIP", window, cx, move |sub, _w, _cx| {
                ByaMailApp::fill_vip_menu(
                    sub,
                    app.clone(),
                    email.clone(),
                    color.clone(),
                    Some(id.clone()),
                )
            });
        }
        menu.item(item("Archive", KitIcon::Archive, op("archive")))
            .item(if ctx.in_junk {
                item("Mark Not Junk", KitIcon::MailWarning, op("notjunk"))
            } else {
                item("Mark as Junk", KitIcon::MailWarning, op("junk"))
            })
            .separator()
            .item(item("Delete", KitIcon::Trash, op("delete")).danger())
    }

    fn act_selected(&mut self, op: &str) {
        self.act_selected_confirmed(op, false);
    }

    fn act_selected_confirmed(&mut self, op: &str, confirmed: bool) {
        if op == "delete" && !confirmed && self.settings.confirm_delete {
            let Some(id) = self.selected_id.clone() else {
                return;
            };
            let folder = self.selected_folder.clone();
            let subject = self
                .message
                .as_ref()
                .filter(|m| m.folder == folder && m.id == id)
                .map(|m| m.subject.clone())
                .or_else(|| {
                    self.metas
                        .iter()
                        .find(|m| m.folder.as_ref() == folder.as_str() && m.id == id)
                        .map(|m| m.subject.clone())
                })
                .unwrap_or_default();
            self.confirm_delete_target = Some((folder, id, subject));
            self.confirm_delete = true;
            return;
        }
        let Some(id) = self.selected_id.clone() else {
            return;
        };
        if op.starts_with("tag:") || op == "untag-all" {
            self.apply_tag_op(&id, op);
            return;
        }
        let folder = self.selected_folder.clone();
        if op.starts_with("vip:") || op == "vip-remove" {
            self.apply_vip_op(&folder, &id, op);
            return;
        }
        self.act_on_target(&folder, &id, op);
    }

    fn act_on_target(&mut self, folder: &str, id: &str, op: &str) {
        let folder = folder.to_string();
        let id = id.to_string();
        let mut training: Option<(u32, u32)> = None;
        let result = match op {
            "delete" => self.store.delete_message(&folder, &id),
            "archive" => {
                let target = scoped_sibling(&folder, FOLDER_ARCHIVE);
                if !self.store.folder_exists(&target) {
                    let _ = self.store.create_folder(&target);
                }
                self.store.move_message(&folder, &id, &target)
            }
            "junk" => match self.store.mark_junk(&self.profile_dir, &folder, &id) {
                Ok(counts) => {
                    training = Some(counts);
                    Ok(())
                }
                Err(e) => Err(e),
            },
            "notjunk" => match self.store.mark_not_junk(&self.profile_dir, &folder, &id) {
                Ok(counts) => {
                    training = Some(counts);
                    Ok(())
                }
                Err(e) => Err(e),
            },
            "flag" => self
                .store
                .toggle_flags(&folder, &id, Flags::FLAGGED)
                .map(|_| ()),
            "read" => self
                .store
                .toggle_flags(&folder, &id, Flags::SEEN)
                .map(|_| ()),
            op if op.starts_with("move:") => {
                let dest = &op["move:".len()..];
                if dest.eq_ignore_ascii_case(&folder) {
                    Ok(())
                } else {
                    self.store.move_message(&folder, &id, dest)
                }
            }
            _ => Ok(()),
        };
        match result {
            Ok(()) => {
                self.push_requested = true;
                if op == "junk" || op == "notjunk" {
                    self.contacts_dirty = true;
                }
                let suffix = training
                    .map(|(ham, spam)| format!(" (training: {} ham / {} spam)", ham, spam))
                    .unwrap_or_default();
                let what = match op {
                    "read" => {
                        let unread_now = self
                            .metas
                            .iter()
                            .find(|m| m.id == id)
                            .is_some_and(|m| !m.is_unread());
                        if unread_now {
                            "Marked as unread"
                        } else {
                            "Marked as read"
                        }
                        .to_string()
                    }
                    "flag" => "Star toggled".to_string(),
                    op if op.starts_with("move:") => {
                        format!("Moved to {}", self.folder_display_name(&op["move:".len()..]))
                    }
                    op => format!("{}: message {}", op, &id[..id.len().min(12)]),
                };
                self.set_status(format!("{}{}", what, suffix));
                if op == "flag" || op == "read" {
                    let mask = if op == "flag" {
                        Flags::FLAGGED
                    } else {
                        Flags::SEEN
                    };
                    if let Some(m) = self.message.as_mut().filter(|m| m.id == id) {
                        m.flags.toggle(mask);
                    }
                    for meta in self.metas.iter_mut() {
                        if meta.id == id {
                            meta.flags.toggle(mask);
                        }
                    }
                    if op == "read" {
                        self.refresh_folders();
                    }
                } else {
                    // Keep selected_id so refresh_messages/apply_metas_inner
                    // can remember the removed row's position and select the
                    // next message below (or above at the bottom) instead of
                    // jumping back to the first message.
                    self.refresh_folders();
                    self.refresh_messages();
                }
            }
            Err(e) => self.set_status(format!("{} failed: {}", op, e)),
        }
    }

    fn default_account_id(&self) -> String {
        self.profile
            .accounts
            .first()
            .map(|a| a.id.clone())
            .unwrap_or_default()
    }

    /// Owning account of a stored (account-scoped) folder.
    fn account_for_folder(&self, folder: &str) -> Option<&Account> {
        let scope = account_scope_of(folder)?;
        self.profile
            .accounts
            .iter()
            .find(|a| account_scope(&a.id) == scope)
    }

    fn account_id_for_folder(&self, folder: &str) -> Option<String> {
        self.account_for_folder(folder).map(|a| a.id.clone())
    }

    /// Human label for the account that owns `folder` (name, else email;
    /// Thunderbird Local Folders for the synthetic local scope).
    fn account_label_for_folder(&self, folder: &str) -> String {
        if let Some(a) = self.account_for_folder(folder) {
            if a.name.is_empty() {
                a.email.clone()
            } else {
                a.name.clone()
            }
        } else if account_scope_of(folder) == Some(account_scope(LOCAL_FOLDERS_ACCOUNT_ID).as_str())
            || account_scope_of(folder).is_none()
        {
            "Local Folders".to_string()
        } else {
            "Account".to_string()
        }
    }

    /// Account used for New message: the account of the selected folder.
    fn selected_account_id(&self) -> String {
        self.account_id_for_folder(&self.selected_folder)
            .unwrap_or_else(|| self.default_account_id())
    }

    /// Label for a folder in menus that span accounts.
    fn folder_display_name(&self, folder: &str) -> String {
        let rel = folder_ui_name(folder);
        if account_scope_of(folder).is_some() {
            format!("{} / {}", self.account_label_for_folder(folder), rel)
        } else {
            rel
        }
    }

    fn compose_new(&mut self) {
        if self.profile.accounts.is_empty() {
            self.open_add_account();
            self.set_status("Add an account first");
            return;
        }
        self.compose = Some(ComposeState::new(self.selected_account_id()));
    }

    /// Fetch the open message's remote images in the background, then
    /// rebuild its body with them inlined.
    fn load_remote_images(&mut self, cx: &mut Context<Self>) {
        let (Some(msg), Some(cache)) = (self.message.as_ref(), self.reading_cache.as_ref()) else {
            return;
        };
        if cache.folder != msg.folder || cache.id != msg.id || cache.remote_urls.is_empty() {
            return;
        }
        if self
            .remote
            .as_ref()
            .is_some_and(|r| r.folder == msg.folder && r.id == msg.id && r.loading)
        {
            return;
        }
        let urls: Vec<String> = cache.remote_urls.as_ref().clone();
        let (folder, id) = (msg.folder.clone(), msg.id.clone());
        let (cached, misses) = remote_images::split_memory_cached(&urls);
        let all_cached = misses.is_empty();
        self.remote = Some(RemoteImagesState {
            folder: folder.clone(),
            id: id.clone(),
            total: urls.len(),
            loading: !all_cached,
            images: cached,
            failed: 0,
        });
        if !self.remote.as_ref().is_none_or(|r| r.images.is_empty()) {
            self.reading_cache = None;
            cx.notify();
        }
        if all_cached {
            return;
        }
        let disk_dir = remote_images::cache_dir(&self.profile_dir);
        let (tx, rx) = channel();
        thread::spawn(move || {
            remote_images::fetch_streaming(misses, Some(disk_dir), tx);
        });
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let done = this
                .update(cx, |app, cx| {
                    let mut got_image = false;
                    let mut got_fail = false;
                    let mut finished = false;
                    loop {
                        match rx.try_recv() {
                            Ok(remote_images::FetchEvent::Loaded { url, ctype, data }) => {
                                if let Some(state) = app
                                    .remote
                                    .as_mut()
                                    .filter(|r| r.folder == folder && r.id == id)
                                {
                                    state.images.insert(url, (ctype, data));
                                    got_image = true;
                                }
                            }
                            Ok(remote_images::FetchEvent::Failed) => {
                                if let Some(state) = app
                                    .remote
                                    .as_mut()
                                    .filter(|r| r.folder == folder && r.id == id)
                                {
                                    state.failed += 1;
                                    got_fail = true;
                                }
                            }
                            Ok(remote_images::FetchEvent::Done) => {
                                finished = true;
                                break;
                            }
                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                finished = true;
                                break;
                            }
                        }
                    }
                    if finished {
                        if let Some(state) = app
                            .remote
                            .as_mut()
                            .filter(|r| r.folder == folder && r.id == id)
                        {
                            let settled = state.images.len() + state.failed;
                            if settled < state.total {
                                state.failed += state.total - settled;
                            }
                            state.loading = false;
                        }
                    }
                    let still_same = app
                        .remote
                        .as_ref()
                        .is_some_and(|r| r.folder == folder && r.id == id);
                    if still_same && (got_image || got_fail || finished) {
                        if got_image
                            && app
                                .reading_cache
                                .as_ref()
                                .is_some_and(|c| c.folder == folder && c.id == id)
                        {
                            app.reading_cache = None;
                        }
                        cx.notify();
                    }
                    finished || !still_same
                })
                .unwrap_or(true);
            if done {
                break;
            }
        })
        .detach();
    }

    /// Automatically kick off remote image downloads when configured to
    /// always load, at most once per opened message.
    fn maybe_auto_load_remote_images(&mut self, cx: &mut Context<Self>) {
        if !self.settings.auto_load_remote_images {
            return;
        }
        let should_load = match (self.message.as_ref(), self.reading_cache.as_ref()) {
            (Some(msg), Some(cache)) => {
                cache.folder == msg.folder
                    && cache.id == msg.id
                    && !cache.remote_urls.is_empty()
                    && !self
                        .remote
                        .as_ref()
                        .is_some_and(|r| r.folder == msg.folder && r.id == msg.id)
            }
            _ => false,
        };
        if should_load {
            self.load_remote_images(cx);
        }
    }

    /// Privacy notice above an HTML body with blocked remote images, with
    /// the button that loads them; progress / partial-failure note after.
    fn remote_images_banner(
        &self,
        msg: &Message,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let total = self.reading_cache.as_ref()?.remote_urls.len();
        if total == 0 {
            return None;
        }
        let state = self
            .remote
            .as_ref()
            .filter(|r| r.folder == msg.folder && r.id == msg.id);
        let (icon, text, button): (KitIcon, String, Option<bool>) = match state {
            None if self.settings.auto_load_remote_images => return None,
            None => (
                KitIcon::ShieldCheck,
                "Remote images are blocked to protect your privacy.".to_string(),
                Some(true),
            ),
            Some(r) if r.loading => {
                let done = r.images.len() + r.failed;
                let msg = if done > 0 && r.total > 1 {
                    format!("Loading {done} of {} remote images…", r.total)
                } else {
                    format!(
                        "Loading {} remote image{}…",
                        r.total,
                        if r.total == 1 { "" } else { "s" }
                    )
                };
                (KitIcon::Image, msg, Some(false))
            }
            Some(r) if r.failed > 0 => (
                KitIcon::ImageOff,
                format!(
                    "{} of {} remote images could not be loaded.",
                    r.failed, r.total
                ),
                None,
            ),
            Some(_) => return None,
        };
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .mb(px(14.0))
            .px(px(12.0))
            .py(px(8.0))
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.soft)
            .child(Icon::new(icon).text_color(p.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(p.muted)
                    .child(text),
            );
        if let Some(enabled) = button {
            row = row.child(Self::action_button(
                "load-remote-images",
                KitIcon::Image,
                "Load remote images",
                BtnStyle::Normal,
                enabled,
                cx,
                |app, cx| app.load_remote_images(cx),
            ));
        }
        Some(row.into_any_element())
    }

    /// New message from a clicked `mailto:` link (`addr?subject=..&body=..`).
    fn compose_mailto(&mut self, spec: &str) {
        self.compose_new();
        let Some(c) = self.compose.as_mut() else {
            return;
        };
        let (addr, query) = spec.split_once('?').unwrap_or((spec, ""));
        c.to = percent_decode(addr);
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k.to_ascii_lowercase().as_str() {
                "subject" => c.subject = percent_decode(v),
                "body" => c.body = percent_decode(v),
                "cc" => c.cc = percent_decode(v),
                _ => {}
            }
        }
    }

    fn compose_reply(&mut self, all: bool) {
        let Some(msg) = self.message.as_ref() else {
            return;
        };
        let account_id = self
            .account_id_for_folder(&msg.folder)
            .unwrap_or_else(|| self.default_account_id());
        let state = reply_state(account_id, msg, all);
        self.compose = Some(state);
    }

    fn compose_forward(&mut self) {
        let Some(msg) = self.message.as_ref() else {
            return;
        };
        let account_id = self
            .account_id_for_folder(&msg.folder)
            .unwrap_or_else(|| self.default_account_id());
        let state = forward_state(account_id, msg);
        self.compose = Some(state);
    }

    /// Returns true when a pending job (or a background search) finished
    /// this call.
    fn poll_pending(&mut self, cx: &mut Context<Self>) -> bool {
        // Live account health results (Settings › Accounts): one message
        // per finished account, drained every tick.
        let mut health_hit = false;
        while let Ok((id, health)) = self.health_rx.try_recv() {
            self.account_health
                .insert(id, AccountHealthState::Done(health));
            health_hit = true;
        }
        // Outgoing delivery (compose Send) is independent of background
        // sync jobs: drain it even while a sync is running.
        if let Some(rx) = &self.send_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.send_rx = None;
                    let snap = self.compose_send_snapshot.take();
                    if let Some(rest) = res.text.strip_prefix("OK:") {
                        self.set_status(rest.trim().to_string());
                        let still_same = match (&self.compose, &snap) {
                            (Some(c), Some(s)) => compose_fingerprint(c) == *s,
                            _ => false,
                        };
                        if still_same {
                            self.compose = None;
                        }
                        self.profile = Profile::load(&self.profile_dir);
                        self.refresh_folders();
                        self.refresh_messages();
                    } else {
                        let err = res
                            .text
                            .strip_prefix("ERR:")
                            .unwrap_or(&res.text)
                            .trim()
                            .to_string();
                        self.set_status(format!("Failed: {err}"));
                        if let Some(c) = &mut self.compose {
                            c.error = err;
                        }
                    }
                    return true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.send_rx = None;
                    self.compose_send_snapshot = None;
                    let err = "Send failed: delivery worker stopped unexpectedly".to_string();
                    self.set_status(format!("Failed: {err}"));
                    if let Some(c) = &mut self.compose {
                        c.error = err;
                    }
                    return true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // Contacts harvested from mail (background): merge into the
        // address book and persist.
        if let Some(rx) = &self.contacts_rx {
            match rx.try_recv() {
                Ok(contacts) => {
                    self.contacts_rx = None;
                    let (added, updated) = self.address_book.merge_email_contacts(contacts);
                    if added > 0 || updated > 0 {
                        let _ = self.address_book.save(&self.profile_dir);
                        self.set_status(format!(
                            "Contatos atualizados a partir dos e-mails (+{added})"
                        ));
                    }
                    return true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.contacts_rx = None;
                    return true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // IMAP IDLE push: drain watcher events. Active/inactive sessions
        // relax or restore the periodic sync timer; updates sync only the
        // account that received new mail (queueing if a sync is running).
        let mut pushed: Vec<String> = Vec::new();
        let mut idle_events: Vec<bya_app::sync::IdleEvent> = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.idle_rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => idle_events.push(ev),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        let mut idle_active_changed = false;
        for ev in idle_events {
            match ev {
                bya_app::sync::IdleEvent::Update(acct_id) => {
                    if !pushed.contains(&acct_id) {
                        pushed.push(acct_id);
                    }
                }
                bya_app::sync::IdleEvent::Active(id) => {
                    if self.idle_active_accounts.insert(id) {
                        idle_active_changed = true;
                    }
                }
                bya_app::sync::IdleEvent::Inactive(id) => {
                    if self.idle_active_accounts.remove(&id) {
                        idle_active_changed = true;
                    }
                }
            }
        }
        if disconnected {
            self.idle_rx = None;
            self.idle_stop = None;
            if !self.idle_active_accounts.is_empty() {
                self.idle_active_accounts.clear();
                idle_active_changed = true;
            }
        }
        if idle_active_changed {
            self.restart_sync_timer(cx);
        }
        if !pushed.is_empty() {
            if self.pending.is_some() {
                for id in pushed {
                    if !self.pending_idle_accounts.contains(&id) {
                        self.pending_idle_accounts.push(id);
                    }
                }
            } else {
                self.start_sync_accounts(cx, true, Some(pushed));
                return true;
            }
        }
        // Thunderbird local-mail import progress/result (first run).
        let mut tb_event = None;
        if let Some(rx) = &self.tb_import_rx {
            match rx.try_recv() {
                Ok(ev) => tb_event = Some(ev),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.tb_import_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(ev) = tb_event {
            match ev {
                TbImportEvent::Progress(p) => {
                    self.set_status(format!(
                        "Importing from Thunderbird: {} ({}/{})…",
                        p.folder, p.index, p.total
                    ));
                }
                TbImportEvent::Done(res) => {
                    self.tb_import_rx = None;
                    match res {
                        Ok(s) => {
                            self.refresh_folders();
                            self.refresh_messages();
                            self.set_status(format!(
                                "Imported {} message(s) from Thunderbird ({} folder(s))",
                                s.messages,
                                s.folders.len()
                            ));
                        }
                        Err(e) => self.set_status(format!("Thunderbird import failed: {}", e)),
                    }
                }
            }
            return true;
        }
        // Deferred startup load lands here (folders/calendars always apply;
        // metas only if the user hasn't navigated/searched meanwhile).
        let mut startup_hit = None;
        let mut startup_disconnected = false;
        // Hold the startup data until the first frame has rendered,
        // so its presentation is not delayed/repainted by the apply.
        let startup_held = !self.first_frame_rendered;
        if !startup_held {
            if let Some(rx) = &self.startup_rx {
                match rx.try_recv() {
                    Ok(v) => startup_hit = Some(v),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        startup_disconnected = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
        }
        if startup_disconnected {
            self.startup_rx = None;
            if self.status == "Loading…" {
                self.set_status("Failed: startup load stopped unexpectedly");
            }
            return true;
        }
        if let Some(data) = startup_hit {
            self.startup_rx = None;
            let folder_ok = data.folder == self.selected_folder && self.search.trim().is_empty();
            let metas = data.metas;
            self.folders = data.folders;
            self.calendars = data.calendars;
            if !self
                .calendars
                .iter()
                .any(|c| c.id == self.selected_calendar)
            {
                self.selected_calendar = self
                    .calendars
                    .first()
                    .map(|c| c.id.clone())
                    .unwrap_or_else(|| "calendar".into());
            }
            if folder_ok {
                self.apply_metas_deferred(metas, cx);
            } else if !self.folders.iter().any(|f| f.name == self.selected_folder) {
                if let Some(f) = self.folders.first() {
                    self.selected_folder = f.name.clone();
                }
                self.refresh_messages();
            }
            if self.status == "Loading…" {
                self.set_status("Ready");
            }
            return true;
        }
        // Background search results land here off the UI thread's back.
        let mut search_hit = None;
        let mut search_disconnected = false;
        if let Some(rx) = &self.search_rx {
            match rx.try_recv() {
                Ok(v) => search_hit = Some(v),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    search_disconnected = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if search_disconnected {
            self.search_rx = None;
            return true;
        }
        if let Some((gen, metas)) = search_hit {
            self.search_rx = None;
            if gen == self.search_gen {
                self.apply_metas_deferred(metas, cx);
            }
            return true;
        }
        // Background first-message load lands here; stale results
        // (selection moved on meanwhile) are discarded.
        let mut msg_hit = None;
        if let Some(rx) = &self.message_rx {
            match rx.try_recv() {
                Ok(v) => msg_hit = Some(v),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.message_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((folder, id, res)) = msg_hit {
            self.message_rx = None;
            if folder == self.selected_folder && self.selected_id.as_deref() == Some(id.as_str()) {
                match res {
                    Ok(m) => {
                        if self
                            .remote
                            .as_ref()
                            .is_some_and(|r| r.folder != m.folder || r.id != m.id)
                        {
                            self.remote = None;
                        }
                        self.message = Some(m);
                        self.reading_cache = None;
                        self.show_html_source = self.settings.show_html_default;
                    }
                    Err(e) => {
                        self.set_status(format!("Cannot read message: {}", e));
                        self.message = None;
                    }
                }
            }
            return true;
        }
        let mut progress_hit = false;
        let mut progress_disconnected = false;
        if let Some(rx) = &self.sync_progress_rx {
            loop {
                match rx.try_recv() {
                    Ok(SyncProgress::Started {
                        account_id,
                        name,
                        index,
                        total,
                    }) => {
                        self.syncing_accounts.clear();
                        self.syncing_accounts.push((account_id.clone(), name));
                        self.sync_queue.retain(|(id, _)| id != &account_id);
                        self.sync_progress = Some((index, total));
                        progress_hit = true;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        progress_disconnected = true;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        if progress_disconnected {
            self.sync_progress_rx = None;
        }
        let Some(rx) = &self.pending else {
            return health_hit || progress_hit;
        };
        match rx.try_recv() {
            Ok(res) => {
                self.pending = None;
                let was_sync = self.pending_label == "Get Messages…";
                self.pending_label.clear();
                self.clear_sync_progress();
                let quiet = std::mem::take(&mut self.pending_quiet);
                if self.push_after_pending {
                    self.push_after_pending = false;
                    self.push_requested = true;
                }
                if let Some(rest) = res.text.strip_prefix("OK:") {
                    self.account_signin_finished(Ok(()));
                    if was_sync {
                        self.last_sync_at = Some(now_ts());
                    }
                    if !quiet || !res.new_mail.is_empty() {
                        self.set_status(rest.trim().to_string());
                    }
                    self.profile = Profile::load(&self.profile_dir);
                    self.refresh_folders();
                    self.refresh_messages();
                    if was_sync {
                        self.spawn_contacts_harvest();
                    }

                } else {
                    let err = res
                        .text
                        .strip_prefix("ERR:")
                        .unwrap_or(&res.text)
                        .trim()
                        .to_string();
                    self.set_status(format!("Failed: {}", err));
                    self.account_signin_finished(Err(err.clone()));
                    // A sync failing on a later account has already
                    // stored (and filtered) the earlier accounts' mail.
                    self.refresh_folders();
                    self.refresh_messages();
                }
                // Update per-account sync errors for sidebar warning badges.
                for id in &res.synced_accounts {
                    self.sync_errors.remove(id);
                }
                for (id, err) in res.sync_errors {
                    self.sync_errors.insert(id, err);
                }
                // Record newly arrived unread mail for Thunderbird-style
                // blue/dot highlights across manual AND background syncs.
                for (folder, ids) in res.new_unread {
                    let entry = self.new_unread.entry(folder.clone()).or_default();
                    for id in ids {
                        entry.insert(id);
                    }
                    if folder == self.selected_folder && !entry.is_empty() {
                        self.viewed_new_folder = Some(folder);
                    }
                }
                // Background sync that found new mail: desktop
                // notification (Thunderbird's biff notification).
                if res.notify
                    && self.settings.desktop_notifications_enabled
                    && !res.new_mail.is_empty()
                {
                    let (title, body) = new_mail_notification(&res.new_mail);
                    post_new_mail_notification(&title, &body);
                }
                // Run any targeted IMAP IDLE pushes queued during this sync.
                if self.pending.is_none() && !self.pending_idle_accounts.is_empty() {
                    let queued = std::mem::take(&mut self.pending_idle_accounts);
                    self.start_sync_accounts(cx, true, Some(queued));
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                let label = std::mem::take(&mut self.pending_label);
                let was_signin = self.account_signin_active;
                self.pending_quiet = false;
                self.clear_sync_progress();
                if self.push_after_pending {
                    self.push_after_pending = false;
                    self.push_requested = true;
                }
                let err_msg = if label.is_empty() {
                    "operation stopped unexpectedly".to_string()
                } else {
                    format!("{} stopped unexpectedly", label.trim_end_matches('…'))
                };
                self.set_status(format!("Failed: {err_msg}"));
                if was_signin {
                    self.account_signin_finished(Err(err_msg));
                }
                if !self.pending_idle_accounts.is_empty() {
                    let queued = std::mem::take(&mut self.pending_idle_accounts);
                    self.start_sync_accounts(cx, true, Some(queued));
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => health_hit || progress_hit,
        }
    }

    fn clear_sync_progress(&mut self) {
        self.sync_progress_rx = None;
        self.syncing_accounts.clear();
        self.sync_queue.clear();
        self.sync_progress = None;
    }

    /// Poll the background-thread channels until the pending jobs
    /// finish. No re-render per tick: notify only on completion.
    /// Ticks every 16 ms while a one-shot job (startup load, search,
    /// sync/send) is outstanding so results land on the next frame,
    /// then relaxes to 200 ms for the long-lived IMAP IDLE watcher.
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        if self.poll_active {
            return;
        }
        self.poll_active = true;
        cx.spawn(async move |this, cx| {
            let mut wait = Duration::from_millis(16);
            loop {
                cx.background_executor().timer(wait).await;
                let (done, fast) = this
                    .update(cx, |app, cx| {
                        if app.poll_pending(cx) {
                            cx.notify();
                        }
                        let health_checking = app
                            .account_health
                            .values()
                            .any(|s| matches!(s, AccountHealthState::Checking));
                        let done = app.pending.is_none()
                            && app.send_rx.is_none()
                            && app.contacts_rx.is_none()
                            && app.search_rx.is_none()
                            && app.startup_rx.is_none()
                            && app.tb_import_rx.is_none()
                            && app.idle_rx.is_none()
                            && app.message_rx.is_none()
                            && !health_checking;
                        if done {
                            app.poll_active = false;
                        }
                        let fast = app.pending.is_some()
                            || app.send_rx.is_some()
                            || app.contacts_rx.is_some()
                            || app.search_rx.is_some()
                            || app.startup_rx.is_some()
                            || app.tb_import_rx.is_some()
                            || app.message_rx.is_some()
                            || health_checking;
                        (done, fast)
                    })
                    .unwrap_or((true, false));
                if done {
                    break;
                }
                wait = if fast {
                    Duration::from_millis(16)
                } else {
                    Duration::from_millis(200)
                };
            }
        })
        .detach();
    }

    /// Sync all accounts. `notify` raises a desktop notification for
    /// new mail when the sync finishes — background syncs (startup,
    /// IDLE push, interval timer) set it; the manual button does not.
    fn start_sync(&mut self, cx: &mut Context<Self>, notify: bool) {
        self.start_sync_accounts(cx, notify, None);
    }

    fn start_sync_accounts(
        &mut self,
        cx: &mut Context<Self>,
        notify: bool,
        account_ids: Option<Vec<String>>,
    ) {
        self.start_sync_inner_for(cx, notify, false, account_ids);
    }

    /// Push local changes (journaled moves/deletes, flag changes) to
    /// the server soon after they are made, like Thunderbird's online
    /// IMAP operations: debounced 2 s so a burst of deletes or reads
    /// goes up in one quiet background sync. No-op without IMAP.
    fn schedule_push(&mut self, cx: &mut Context<Self>) {
        if !self.profile.accounts.iter().any(|a| a.imap.is_some()) {
            return;
        }
        self.push_gen += 1;
        let gen = self.push_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |app, cx| {
                if app.push_gen != gen {
                    return;
                }
                if app.pending.is_some() {
                    app.push_after_pending = true;
                } else {
                    app.start_sync_inner(cx, false, true);
                }
            });
        })
        .detach();
    }

    fn start_sync_inner(&mut self, cx: &mut Context<Self>, notify: bool, quiet: bool) {
        self.start_sync_inner_for(cx, notify, quiet, None);
    }

    fn start_sync_inner_for(
        &mut self,
        cx: &mut Context<Self>,
        notify: bool,
        quiet: bool,
        account_ids: Option<Vec<String>>,
    ) {
        if self.pending.is_some() {
            return;
        }
        if quiet && self.profile.accounts.is_empty() {
            return;
        }
        if self.profile.accounts.is_empty() {
            self.open_add_account();
            self.set_status("No accounts yet. Add one to get messages.");
            return;
        }
        let accounts: Vec<Account> = match account_ids {
            Some(ids) => self
                .profile
                .accounts
                .iter()
                .filter(|a| ids.iter().any(|id| id == &a.id))
                .cloned()
                .collect(),
            None => self.profile.accounts.clone(),
        };
        if accounts.is_empty() {
            return;
        }
        let (tx, rx) = channel::<PendingResult>();
        let (prog_tx, prog_rx) = channel::<SyncProgress>();
        let initial_queue: Vec<(String, String)> = accounts
            .iter()
            .map(|a| (a.id.clone(), account_display_label(a)))
            .collect();
        let dir = self.profile_dir.clone();
        let store = self.store.clone();
        thread::spawn(move || {
            let opts = SyncOptions {
                calendar: CalendarSync::OAuthAccounts,
                ..SyncOptions::default()
            };
            let account_count = accounts.len();
            let synced_accounts: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
            let display_names: HashMap<String, String> = accounts
                .iter()
                .map(|a| (a.id.clone(), account_display_label(a)))
                .collect();
            let mut parts: Vec<String> = Vec::new();
            let mut new_unread_map: HashMap<String, Vec<String>> = HashMap::new();
            let mut new_by_account: HashMap<String, usize> = HashMap::new();
            let mut new_account_order: Vec<String> = Vec::new();
            let mut sync_errors: Vec<(String, String)> = Vec::new();
            let result = bya_app::sync::sync_accounts(
                &store,
                &dir,
                &accounts,
                &opts,
                &mut |ev| match ev {
                    SyncEvent::AccountStarted {
                        account,
                        index,
                        total,
                    } => {
                        let name = display_names
                            .get(account)
                            .cloned()
                            .unwrap_or_else(|| account.clone());
                        let _ = prog_tx.send(SyncProgress::Started {
                            account_id: account.clone(),
                            name,
                            index: *index,
                            total: *total,
                        });
                    }
                    SyncEvent::Mail { .. } | SyncEvent::Calendar { .. } => {
                        parts.push(ev.to_string());
                    }
                    SyncEvent::NewUnread {
                        account,
                        folder,
                        message_ids,
                    } => {
                        if !message_ids.is_empty() {
                            new_unread_map
                                .entry(folder.clone())
                                .or_default()
                                .extend(message_ids.iter().cloned());
                            if !new_by_account.contains_key(account) {
                                new_account_order.push(account.clone());
                            }
                            *new_by_account.entry(account.clone()).or_insert(0) +=
                                message_ids.len();
                        }
                    }
                    SyncEvent::Error { account, error } => {
                        sync_errors.push((account.clone(), error.clone()));
                    }
                },
            );
            let new_mail: Vec<(String, usize)> = new_account_order
                .into_iter()
                .filter_map(|id| {
                    let n = new_by_account.get(&id).copied().unwrap_or(0);
                    let label = display_names.get(&id).cloned().unwrap_or(id);
                    (n > 0).then_some((label, n))
                })
                .collect();
            let total_new: usize = new_mail.iter().map(|(_, n)| *n).sum();
            let new_unread: Vec<(String, Vec<String>)> = new_unread_map.into_iter().collect();
            let text = if account_count > 3 {
                let err_count = sync_errors.len();
                let ok_count = account_count.saturating_sub(err_count);
                if err_count > 0 {
                    if total_new > 0 {
                        format!(
                            "ERR: {ok_count}/{account_count} synced ({err_count} failed) · {total_new} new"
                        )
                    } else {
                        format!("ERR: {ok_count}/{account_count} synced ({err_count} failed)")
                    }
                } else if total_new > 0 {
                    let acct_n = new_mail.len();
                    format!(
                        "OK: {account_count} accounts synced · {total_new} new in {acct_n} account{}",
                        if acct_n == 1 { "" } else { "s" }
                    )
                } else {
                    format!("OK: {account_count} accounts synced · up to date")
                }
            } else {
                sync_status_text(result.map(|_| ()).map_err(|e| e.to_string()), &parts)
            };
            let _ = tx.send(PendingResult {
                text,
                new_mail,
                new_unread,
                sync_errors,
                synced_accounts,
                notify,
            });
        });
        self.pending = Some(rx);
        self.sync_progress_rx = Some(prog_rx);
        self.syncing_accounts.clear();
        self.sync_queue = initial_queue;
        self.sync_progress = None;
        self.pending_quiet = quiet;
        self.pending_label = "Get Messages…".to_string();
        if !quiet {
            self.set_status("Syncing…");
        }
        self.start_poll(cx);
    }

    fn compose_action(&mut self, action: ComposeAction, cx: &mut Context<Self>) {
        let Some(account_id) = self.compose.as_ref().map(|s| s.account_id.clone()) else {
            return;
        };
        let Some(account) = self
            .profile
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .cloned()
            .or_else(|| self.profile.accounts.first().cloned())
        else {
            self.open_add_account();
            return;
        };
        // Build (resolving attachment bytes) under an immutable borrow;
        // errors are written back after the borrow ends.
        let built = {
            let state = self.compose.as_ref().expect("compose checked above");
            if state.recipients().0.is_empty() {
                Err("Enter at least one recipient in To:".to_string())
            } else {
                state.to_message(&account, &self.store)
            }
        };
        let msg = match built {
            Ok(m) => m,
            Err(e) => {
                if let Some(c) = &mut self.compose {
                    c.error = e;
                }
                return;
            }
        };
        let raw = bya_mime::build_message(&msg);
        match action {
            ComposeAction::Draft => match bya_app::send::save_draft(
                &self.store,
                &self.profile_dir,
                Some(&account),
                &raw,
            ) {
                Ok(_) => {
                    self.set_status("Draft saved");
                    self.compose = None;
                    self.refresh_folders();
                }
                Err(e) => {
                    if let Some(c) = &mut self.compose {
                        c.error = format!("Save draft failed: {}", e);
                    }
                }
            },
            ComposeAction::Later => match bya_app::send::queue_outbox(&self.store, Some(&account), &raw) {
                Ok(_) => {
                    self.set_status("Queued in Outbox (Send Later)");
                    self.compose = None;
                    self.refresh_folders();
                }
                Err(e) => {
                    if let Some(c) = &mut self.compose {
                        c.error = format!("Queue failed: {}", e);
                    }
                }
            },
            ComposeAction::Send => {
                if account.smtp.is_none() {
                    let e = "Account has no SMTP server configured. Add one in Settings › Accounts, or save a draft.".to_string();
                    self.set_status(format!("Send failed: {e}"));
                    if let Some(c) = &mut self.compose {
                        c.error = e;
                    }
                    return;
                }
                // A delivery worker is already running for this draft.
                if self.send_rx.is_some() {
                    return;
                }
                let store = self.store.clone();
                let profile_dir = self.profile_dir.clone();
                let reply_source = self.compose.as_ref().and_then(|c| c.reply_source.clone());
                let (tx, rx) = channel::<PendingResult>();
                thread::spawn(move || {
                    let text = match bya_app::send::send_message(
                        &store,
                        &profile_dir,
                        &account,
                        &msg,
                        &raw,
                    ) {
                        Ok(sent) => {
                            if let Some((folder, id)) = &reply_source {
                                let _ = store.add_flags(folder, id, Flags::ANSWERED);
                            }
                            format!("OK: Sent — {}", sent.server_reply)
                        }
                        Err(e) => format!("ERR: {}", e),
                    };
                    let _ = tx.send(PendingResult {
                        text,
                        new_mail: Vec::new(),
                        new_unread: Vec::new(),
                        sync_errors: Vec::new(),
                        synced_accounts: Vec::new(),
                        notify: false,
                    });
                });
                self.compose_send_snapshot = self.compose.as_ref().map(compose_fingerprint);
                self.send_rx = Some(rx);
                if let Some(c) = &mut self.compose {
                    c.error.clear();
                }
                self.start_poll(cx);
                cx.notify();
            }
        }
    }

    /// File › Import Mailboxes…: pick one or more mbox files (or a
    /// Thunderbird profile's extension-less mailbox files) and import
    /// each into the folder its name implies: `Sent` → Sent,
    /// `Work.sbd/Projects` → Work/Projects. Starts in Thunderbird's
    /// profile directory when there is one.
    fn import_mailboxes(&mut self) {
        let mut dialog = rfd::FileDialog::new().set_title("Import Mailboxes");
        if let Some(tb) = thunderbird_profiles_dir().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(tb);
        }
        let Some(paths) = dialog.pick_files() else {
            return;
        };
        let (mut messages, mut folders, mut failed) = (0usize, Vec::new(), Vec::new());
        let account_id = (!self.profile.accounts.is_empty()).then(|| self.selected_account_id());
        for path in paths {
            let Some(raw_folder) = mailbox_folder_for(&path) else {
                continue;
            };
            let folder = match &account_id {
                Some(id) => scoped_folder(id, &raw_folder),
                None => raw_folder,
            };
            match std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| {
                    self.store
                        .import_mbox(&folder, &b)
                        .map_err(|e| e.to_string())
                }) {
                Ok(n) => {
                    messages += n;
                    if !folders.contains(&folder) {
                        folders.push(folder);
                    }
                }
                Err(e) => failed.push(format!("{folder}: {e}")),
            }
        }
        let mut status = match folders.as_slice() {
            [] => "Nothing imported".to_string(),
            [one] => format!("Imported {messages} messages into {one}"),
            many => format!("Imported {messages} messages into {} folders", many.len()),
        };
        if !failed.is_empty() {
            status = format!("{status}. Couldn’t import {}", failed.join("; "));
        }
        self.set_status(status);
        self.refresh_folders();
        if let Some(first) = folders.first().cloned() {
            self.select_folder(&first);
        }
    }

    /// File › Export Mailbox… for `folder` (the selected one from the
    /// menu, the right-clicked one from a folder's context menu).
    fn export_folder(&mut self, folder: &str) {
        let folder = folder.to_string();
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name(format!("{}.mbox", folder.replace('/', "-")))
            .save_file()
        {
            match self.store.export_mbox(&folder) {
                Ok(bytes) => match std::fs::write(&path, &bytes) {
                    Ok(()) => self.set_status(format!("Exported {} to {}", folder, path.display())),
                    Err(e) => self.set_status(format!("Export failed: {}", e)),
                },
                Err(e) => self.set_status(format!("Export failed: {}", e)),
            }
        }
    }

    fn folder_unread(&self, folder: &str) -> usize {
        self.folders
            .iter()
            .find(|f| f.name == folder)
            .map_or(0, |f| f.unread)
    }

    /// Mailbox › Mark All as Read for the selected folder. Flags change
    /// locally and reach the server through the normal flag push.
    fn mark_all_read(&mut self) {
        let folder = self.selected_folder.clone();
        let unread: Vec<String> = self
            .store
            .list_messages(&folder)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.is_unread())
            .map(|m| m.id)
            .collect();
        let mut done = 0usize;
        for id in &unread {
            if self.store.add_flags(&folder, id, Flags::SEEN).is_ok() {
                done += 1;
            }
        }
        for m in self.metas.iter_mut().filter(|m| m.is_unread()) {
            m.flags.insert(Flags::SEEN);
        }
        if let Some(m) = self.message.as_mut() {
            m.flags.insert(Flags::SEEN);
        }
        self.new_unread.remove(&folder);
        if self.viewed_new_folder.as_deref() == Some(folder.as_str()) {
            self.viewed_new_folder = None;
        }
        if done > 0 {
            self.push_requested = true;
        }
        self.refresh_folders();
        self.set_status(format!(
            "Marked {done} message{} in {folder} as read",
            if done == 1 { "" } else { "s" }
        ));
    }

    /// Special folders hold app state (Inbox, Sent, Drafts…), so they
    /// can't be deleted from the UI.
    fn can_delete_folder(name: &str) -> bool {
        special_folder(name).is_none()
    }

    fn open_new_folder(&mut self) {
        self.new_folder_name.clear();
        self.show_new_folder = true;
        self.focus_request = Some(FieldId::NewFolderName);
    }

    fn create_folder_from_dialog(&mut self) {
        let raw = self.new_folder_name.trim().trim_matches('/').to_string();
        if raw.is_empty() {
            return;
        }
        let name = if account_scope_of(&raw).is_some() {
            raw
        } else if !self.profile.accounts.is_empty() {
            scoped_folder(&self.selected_account_id(), &raw)
        } else {
            raw
        };
        if self.store.folder_exists(&name) {
            self.set_status(format!("A folder named {name} already exists"));
            return;
        }
        match self.store.create_folder(&name) {
            Ok(()) => {
                // Journaled so the next sync creates it on the server too.
                self.store.record_folder_create(&name);
                self.push_requested = true;
                self.show_new_folder = false;
                self.blur_fields();
                self.refresh_folders();
                self.select_folder(&name);
                self.set_status(format!("Created {name}"));
            }
            Err(e) => self.set_status(format!("Couldn’t create {name}: {e}")),
        }
    }

    fn request_delete_folder(&mut self, name: &str) {
        if Self::can_delete_folder(name) {
            self.confirm_delete_folder = Some(name.to_string());
        }
    }

    fn delete_folder_confirmed(&mut self) {
        let Some(name) = self.confirm_delete_folder.take() else {
            return;
        };
        match self.store.delete_folder(&name) {
            Ok(()) => {
                self.push_requested = true;
                if self.selected_folder == name
                    || self.selected_folder.starts_with(&format!("{name}/"))
                {
                    let fallback = scoped_sibling(&name, FOLDER_INBOX);
                    self.select_folder(&fallback);
                }
                self.refresh_folders();
                self.set_status(format!("Deleted {name}"));
            }
            Err(e) => self.set_status(format!("Couldn’t delete {name}: {e}")),
        }
    }

    /// Save attachment `idx` of the open message, decoding its bytes
    /// from the store only now (the open message holds metadata only).
    fn save_attachment(&mut self, idx: usize) {
        let (name, folder, id, lazy, held) = {
            let Some(msg) = self.message.as_ref() else {
                return;
            };
            let Some(att) = msg.attachments.get(idx) else {
                return;
            };
            (
                att.filename
                    .clone()
                    .unwrap_or_else(|| "attachment".to_string()),
                msg.folder.clone(),
                msg.id.clone(),
                att.is_lazy(),
                att.data.clone(),
            )
        };
        if let Some(path) = rfd::FileDialog::new().set_file_name(&name).save_file() {
            let result = if lazy {
                match self.store.read_attachment(&folder, &id, idx) {
                    Ok(a) => std::fs::write(&path, &a.data).map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                }
            } else {
                std::fs::write(&path, &held).map_err(|e| e.to_string())
            };
            match result {
                Ok(()) => self.set_status(format!("Saved {}", path.display())),
                Err(e) => self.set_status(format!("Save failed: {}", e)),
            }
        }
    }

    fn start_oauth_signin(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        let f = &self.account_form;
        // Provider from the server hosts (Microsoft-hosted → Microsoft,
        // else Google). Blank fields fall back to the provider defaults:
        // client ID from GOOGLE_/MICROSOFT_OAUTH_CLIENT_ID env / .env (or
        // a built-in Microsoft ID); secret env GOOGLE_OAUTH_SECRET for
        // Google, none for Microsoft (public client).
        let provider = form_oauth_provider(f);
        let oauth = match bya_app::accounts::resolve_oauth_config(
            &self.profile_dir,
            provider,
            Some(f.oauth_client_id.clone()),
            Some(f.oauth_secret_env.clone()),
        ) {
            Ok(o) => o,
            Err(e) => {
                self.account_form.error = e.to_string();
                return;
            }
        };
        let client_id = oauth.client_id.clone();
        let email = f.email.trim().to_string();
        let user_or_email = |u: &str| {
            if u.trim().is_empty() {
                email.clone()
            } else {
                u.trim().to_string()
            }
        };
        let hint = email.clone();
        let mk = |host: &str, u: &str, sec: Security, def: u16| -> Option<ServerConfig> {
            server_from(host, u, sec, def, "").map(|mut c| {
                c.oauth = Some(oauth.clone());
                c
            })
        };
        let mut cfgs: Vec<ServerConfig> = Vec::new();
        use accounts_view::{default_port, Proto};
        let (in_host, in_user, in_sec, in_proto) = if f.incoming_pop3 {
            (&f.pop3_host, &f.pop3_user, f.pop3_sec, Proto::Pop3)
        } else {
            (&f.imap_host, &f.imap_user, f.imap_sec, Proto::Imap)
        };
        let in_port = default_port(in_proto, in_sec);
        if let Some(c) = mk(in_host, &user_or_email(in_user), in_sec, in_port) {
            cfgs.push(c);
        }
        let smtp_user = user_or_email(&f.smtp_user);
        let smtp_port = default_port(Proto::Smtp, f.smtp_sec);
        if let Some(c) = mk(&f.smtp_host, &smtp_user, f.smtp_sec, smtp_port) {
            cfgs.push(c);
        }
        if cfgs.is_empty() {
            self.account_form.error = "Enter the mail servers before signing in.".into();
            return;
        }
        let secret = match bya_proto::oauth::resolve_client_secret(&cfgs[0], &self.profile_dir)
        {
            Ok(s) => s,
            Err(e) => {
                self.account_form.error = e.to_string();
                return;
            }
        };
        let profile_dir = self.profile_dir.clone();
        let (tx, rx) = channel::<PendingResult>();
        thread::spawn(move || {
            let name = provider.label();
            let result = bya_proto::oauth::run_loopback_oauth(
                provider,
                &client_id,
                secret.as_deref(),
                Some(&hint),
                |_url| {},
            );
            let text = match result {
                Ok(outcome) => {
                    match bya_app::accounts::store_tokens(&profile_dir, &cfgs, &outcome) {
                        Ok(done) => format!("OK: {} sign-in complete ({})", name, done.join(", ")),
                        Err(e) => format!(
                            "ERR: {} sign-in succeeded but saving tokens failed: {}",
                            name, e
                        ),
                    }
                }
                Err(e) => format!("ERR: {} sign-in failed: {}", name, e),
            };
            let _ = tx.send(PendingResult {
                text,
                new_mail: Vec::new(),
                new_unread: Vec::new(),
                sync_errors: Vec::new(),
                synced_accounts: Vec::new(),
                notify: false,
            });
        });
        self.pending = Some(rx);
        self.pending_label = format!("{} sign-in…", provider.label());
        self.account_signin_active = true;
        self.account_signin_provider = provider;
        self.set_status("Waiting for browser sign-in (complete it in your browser)…");
        self.start_poll(cx);
    }

    /// One-click account: browser sign-in, then auto-create the account
    /// (email from the ID token, provider hosts; Gmail excludes
    /// \[Gmail\]/All Mail). Uses the client-ID field, else the provider
    /// default (GOOGLE_/MICROSOFT_OAUTH_CLIENT_ID env/.env, or a built-in
    /// Microsoft ID).
    fn start_oauth_oneclick(&mut self, provider: OAuthProvider, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        let f = &self.account_form;
        // The OAuth fields belong to whatever provider the form's servers
        // point at; only reuse them for that same provider.
        let use_fields = form_oauth_provider(f) == provider;
        let field = |v: &str| use_fields.then(|| v.to_string());
        let setup = bya_app::accounts::OAuthSetup {
            provider,
            client_id: field(&f.oauth_client_id),
            client_secret_env: field(&f.oauth_secret_env),
            email_fallback: Some(f.email.clone()),
            name: Some(f.name.clone()),
            include_all_mail: false,
        };
        let kind = match provider {
            OAuthProvider::Google => "Gmail",
            OAuthProvider::Microsoft => "Microsoft",
        };
        let signin = match bya_app::accounts::prepare_oauth_account(&self.profile_dir, setup) {
            Ok(s) => s,
            Err(e) => {
                self.account_form.error = e.to_string();
                return;
            }
        };
        let (tx, rx) = channel::<PendingResult>();
        thread::spawn(move || {
            let text = match signin.run(|_url| {}) {
                Ok(acc) => format!(
                    "OK: {} account {} added — press Get Messages to sync",
                    kind, acc.email
                ),
                Err(e) => format!("ERR: {} sign-in failed: {}", kind, e),
            };
            let _ = tx.send(PendingResult {
                text,
                new_mail: Vec::new(),
                new_unread: Vec::new(),
                sync_errors: Vec::new(),
                synced_accounts: Vec::new(),
                notify: false,
            });
        });
        self.pending = Some(rx);
        self.pending_label = format!("{} sign-in…", kind);
        self.set_status("Waiting for browser sign-in (complete it in your browser)…");
        self.start_poll(cx);
    }

    // ------------------------------------------------------------- fields
    fn field_text(&self, f: FieldId) -> &str {
        match f {
            FieldId::Search => &self.search,
            FieldId::AccountFilter => &self.account_filter,
            FieldId::ComposeTo => self.compose.as_ref().map(|c| c.to.as_str()).unwrap_or(""),
            FieldId::ComposeCc => self.compose.as_ref().map(|c| c.cc.as_str()).unwrap_or(""),
            FieldId::ComposeBcc => self.compose.as_ref().map(|c| c.bcc.as_str()).unwrap_or(""),
            FieldId::ComposeSubject => self
                .compose
                .as_ref()
                .map(|c| c.subject.as_str())
                .unwrap_or(""),
            FieldId::ComposeBody => self.compose.as_ref().map(|c| c.body.as_str()).unwrap_or(""),
            FieldId::AddrSearch => &self.addr_search,
            FieldId::ContactName => &self.contact_name,
            FieldId::ContactEmail => &self.contact_email,
            FieldId::ContactPhone => &self.contact_phone,
            FieldId::AcctName => &self.account_form.name,
            FieldId::AcctEmail => &self.account_form.email,
            FieldId::ImapHost => &self.account_form.imap_host,
            FieldId::ImapUser => &self.account_form.imap_user,
            FieldId::Pop3Host => &self.account_form.pop3_host,
            FieldId::Pop3User => &self.account_form.pop3_user,
            FieldId::SmtpHost => &self.account_form.smtp_host,
            FieldId::SmtpUser => &self.account_form.smtp_user,
            FieldId::PasswordEnv => &self.account_form.password_env,
            FieldId::OauthClientId => &self.account_form.oauth_client_id,
            FieldId::OauthSecretEnv => &self.account_form.oauth_secret_env,
            FieldId::ExcludeFolders => &self.account_form.exclude_folders,
            FieldId::AcctSignature => &self.account_form.signature,
            FieldId::AcctPassword => &self.account_form.password,
            FieldId::CalNewName => &self.cal_new_name,
            FieldId::NewFolderName => &self.new_folder_name,
            FieldId::CalTitle => &self.cal_form.title,
            FieldId::CalDate => &self.cal_form.date,
            FieldId::CalStart => &self.cal_form.start_time,
            FieldId::CalEnd => &self.cal_form.end_time,
            FieldId::CalLocation => &self.cal_form.location,
            FieldId::CalDesc => &self.cal_form.description,
            FieldId::FilterName
            | FieldId::FilterFolder
            | FieldId::FilterValue(_)
            | FieldId::FilterHeader(_) => self.filter_field_text(f),
            FieldId::TagName => &self.new_tag_name,
            FieldId::VipEmail => &self.new_vip_email,
        }
    }

    fn field_text_mut(&mut self, f: FieldId) -> &mut String {
        match f {
            FieldId::Search => &mut self.search,
            FieldId::AccountFilter => &mut self.account_filter,
            FieldId::ComposeTo => &mut self.compose.as_mut().expect("compose field").to,
            FieldId::ComposeCc => &mut self.compose.as_mut().expect("compose field").cc,
            FieldId::ComposeBcc => &mut self.compose.as_mut().expect("compose field").bcc,
            FieldId::ComposeSubject => &mut self.compose.as_mut().expect("compose field").subject,
            FieldId::ComposeBody => &mut self.compose.as_mut().expect("compose field").body,
            FieldId::AddrSearch => &mut self.addr_search,
            FieldId::ContactName => &mut self.contact_name,
            FieldId::ContactEmail => &mut self.contact_email,
            FieldId::ContactPhone => &mut self.contact_phone,
            FieldId::AcctName => &mut self.account_form.name,
            FieldId::AcctEmail => &mut self.account_form.email,
            FieldId::ImapHost => &mut self.account_form.imap_host,
            FieldId::ImapUser => &mut self.account_form.imap_user,
            FieldId::Pop3Host => &mut self.account_form.pop3_host,
            FieldId::Pop3User => &mut self.account_form.pop3_user,
            FieldId::SmtpHost => &mut self.account_form.smtp_host,
            FieldId::SmtpUser => &mut self.account_form.smtp_user,
            FieldId::PasswordEnv => &mut self.account_form.password_env,
            FieldId::OauthClientId => &mut self.account_form.oauth_client_id,
            FieldId::OauthSecretEnv => &mut self.account_form.oauth_secret_env,
            FieldId::ExcludeFolders => &mut self.account_form.exclude_folders,
            FieldId::AcctSignature => &mut self.account_form.signature,
            FieldId::AcctPassword => &mut self.account_form.password,
            FieldId::CalNewName => &mut self.cal_new_name,
            FieldId::NewFolderName => &mut self.new_folder_name,
            FieldId::CalTitle => &mut self.cal_form.title,
            FieldId::CalDate => &mut self.cal_form.date,
            FieldId::CalStart => &mut self.cal_form.start_time,
            FieldId::CalEnd => &mut self.cal_form.end_time,
            FieldId::CalLocation => &mut self.cal_form.location,
            FieldId::CalDesc => &mut self.cal_form.description,
            FieldId::FilterName
            | FieldId::FilterFolder
            | FieldId::FilterValue(_)
            | FieldId::FilterHeader(_) => self.filter_field_text_mut(f),
            FieldId::TagName => &mut self.new_tag_name,
            FieldId::VipEmail => &mut self.new_vip_email,
        }
    }

    /// Close compose without losing work: an untouched compose just
    /// closes; an edited one is saved to Drafts. If it cannot be saved
    /// (no recipient yet) it stays open and says how to proceed, so a
    /// stray Escape never throws away a written message. `Discard` is the
    /// explicit way to drop it.
    fn close_compose(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.compose.as_ref() else {
            return;
        };
        let edited = self
            .compose_baseline
            .as_ref()
            .is_some_and(|b| *b != compose_fingerprint(c));
        if !edited {
            self.compose = None;
            self.blur_fields();
            return;
        }
        self.compose_action(ComposeAction::Draft, cx);
        if let Some(c) = &mut self.compose {
            c.error =
                "Add a recipient to save this message as a draft, or choose Discard to delete it."
                    .to_string();
        } else {
            self.blur_fields();
        }
    }

    fn close_top_overlay(&mut self) {
        if self.compose.is_some() {
            self.compose = None;
            self.set_status("Compose discarded");
        } else if self.confirm_delete {
            self.confirm_delete = false;
            self.confirm_delete_target = None;
        } else if self.confirm_delete_folder.is_some() {
            self.confirm_delete_folder = None;
        } else if self.show_new_folder {
            self.show_new_folder = false;
        } else if self.show_accounts && self.accounts_back() {
            // Remove confirmation or Accounts sub-page: back one level.
        } else if self.show_accounts {
            self.show_accounts = false;
        } else if self.show_addrbook {
            self.show_addrbook = false;
        } else if self.show_filters {
            // Esc in the editor goes back to the list.
            if self.filter_editing {
                self.filter_editing = false;
            } else {
                self.show_filters = false;
            }
        } else if self.show_settings {
            self.show_settings = false;
        } else if self.show_event_editor {
            self.show_event_editor = false;
        } else if self.show_about {
            self.show_about = false;
        }
        self.blur_fields();
    }

    fn handle_root_key(
        &mut self,
        ev: &KeyDownEvent,
        focused_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &ev.keystroke;
        if ks.key == "escape" {
            if self.compose.is_some() {
                self.close_compose(cx);
            } else {
                self.close_top_overlay();
            }
            cx.notify();
            return;
        }
        let overlay_open = self.overlay_open();
        // A focused kit input handles its own editing keys.
        if focused_input {
            return;
        }
        // Cmd+C copies the reading-pane selection. The kit Root also
        // binds Copy, but a focused kit input can swallow the action
        // first; handling it here (inputs already returned above)
        // makes body copy deterministic.
        if ks.modifiers.platform && ks.key == "c" {
            let text = gpui_base::TextSelection::selected_text(window, cx)
                .trim()
                .to_string();
            if !text.is_empty() {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            return;
        }
        let plain = !(ks.modifiers.platform || ks.modifiers.control || ks.modifiers.alt);
        if overlay_open || !plain {
            return;
        }
        match self.view {
            AppView::Mail => match ks.key.as_str() {
                "down" | "up" if !ks.modifiers.shift => {
                    self.select_adjacent(if ks.key == "down" { 1 } else { -1 });
                    cx.notify();
                }
                // Thunderbird: → expands the selected thread, ← collapses.
                "right" | "left" if !ks.modifiers.shift => {
                    if self.thread_key(ks.key == "right") {
                        self.scroll_to_selected();
                        cx.notify();
                    }
                }
                // Thunderbird tag keys: 1–9 toggle a tag, 0 removes all.
                k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() && !ks.modifiers.shift => {
                    self.tag_shortcut(k.as_bytes()[0] - b'0');
                    cx.notify();
                }
                _ => {}
            },
            AppView::Calendar => {
                if self.cal_handle_key(ks.key.as_str()) {
                    cx.notify();
                }
            }
        }
    }

    /// Move the selection `delta` rows through the visible list and keep
    /// it in view. With nothing selected, Down/Up start at the top.
    fn select_adjacent(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let current = self
            .selected_id
            .as_deref()
            .and_then(|id| self.rows.iter().position(|r| self.metas[r.meta].id == id));
        let next = match current {
            Some(i) => (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize,
            None => 0,
        };
        if current == Some(next) {
            return;
        }
        let id = self.metas[self.rows[next].meta].id.clone();
        self.select_message(&id);
        self.list_scroll
            .scroll_to_item(next, gpui::ScrollStrategy::Nearest);
    }

    fn overlay_open(&self) -> bool {
        self.compose.is_some()
            || self.confirm_delete
            || self.show_accounts
            || self.show_addrbook
            || self.show_filters
            || self.show_settings
            || self.show_event_editor
            || self.show_about
            || self.show_new_folder
            || self.confirm_delete_folder.is_some()
            || self.confirm_remove_account.is_some()
    }

    /// Install the menu bar when its labels or check marks change.
    fn sync_menus(&mut self, cx: &mut Context<Self>) {
        let st = MenuState {
            view: self.view,
            plain_text: self.settings.body_as_plain_text,
            html_source: self.show_html_source,
            threaded: self.settings.threaded,
        };
        if self.menu_state != Some(st) {
            self.menu_state = Some(st);
            cx.set_menus(app_menus(st));
        }
    }

    /// Handlers for the menu-bar commands. A handler is registered only
    /// while its command applies, which is what enables the menu item and
    /// its shortcut (GPUI validates menu items against the focused
    /// window's registered actions).
    fn register_commands(
        &self,
        root: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let overlay = self.overlay_open();
        let mail = self.view == AppView::Mail && !overlay;
        let has_msg = mail && self.message.is_some();
        let has_html = has_msg
            && self
                .message
                .as_ref()
                .and_then(|m| m.html_body.as_deref())
                .is_some_and(|h| !h.trim().is_empty());
        let has_account = !self.profile.accounts.is_empty();
        let idle = self.pending.is_none();
        let folder = self.selected_folder.clone();
        let deletable = mail && Self::can_delete_folder(&folder);
        let unread = mail && self.folder_unread(&folder) > 0;
        let app_threaded = mail && self.settings.threaded && !self.threads.is_empty();
        root.key_context(MAIN_CONTEXT)
            // Always available.
            .on_action(cx.listener(|app, _: &cmd::About, _w, cx| {
                if !app.overlay_open() {
                    app.show_about = true;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|app, _: &cmd::OpenSettings, _w, cx| {
                if app.compose.is_none() {
                    app.close_top_overlay();
                    app.show_accounts = false;
                    app.show_settings = true;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|app, _: &cmd::CloseWindow, window, cx| {
                if app.compose.is_some() {
                    app.close_compose(cx);
                } else if app.overlay_open() {
                    app.close_top_overlay();
                } else {
                    window.remove_window();
                }
                cx.notify();
            }))
            .on_action(cx.listener(|_app, _: &cmd::Minimize, window, _cx| window.minimize_window()))
            .on_action(cx.listener(|_app, _: &cmd::Zoom, window, _cx| window.zoom_window()))
            // Copy from the reading pane via Edit › Copy (inputs handle
            // their own Copy first, being deeper in the focus path).
            .on_action(
                cx.listener(|_app, _: &gpui_kit::component::input::Copy, window, cx| {
                    let text = gpui_base::TextSelection::selected_text(window, cx)
                        .trim()
                        .to_string();
                    if !text.is_empty() {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    }
                }),
            )
            .when(!overlay, |d| {
                d.on_action(cx.listener(|app, _: &cmd::ShowMail, _w, cx| {
                    app.switch_view(AppView::Mail);
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ShowCalendar, _w, cx| {
                    app.switch_view(AppView::Calendar);
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ShowContacts, _w, cx| {
                    app.show_addrbook = true;
                    cx.notify();
                }))
                .on_action(cx.listener(
                    |app, _: &cmd::ImportMailboxes, _w, cx| {
                        app.import_mailboxes();
                        cx.notify();
                    },
                ))
            })
            .when(!overlay && has_account, |d| {
                d.on_action(cx.listener(|app, _: &cmd::NewMessage, _w, cx| {
                    app.compose_new();
                    if app.compose.is_some() {
                        app.focus_request = Some(FieldId::ComposeTo);
                    }
                    cx.notify();
                }))
            })
            .when(!overlay && has_account && idle, |d| {
                d.on_action(cx.listener(|app, _: &cmd::GetNewMail, _w, cx| {
                    app.start_sync(cx, false);
                    cx.notify();
                }))
            })
            // Mailbox commands act on the selected folder.
            .when(mail, |d| {
                d.on_action(cx.listener(|app, _: &cmd::FindInFolder, _w, cx| {
                    app.focus_request = Some(FieldId::Search);
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ExportMailbox, _w, cx| {
                    let f = app.selected_folder.clone();
                    app.export_folder(&f);
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::NewFolder, _w, cx| {
                    app.open_new_folder();
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ToggleThreads, _w, cx| {
                    app.toggle_threaded();
                    app.scroll_to_selected();
                    cx.notify();
                }))
                .when(app_threaded, |d| {
                    d.on_action(cx.listener(|app, _: &cmd::ExpandAllThreads, _w, cx| {
                        app.set_all_threads_expanded(true);
                        app.scroll_to_selected();
                        cx.notify();
                    }))
                    .on_action(cx.listener(
                        |app, _: &cmd::CollapseAllThreads, _w, cx| {
                            app.set_all_threads_expanded(false);
                            app.scroll_to_selected();
                            cx.notify();
                        },
                    ))
                })
                .on_action(cx.listener(
                    |app, _: &cmd::TogglePlainText, _w, cx| {
                        app.settings.body_as_plain_text = !app.settings.body_as_plain_text;
                        app.reading_cache = None;
                        app.save_settings();
                        cx.notify();
                    },
                ))
            })
            .when(mail && idle, |d| {
                d.on_action(cx.listener(|app, _: &cmd::ApplyRules, _w, cx| {
                    app.run_filters_on_folder(cx);
                    cx.notify();
                }))
            })
            .when(unread, |d| {
                d.on_action(cx.listener(|app, _: &cmd::MarkAllRead, _w, cx| {
                    app.mark_all_read();
                    cx.notify();
                }))
            })
            .when(deletable, |d| {
                d.on_action(cx.listener(|app, _: &cmd::DeleteFolder, _w, cx| {
                    let f = app.selected_folder.clone();
                    app.request_delete_folder(&f);
                    cx.notify();
                }))
            })
            .when(has_html, |d| {
                d.on_action(cx.listener(|app, _: &cmd::ToggleHtmlSource, _w, cx| {
                    app.show_html_source = !app.show_html_source;
                    cx.notify();
                }))
            })
            // Message commands act on the selected message.
            .when(has_msg, |d| {
                d.on_action(cx.listener(|app, _: &cmd::Reply, _w, cx| {
                    app.compose_reply(false);
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ReplyAll, _w, cx| {
                    app.compose_reply(true);
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::Forward, _w, cx| {
                    app.compose_forward();
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::Archive, _w, cx| {
                    app.act_selected("archive");
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::MoveToJunk, _w, cx| {
                    let in_junk = app
                        .message
                        .as_ref()
                        .is_some_and(|m| special_folder(&m.folder) == Some(SpecialFolder::Junk));
                    app.act_selected(if in_junk { "notjunk" } else { "junk" });
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::DeleteMessage, _w, cx| {
                    app.act_selected("delete");
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ToggleFlag, _w, cx| {
                    app.act_selected("flag");
                    cx.notify();
                }))
                .on_action(cx.listener(|app, _: &cmd::ToggleRead, _w, cx| {
                    app.act_selected("read");
                    cx.notify();
                }))
            })
    }

    fn switch_view(&mut self, view: AppView) {
        if view == AppView::Calendar && self.view != AppView::Calendar {
            self.reload_calendars();
            self.cal_scroll_pending.set(true);
        }
        self.view = view;
        self.blur_fields();
        if self.settings.view != view {
            self.settings.view = view;
            self.save_settings();
        }
    }

    /// Create the kit input states (needs a Window) and mirror their
    /// edits into the app's Strings.
    fn init_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for field in FieldId::SINGLE_LINE
            .into_iter()
            .chain(filters_view::FILTER_INPUTS)
            .chain(tags_view::TAG_INPUTS)
            .chain(vip_view::VIP_INPUTS)
        {
            let value = self.field_text(field).to_string();
            let state = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(field.placeholder())
                    .default_value(value)
            });
            if field == FieldId::AcctPassword {
                state.update(cx, |s, cx| s.set_masked(true, window, cx));
            }
            let sub = cx.subscribe(&state, move |app, state, ev: &InputEvent, cx| {
                match ev {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        app.store_field(field, text, cx);
                    }
                    InputEvent::PressEnter { secondary, .. } => {
                        app.field_enter(field, *secondary, cx)
                    }
                    _ => {}
                }
                cx.notify();
            });
            self.inputs.insert(field, state);
            self._input_subs.push(sub);
        }
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(FieldId::ComposeBody.placeholder())
                .soft_wrap(true)
        });
        let sub = cx.subscribe(&body, |app, state, ev: &InputEvent, cx| {
            match ev {
                InputEvent::Change => {
                    let text = state.read(cx).value().to_string();
                    app.store_field(FieldId::ComposeBody, text, cx);
                }
                InputEvent::PressEnter {
                    secondary: true, ..
                } => app.field_enter(FieldId::ComposeBody, true, cx),
                _ => {}
            }
            cx.notify();
        });
        self.body_input = Some(body);
        self._input_subs.push(sub);
    }

    fn store_field(&mut self, field: FieldId, text: String, cx: &mut Context<Self>) {
        if field.is_compose() && self.compose.is_none() {
            return;
        }
        if *self.field_text(field) == text {
            return;
        }
        *self.field_text_mut(field) = text;
        self.after_field_edit(field, cx);
    }

    fn field_enter(&mut self, field: FieldId, secondary: bool, cx: &mut Context<Self>) {
        if self.compose.is_some() && field.is_compose() {
            // Cmd/Ctrl+Enter sends from compose.
            if secondary {
                self.compose_action(ComposeAction::Send, cx);
            } else if matches!(
                field,
                FieldId::ComposeTo | FieldId::ComposeCc | FieldId::ComposeBcc
            ) {
                // Enter on an open contact suggestion list accepts the
                // first match.
                self.accept_first_suggestion(field, cx);
            }
        } else if field == FieldId::CalNewName {
            self.cal_create_calendar();
        } else if field == FieldId::NewFolderName {
            self.create_folder_from_dialog();
        } else if field == FieldId::TagName {
            self.add_tag_from_settings();
        } else if field == FieldId::VipEmail {
            self.add_vip_from_settings();
        } else if self.show_accounts
            && self.accounts_page == accounts_view::AccountsPage::Form
            && matches!(
                field,
                FieldId::AcctName
                    | FieldId::AcctEmail
                    | FieldId::ImapHost
                    | FieldId::ImapUser
                    | FieldId::Pop3Host
                    | FieldId::Pop3User
                    | FieldId::SmtpHost
                    | FieldId::SmtpUser
                    | FieldId::PasswordEnv
                    | FieldId::OauthClientId
                    | FieldId::OauthSecretEnv
                    | FieldId::ExcludeFolders
                    | FieldId::AcctSignature
                    | FieldId::AcctPassword
            )
        {
            self.save_account_form(cx);
        } else if self.show_event_editor
            && matches!(
                field,
                FieldId::CalTitle
                    | FieldId::CalDate
                    | FieldId::CalStart
                    | FieldId::CalEnd
                    | FieldId::CalLocation
                    | FieldId::CalDesc
            )
        {
            self.cal_submit_form();
        }
    }

    /// Push app-side String changes (prefill, clear, reset) into the kit
    /// inputs, apply pending focus requests, and record which field is
    /// focused. Runs at the top of every render.
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (field, state) in &self.inputs {
            let want = self.field_text(*field);
            if state.read(cx).value().as_ref() != want {
                let want = want.to_string();
                state.update(cx, |s, cx| s.set_value(want, window, cx));
            }
        }
        if let Some(body) = &self.body_input {
            let want = self.field_text(FieldId::ComposeBody);
            if body.read(cx).value().as_ref() != want {
                let want = want.to_string();
                body.update(cx, |s, cx| s.set_value(want, window, cx));
            }
        }
        if self.blur_request {
            self.blur_request = false;
            if self.focused_field(window, cx).is_some() {
                window.focus(&self.focus_handle, cx);
            }
        }
        if let Some(field) = self.focus_request.take() {
            if field == FieldId::ComposeBody {
                if let Some(body) = &self.body_input {
                    body.update(cx, |s, cx| s.focus(window, cx));
                }
            } else if let Some(state) = self.inputs.get(&field) {
                state.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        if window.focused(cx).is_none() {
            window.focus(&self.focus_handle, cx);
        }
        self.active_field = self.focused_field(window, cx);
    }

    fn focused_field(&self, window: &Window, cx: &App) -> Option<FieldId> {
        if let Some(body) = &self.body_input {
            if body.read(cx).focus_handle(cx).is_focused(window) {
                return Some(FieldId::ComposeBody);
            }
        }
        self.inputs
            .iter()
            .find(|(_, s)| s.read(cx).focus_handle(cx).is_focused(window))
            .map(|(f, _)| *f)
    }

    /// Drop keyboard focus from whatever input has it.
    fn blur_fields(&mut self) {
        self.active_field = None;
        self.blur_request = true;
    }

    fn after_field_edit(&mut self, field: FieldId, cx: &mut Context<Self>) {
        if field == FieldId::Search {
            // Debounce: wait 200 ms after the last keystroke, then run
            // the folder search on a background thread. Stale results
            // (superseded by newer keystrokes) are discarded by gen.
            self.search_gen += 1;
            let gen = self.search_gen;
            self.search_rx = None;
            self.selected_id = None;
            self.message = None;
            self.reading_cache = None;
            if self.search.trim().is_empty() {
                // Any in-flight search was just dropped; clear its status.
                self.set_status("Ready");
                self.refresh_messages();
                return;
            }
            self.set_status("Searching…");
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let _ = this.update(cx, |app, cx| {
                    if app.search_gen == gen {
                        app.dispatch_search(gen, cx);
                    }
                });
            })
            .detach();
        }
    }

    fn dispatch_search(&mut self, gen: u64, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let folder = self.selected_folder.clone();
        let query = self.search.clone();
        let tag_defs = self.tag_defs.clone();
        let (tx, rx) = channel();
        self.search_rx = Some(rx);
        thread::spawn(move || {
            let q = SearchQuery::parse(&query).resolve_tags(&tag_defs);
            let metas = store.search_folder(&folder, &q).unwrap_or_default();
            let _ = tx.send((gen, metas));
        });
        self.start_poll(cx);
    }
}

// --------------------------------------------------------------------- view
#[derive(Clone, Copy, PartialEq)]
enum BtnStyle {
    Primary,
    Normal,
    Danger,
    Quiet,
}

impl ByaMailApp {
    fn button(
        &self,
        id: impl Into<gpui::ElementId>,
        label: &str,
        kind: BtnStyle,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        let b = Button::new(id).label(label.to_string()).disabled(!enabled);
        let b = match kind {
            BtnStyle::Primary => b.primary(),
            BtnStyle::Normal => b,
            BtnStyle::Danger => b.danger(),
            BtnStyle::Quiet => b.ghost(),
        };
        b.on_click(cx.listener(move |app, _ev, _window, cx| {
            f(app, cx);
            cx.notify();
        }))
        .into_any_element()
    }

    /// Kit button with a leading Lucide icon and a text label.
    fn action_button(
        id: impl Into<gpui::ElementId>,
        icon: KitIcon,
        label: &str,
        kind: BtnStyle,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        let b = Button::new(id)
            .label(label.to_string())
            .icon(Icon::new(icon))
            .disabled(!enabled);
        let b = match kind {
            BtnStyle::Primary => b.primary(),
            BtnStyle::Normal => b,
            BtnStyle::Danger => b.danger(),
            BtnStyle::Quiet => b.ghost(),
        };
        b.on_click(cx.listener(move |app, _ev, _window, cx| {
            f(app, cx);
            cx.notify();
        }))
        .into_any_element()
    }

    /// Small bordered button with optional label, used by the compact
    /// reading-pane quick action strip (Thunderbird header buttons).
    fn compact_action_button(
        id: impl Into<gpui::ElementId>,
        icon: KitIcon,
        label: &str,
        tip: &str,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        let mut b = Button::new(id)
            .xsmall()
            .h(px(25.0))
            .px(px(8.0))
            .rounded(px(5.0))
            .icon(Icon::new(icon).size(px(14.0)))
            .disabled(!enabled)
            .tooltip(tip.to_string());
        if !label.is_empty() {
            b = b.label(label.to_string());
        }
        b.on_click(cx.listener(move |app, _ev, _window, cx| {
            f(app, cx);
            cx.notify();
        }))
        .into_any_element()
    }

    /// Ghost icon-only kit button with a tooltip (toolbar actions).
    fn icon_button(
        &self,
        id: impl Into<gpui::ElementId>,
        icon: KitIcon,
        tooltip: &str,
        enabled: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        Button::new(id)
            .ghost()
            .icon(Icon::new(icon))
            .tooltip(tooltip.to_string())
            .disabled(!enabled)
            .on_click(cx.listener(move |app, _ev, _window, cx| {
                f(app, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn chip(
        &self,
        id: impl Into<gpui::ElementId>,
        label: &str,
        active: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        let b = Button::new(id)
            .label(label.to_string())
            .small()
            .toggled(active);
        let b = if active { b.primary() } else { b };
        b.on_click(cx.listener(move |app, _ev, _window, cx| {
            f(app, cx);
            cx.notify();
        }))
        .into_any_element()
    }

    /// Compact toggle used by the domain/account filter bar at the top of
    /// the folder pane.
    fn domain_filter_button(
        &self,
        id: impl Into<gpui::ElementId>,
        label: &str,
        active: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        let mut b = Button::new(id)
            .xsmall()
            .h(px(23.0))
            .px(px(7.0))
            .rounded(px(4.0))
            .label(label.to_string())
            .toggled(active);
        if active {
            b = b.primary();
        }
        b.on_click(cx.listener(move |app, _ev, _window, cx| {
            f(app, cx);
            cx.notify();
        }))
        .into_any_element()
    }

    /// Text field bound to `field`: a GPUI Kit `Input` (or `Textarea` for
    /// the compose body) whose edits are mirrored into the app's String.
    fn text_input(
        &self,
        field: FieldId,
        id: &'static str,
        multiline: bool,
        _cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if multiline {
            if let Some(body) = &self.body_input {
                return div()
                    .id(id)
                    .flex_1()
                    .min_w_0()
                    .child(Textarea::new(body).h(px(280.0)))
                    .into_any_element();
            }
        }
        match self.inputs.get(&field) {
            Some(state) => div()
                .id(id)
                .flex_1()
                .min_w_0()
                .child(Input::new(state))
                .into_any_element(),
            None => div().id(id).into_any_element(),
        }
    }

    fn field_row(
        &self,
        label: &str,
        field: FieldId,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        let is_recipient = matches!(
            field,
            FieldId::ComposeTo | FieldId::ComposeCc | FieldId::ComposeBcc
        );
        let mut input_col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(self.text_input(field, id, false, cx));
        if is_recipient && self.active_field == Some(field) {
            let suggestions = self.recipient_suggestions(field);
            if !suggestions.is_empty() {
                input_col = input_col.child(self.suggestion_list(field, id, suggestions, cx));
            }
        }
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap_3()
            .pt(px(3.0))
            .child(
                div()
                    .w(px(120.0))
                    .text_sm()
                    .text_color(p.muted)
                    .child(label.to_string()),
            )
            .child(input_col)
            .into_any_element()
    }

    /// Initials avatar. Accepts a bare name or a `Name <addr>` string;
    /// initials always come from the display name, never the `<`.
    fn avatar(&self, name: &str, size_px: f32) -> gpui::AnyElement {
        Avatar::new()
            .name(one_display_name(name).to_string())
            .with_size(px(size_px))
            .into_any_element()
    }

    /// Left navigation rail: app icon, Mail / Calendar sections, and
    /// contacts / accounts / settings shortcuts.
    /// Kit title bar: the app draws the window chrome (transparent macOS
    /// titlebar), so the traffic lights sit in-line with our own header.
    /// Application menu opened by the title-bar hamburger.
    fn fill_app_menu(
        mut menu: gpui_kit::component::menu::PopupMenu,
        app: gpui::WeakEntity<ByaMailApp>,
        has_account: bool,
        busy: bool,
    ) -> gpui_kit::component::menu::PopupMenu {
        use gpui_kit::component::menu::PopupMenuItem;
        let new_msg = {
            let app = app.clone();
            PopupMenuItem::new("Nova mensagem")
                .icon(Icon::new(KitIcon::SquarePen))
                .disabled(!has_account)
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.compose_new();
                        if app.compose.is_some() {
                            app.focus_request = Some(FieldId::ComposeTo);
                        }
                        cx.notify();
                    });
                })
        };
        let sync = {
            let app = app.clone();
            PopupMenuItem::new("Verificar novas mensagens")
                .icon(Icon::new(KitIcon::RefreshCw))
                .disabled(!has_account || busy)
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.start_sync(cx, true);
                        cx.notify();
                    });
                })
        };
        let new_folder = {
            let app = app.clone();
            PopupMenuItem::new("Nova pasta…")
                .icon(Icon::new(KitIcon::FolderPlus))
                .disabled(!has_account)
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.open_new_folder();
                        cx.notify();
                    });
                })
        };
        let filters = {
            let app = app.clone();
            PopupMenuItem::new("Filtros de mensagens…")
                .icon(Icon::new(KitIcon::ListFilter))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.close_top_overlay();
                        app.show_filters = true;
                        cx.notify();
                    });
                })
        };
        let contacts = {
            let app = app.clone();
            PopupMenuItem::new("Catálogo de endereços")
                .icon(Icon::new(KitIcon::BookUser))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.close_top_overlay();
                        app.show_addrbook = true;
                        cx.notify();
                    });
                })
        };
        let accounts = {
            let app = app.clone();
            PopupMenuItem::new("Contas")
                .icon(Icon::new(KitIcon::AtSign))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.close_top_overlay();
                        app.show_accounts = true;
                        cx.notify();
                    });
                })
        };
        let settings = {
            let app = app.clone();
            PopupMenuItem::new("Configurações")
                .icon(Icon::new(KitIcon::Settings))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        if app.compose.is_none() {
                            app.blur_fields();
                            app.close_top_overlay();
                            app.show_accounts = false;
                            app.show_settings = true;
                            cx.notify();
                        }
                    });
                })
        };
        let import = {
            let app = app.clone();
            PopupMenuItem::new("Importar do Thunderbird…")
                .icon(Icon::new(KitIcon::Download))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.import_mailboxes();
                        cx.notify();
                    });
                })
        };
        let about = {
            let app = app.clone();
            PopupMenuItem::new("Sobre o Bya Mail")
                .icon(Icon::new(KitIcon::Info))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.close_top_overlay();
                        app.show_about = true;
                        cx.notify();
                    });
                })
        };
        menu = menu
            .item(new_msg)
            .item(sync)
            .separator()
            .item(new_folder)
            .item(filters)
            .item(contacts)
            .item(accounts)
            .item(settings)
            .separator()
            .item(import)
            .item(about);
        menu
    }

    /// Thunderbird-style window chrome: traffic lights stay native on
    /// macOS, our own content adds the centered global search and the
    /// hamburger menu on the right.
    fn title_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let app = cx.weak_entity();
        let has_account = !self.profile.accounts.is_empty();
        let busy = self.pending.is_some();
        let keycap = |k: &'static str| {
            div()
                .w(px(17.0))
                .h(px(17.0))
                .rounded(px(3.0))
                .border_1()
                .border_color(p.input)
                .bg(p.soft)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.muted)
                .child(k)
        };
        let search = match self.inputs.get(&FieldId::Search) {
            Some(state) => div()
                .w_full()
                .min_w_0()
                .child(
                    Input::new(state)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false)
                        .small()
                        .prefix(
                            Icon::new(KitIcon::Search)
                                .size(px(15.0))
                                .text_color(p.muted),
                        )
                        .suffix(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(keycap("⌘"))
                                .child(keycap("K")),
                        )
                        .cleanable(true),
                )
                .into_any_element(),
            None => div().w_full().into_any_element(),
        };
        let search_box = div()
            .w_full()
            .h(px(28.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.input)
            .bg(p.surface)
            .px(px(8.0))
            .flex()
            .items_center()
            .child(search);
        let menu_button = Button::new("title-menu")
            .ghost()
            .xsmall()
            .w(px(30.0))
            .h(px(30.0))
            .icon(Icon::new(KitIcon::Menu).size(px(20.0)))
            .tooltip("Menu")
            .dropdown_menu(move |menu, _window, _cx| {
                Self::fill_app_menu(menu, app.clone(), has_account, busy)
            });
        TitleBar::new()
            .h(px(44.0))
            .pl(px(0.0))
            .child(
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(div().flex_1().min_w_0())
                    .child(
                        div()
                            .w(gpui::relative(0.45))
                            .flex_none()
                            .child(search_box),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .justify_end()
                            .items_center()
                            .pr(px(16.0))
                            .child(menu_button),
                    ),
            )
            .into_any_element()
    }

    fn nav_rail(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let item = |id: &'static str,
                    icon: KitIcon,
                    active: bool,
                    cx: &mut Context<Self>,
                    f: Box<dyn Fn(&mut ByaMailApp)>| {
            div()
                .id(id)
                .group(id)
                .w(px(34.0))
                .h(px(34.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(p.accent)
                        .shadow_sm()
                        .child(Icon::new(icon).size(px(20.0)).text_color(p.accent_fg))
                })
                .when(!active, |d| {
                    d.group_hover(id, |s| s.bg(p.hover))
                        .child(Icon::new(icon).size(px(20.0)).text_color(p.muted))
                })
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    f(app);
                    cx.notify();
                }))
                .into_any_element()
        };
        let mail = item(
            "nav-mail",
            KitIcon::Mail,
            self.view == AppView::Mail,
            cx,
            Box::new(|app| app.switch_view(AppView::Mail)),
        );
        let contacts = item(
            "nav-contacts",
            KitIcon::BookUser,
            self.show_addrbook,
            cx,
            Box::new(|app| app.show_addrbook = true),
        );
        let cal = item(
            "nav-cal",
            KitIcon::CalendarDays,
            self.view == AppView::Calendar,
            cx,
            Box::new(|app| app.switch_view(AppView::Calendar)),
        );
        let tasks = item(
            "nav-tasks",
            KitIcon::SquareCheckBig,
            false,
            cx,
            Box::new(|app| app.set_status("Tarefas em breve")),
        );
        let chat = item(
            "nav-chat",
            KitIcon::MessagesSquare,
            false,
            cx,
            Box::new(|app| app.set_status("Chat em breve")),
        );
        let settings = item(
            "nav-settings",
            KitIcon::Settings,
            self.show_settings || self.show_accounts,
            cx,
            Box::new(|app| {
                if app.compose.is_none() {
                    app.close_top_overlay();
                    app.show_accounts = false;
                    app.show_settings = true;
                }
            }),
        );
        let collapsed = self.folder_collapsed;
        let collapse = item(
            "nav-collapse",
            if collapsed {
                KitIcon::PanelLeftOpen
            } else {
                KitIcon::PanelLeftClose
            },
            false,
            cx,
            Box::new(move |app| {
                app.folder_collapsed = !app.folder_collapsed;
                app.set_status(if app.folder_collapsed {
                    "Painel de pastas recolhido"
                } else {
                    "Painel de pastas expandido"
                });
            }),
        );
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(7.0))
            .w(px(RAIL_W))
            .flex_none()
            .h_full()
            .pt(px(10.0))
            .pb(px(8.0))
            .bg(p.rail)
            .border_r_1()
            .border_color(p.border)
            .child(mail)
            .child(contacts)
            .child(cal)
            .child(tasks)
            .child(chat)
            .child(div().flex_1())
            .child(settings)
            .child(collapse)
            .into_any_element()
    }

    /// Quick action bar for the selected message (Thunderbird-style
    /// triggers): reply, reply-all, forward, archive, spam, delete, star,
    /// read state and tags, plus the sync button. Search lives in the
    /// title bar so this strip stays focused on the message.
    fn toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let busy = self.pending.is_some();
        let has_account = !self.profile.accounts.is_empty();
        let get = Button::new("tb-get")
            .ghost()
            .icon(Icon::new(KitIcon::RefreshCw))
            .loading(busy)
            .tooltip(if busy {
                "Sincronizando…"
            } else {
                "Verificar novas mensagens (⇧⌘N)"
            })
            .disabled(busy || !has_account)
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.start_sync(cx, false);
                cx.notify();
            }));
        div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(40.0))
            .flex_none()
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .children(self.message_actions(cx))
                    .child(div().flex_1())
                    .child(get),
            )
            .into_any_element()
    }

    /// Commands for the selected message, grouped respond / triage /
    /// state with hairline separators. Disabled with no selection so the
    /// toolbar keeps its shape.
    fn message_actions(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let p = palette(cx);
        let msg = self.message.as_ref();
        let has = msg.is_some();
        let unread = msg.is_some_and(|m| m.is_unread());
        let flagged = msg.is_some_and(|m| m.flags.contains(Flags::FLAGGED));
        let in_junk = msg.is_some_and(|m| special_folder(&m.folder) == Some(SpecialFolder::Junk));
        let (junk_tip, junk_op) = if in_junk {
            ("Não é spam (⇧⌘J)", "notjunk")
        } else {
            ("Spam (⇧⌘J)", "junk")
        };
        let sep = || {
            div()
                .w(px(1.0))
                .h_4()
                .mx_1()
                .bg(p.border)
                .into_any_element()
        };
        vec![
            self.icon_button(
                "rp-reply",
                KitIcon::Reply,
                "Responder (⌘R)",
                has,
                cx,
                |app, _| app.compose_reply(false),
            ),
            self.icon_button(
                "rp-reply-all",
                KitIcon::ReplyAll,
                "Responder a todos (⇧⌘R)",
                has,
                cx,
                |app, _| app.compose_reply(true),
            ),
            self.icon_button(
                "rp-forward",
                KitIcon::Forward,
                "Encaminhar (⇧⌘F)",
                has,
                cx,
                |app, _| app.compose_forward(),
            ),
            sep(),
            self.icon_button(
                "rp-archive",
                KitIcon::Archive,
                "Arquivar (⌃⌘A)",
                has,
                cx,
                |app, _| app.act_selected("archive"),
            ),
            self.icon_button(
                "rp-junk",
                KitIcon::MailWarning,
                junk_tip,
                has,
                cx,
                move |app, _| app.act_selected(junk_op),
            ),
            self.icon_button(
                "rp-delete",
                KitIcon::Trash,
                "Excluir (⌫)",
                has,
                cx,
                |app, _| app.act_selected("delete"),
            ),
            sep(),
            self.icon_button(
                "rp-flag",
                KitIcon::Star,
                if flagged {
                    "Remover estrela (⇧⌘L)"
                } else {
                    "Adicionar estrela (⇧⌘L)"
                },
                has,
                cx,
                |app, _| app.act_selected("flag"),
            ),
            self.icon_button(
                "rp-read",
                if unread {
                    KitIcon::MailOpen
                } else {
                    KitIcon::Mail
                },
                if unread {
                    "Marcar como lida (⇧⌘U)"
                } else {
                    "Marcar como não lida (⇧⌘U)"
                },
                has,
                cx,
                |app, _| app.act_selected("read"),
            ),
            self.tag_menu_button(cx),
        ]
    }

    /// Sidebar footer status: what the user wants to know about sync at a
    /// glance (is it running, how fresh is the mail), not commands.
    fn sync_status_line(&self) -> String {
        if self.pending.is_some() && self.pending_label == "Get Messages…" {
            return "Checking for mail…".to_string();
        }
        match self.last_sync_at {
            Some(t) if now_ts() - t < 60 => "Updated just now".to_string(),
            Some(t) => format!("Updated at {}", format_hm(local_ts(t))),
            None => self
                .profile
                .accounts
                .first()
                .map(|a| a.email.clone())
                .unwrap_or_default(),
        }
    }

    /// Effective sidebar width clamped to the current window.
    fn sidebar_width(&self, window_w: f32) -> f32 {
        if self.folder_collapsed {
            return 0.0;
        }
        let max = (window_w - RAIL_W - MIN_CONTENT_W).max(MIN_SIDEBAR_W);
        self.sidebar_w.clamp(MIN_SIDEBAR_W, max)
    }

    /// Effective message-list height clamped to leave room for the reader.
    fn list_height(&self, window_h: f32) -> f32 {
        let max = (window_h - 280.0).max(MIN_LIST_H);
        self.list_h.clamp(MIN_LIST_H, max)
    }

    /// Column widths `(status, subject, sender, date)` for the current
    /// window. Status is fixed, subject takes the remainder; sender and date
    /// are user-resizable and clamped so subject always keeps room.
    fn list_column_widths(&self, window_w: f32) -> (f32, f32, f32, f32) {
        let content_px = if window_w > 0.0 {
            (window_w - RAIL_W - self.sidebar_width(window_w)).max(240.0)
        } else {
            LIST_PANE_W
        };
        let inner = (content_px - 8.0).max(200.0);
        let status = STATUS_COL_W.min(inner * 0.22);
        let available = (inner - status).max(120.0);
        let mut sender = self.col_sender_w.max(MIN_SENDER_COL_W);
        let mut date = self.col_date_w.max(MIN_DATE_COL_W);
        let overflow = sender + date + MIN_SUBJECT_COL_W - available;
        if overflow > 0.0 {
            let date_cut = (date - MIN_DATE_COL_W).min(overflow);
            date -= date_cut;
            let rest = overflow - date_cut;
            sender = (sender - rest).max(MIN_SENDER_COL_W);
        }
        let subject = (available - sender - date).max(60.0);
        (status, subject, sender, date)
    }

    fn set_sort(&mut self, col: SortCol, cx: &mut Context<Self>) {
        if self.settings.sort_col == col {
            self.settings.sort_desc = !self.settings.sort_desc;
        } else {
            self.settings.sort_col = col;
            self.settings.sort_desc = matches!(col, SortCol::Date);
        }
        self.save_settings();
        self.sort_metas();
        self.rebuild_threads();
        self.reveal_selected();
        self.scroll_to_selected();
        cx.notify();
    }

    fn sort_metas(&mut self) {
        let col = self.settings.sort_col;
        let desc = self.settings.sort_desc;
        self.metas.sort_by(|a, b| {
            let ord = match col {
                SortCol::Date => a.effective_date().cmp(&b.effective_date()),
                SortCol::Subject => cmp_text_ci(&a.subject, &b.subject),
                SortCol::Sender => {
                    let sent = |m: &MessageMeta| {
                        matches!(
                            special_folder(&m.folder),
                            Some(SpecialFolder::Sent | SpecialFolder::Drafts | SpecialFolder::Outbox)
                        ) && !m.to.is_empty()
                    };
                    let ka = if sent(a) { &a.to } else { a.sender_label() };
                    let kb = if sent(b) { &b.to } else { b.sender_label() };
                    cmp_text_ci(ka, kb)
                }
            };
            let ord = if desc { ord.reverse() } else { ord };
            ord.then_with(|| b.effective_date().cmp(&a.effective_date()))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    fn folder_pane(&self, width: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let has_account = !self.profile.accounts.is_empty();
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        let local_scope = account_scope(LOCAL_FOLDERS_ACCOUNT_ID);
        let rank = |n: &str| match special_folder(n) {
            Some(SpecialFolder::Inbox) => 0u8,
            Some(SpecialFolder::Drafts) => 1,
            Some(SpecialFolder::Sent) => 2,
            Some(SpecialFolder::Trash) => 3,
            Some(SpecialFolder::Archive) => 4,
            Some(SpecialFolder::Junk) => 5,
            Some(SpecialFolder::Outbox) => 6,
            None => 7,
        };

        // Account groups: every configured account in profile order, plus
        // Thunderbird's Local Folders when it owns scoped or non-empty
        // legacy folders (or when no account exists at all). When a domain
        // filter is selected, only accounts from that domain are listed.
        let mut groups: Vec<(String, String, String, bool)> = Vec::new();
        for a in &self.profile.accounts {
            if let Some(df) = self.domain_filter {
                if !df.matches_email(&a.email) {
                    continue;
                }
            }
            if !account_matches_filter(&a.email, &a.name, &self.account_filter) {
                continue;
            }
            let proto = if a.imap.is_some() {
                "IMAP"
            } else if a.pop3.is_some() {
                "POP3"
            } else {
                "Mail"
            };
            let title = if !a.email.is_empty() {
                a.email.clone()
            } else if !a.name.is_empty() {
                a.name.clone()
            } else {
                proto.to_string()
            };
            groups.push((a.id.clone(), account_scope(&a.id), title, false));
        }
        let local_has_scoped = self
            .folders
            .iter()
            .any(|f| account_scope_of(&f.name) == Some(local_scope.as_str()));
        let local_has_legacy = self.folders.iter().any(|f| {
            account_scope_of(&f.name).is_none() && (f.total > 0 || !has_account)
        });
        if self.domain_filter.is_none() && (local_has_scoped || local_has_legacy) {
            groups.push((
                LOCAL_FOLDERS_ACCOUNT_ID.to_string(),
                local_scope.clone(),
                "Local Folders".to_string(),
                true,
            ));
        }

        let mut group_no = 0usize;
        for (acct_id, scope, title, is_local) in groups {
            if group_no > 0 {
                rows.push(
                    div()
                        .flex_none()
                        .h(px(1.0))
                        .mx(px(4.0))
                        .my(px(4.0))
                        .bg(p.border.opacity(0.45))
                        .into_any_element(),
                );
            }
            group_no += 1;
            let mut idx: Vec<usize> = self
                .folders
                .iter()
                .enumerate()
                .filter(|(_, f)| {
                    if account_scope_of(&f.name) == Some(scope.as_str()) {
                        return true;
                    }
                    is_local
                        && account_scope_of(&f.name).is_none()
                        && (f.total > 0 || !has_account)
                })
                .map(|(i, _)| i)
                .collect();
            idx.sort_by(|&a, &b| {
                let fa = &self.folders[a];
                let fb = &self.folders[b];
                let ra = unscoped_folder(&fa.name);
                let rb = unscoped_folder(&fb.name);
                rank(ra).cmp(&rank(rb)).then_with(|| ra.cmp(rb))
            });

            let collapsed = self.collapsed_accounts.contains(&scope);
            let sync_err = self.sync_errors.get(&acct_id).cloned();
            let click_scope = scope.clone();
            let header_title = title.clone();
            let mut header = div()
                .id(SharedString::from(format!("account-head-{}", scope)))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .h(px(27.0))
                .px(px(4.0))
                .rounded(px(4.0))
                .flex_none()
                .cursor_pointer()
                .hover(|s| s.bg(p.hover))
                .on_click(cx.listener(move |app, _ev, _window, cx| {
                    app.blur_fields();
                    if !app.collapsed_accounts.remove(&click_scope) {
                        app.collapsed_accounts.insert(click_scope.clone());
                    }
                    app.save_collapsed_accounts();
                    cx.notify();
                }))
                .child(
                    Icon::new(if collapsed {
                        KitIcon::ChevronRight
                    } else {
                        KitIcon::ChevronDown
                    })
                    .size(px(12.0))
                    .text_color(p.muted),
                )
                .child(
                    div().flex_none().child(
                        img(folder_icons::account_icon_path())
                            .w(px(17.0))
                            .h(px(17.0))
                            .object_fit(ObjectFit::Contain),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg)
                        .child(header_title),
                );
            if let Some(err) = sync_err {
                header = header.child(
                    Button::new(SharedString::from(format!("acct-err-{}", scope)))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(KitIcon::CircleAlert).size(px(13.0)).text_color(p.danger))
                        .tooltip(format!("Erro de sincronização: {err}"))
                        .on_click(cx.listener(|app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.show_accounts = true;
                            cx.notify();
                        })),
                );
            }
            if is_local {
                rows.push(header.into_any_element());
            } else {
                let app = cx.weak_entity();
                let menu_acct = acct_id.clone();
                let busy = self.pending.is_some();
                let syncing = self
                    .syncing_accounts
                    .iter()
                    .any(|(id, _)| id == &acct_id);
                let btn_acct = acct_id.clone();
                header = header.child(
                    Button::new(SharedString::from(format!("acct-sync-{}", scope)))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(KitIcon::RefreshCw).size(px(13.0)).text_color(p.muted))
                        .loading(syncing)
                        .tooltip(if busy {
                            "Sincronizando…".to_string()
                        } else {
                            "Verificar novas mensagens desta conta".to_string()
                        })
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _ev, _w, cx| {
                            cx.stop_propagation();
                            app.blur_fields();
                            app.start_sync_accounts(cx, false, Some(vec![btn_acct.clone()]));
                            cx.notify();
                        })),
                );
                rows.push(
                    header
                        .context_menu(move |menu, _window, _cx| {
                            Self::account_context_menu(
                                menu,
                                app.clone(),
                                menu_acct.clone(),
                                busy,
                            )
                        })
                        .into_any_element(),
                );
            }

            if collapsed {
                continue;
            }
            let names: Vec<&str> = idx
                .iter()
                .map(|&i| unscoped_folder(&self.folders[i].name))
                .collect();
            for entry in folder_rows(&names) {
                let f = match entry {
                    FolderRow::Folder(rel_i) => &self.folders[idx[rel_i]],
                    FolderRow::Group(path) => {
                        let depth = path.matches('/').count();
                        let label = folder_ui_name(&path)
                            .rsplit('/')
                            .next()
                            .unwrap_or(&path)
                            .to_string();
                        let icon_name = path.rsplit('/').next().unwrap_or(&path);
                        rows.push(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .pl(px(29.0 + depth as f32 * 14.0))
                                .pr(px(7.0))
                                .h(px(25.0))
                                .flex_none()
                                .child(
                                    div().flex_none().child(
                                        img(folder_icons::folder_icon_path(icon_name))
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .object_fit(ObjectFit::Contain),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .text_color(p.muted)
                                        .child(label),
                                )
                                .into_any_element(),
                        );
                        continue;
                    }
                };
                let selected = f.name == self.selected_folder;
                let folder_new = self.folder_new_count(&f.name);
                let has_new = folder_new > 0;
                let name = f.name.clone();
                let rel_name = unscoped_folder(&f.name);
                let depth = rel_name.matches('/').count();
                let leaf_label = folder_ui_name(rel_name)
                    .rsplit('/')
                    .next()
                    .unwrap_or(rel_name)
                    .to_string();
                let mut row = div()
                    .id(SharedString::from(format!("folder-{}", f.name)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .rounded(px(4.0))
                    .pl(px(29.0 + depth as f32 * 14.0))
                    .pr(px(7.0))
                    .h(px(25.0))
                    .flex_none()
                    .cursor_pointer()
                    .on_click(cx.listener(move |app, _ev, _window, cx| {
                        app.blur_fields();
                        app.select_folder(&name.clone());
                        cx.notify();
                    }))
                    .child(
                        div().flex_none().child(
                            img(folder_icons::folder_icon_path(rel_name))
                                .w(px(16.0))
                                .h(px(16.0))
                                .object_fit(ObjectFit::Contain),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(if has_new || f.unread > 0 {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(p.fg)
                            .child(leaf_label),
                    );
                row = if selected {
                    row.bg(p.sidebar_selected)
                } else {
                    row.hover(|s| s.bg(p.hover))
                };
                if f.unread > 0 || has_new {
                    let badge_num = if has_new {
                        f.unread.max(folder_new)
                    } else {
                        f.unread
                    };
                    if selected || has_new {
                        row = row.child(
                            div()
                                .flex_none()
                                .rounded_full()
                                .px(px(7.0))
                                .py(px(1.0))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .bg(p.accent)
                                .text_color(p.accent_fg)
                                .child(format_count(badge_num)),
                        );
                    } else {
                        row = row.child(
                            div()
                                .flex_none()
                                .pl(px(8.0))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.muted)
                                .child(format_count(badge_num)),
                        );
                    }
                } else if f.total > 0 {
                    row = row.child(
                        div()
                            .flex_none()
                            .pl(px(8.0))
                            .text_size(px(11.0))
                            .text_color(p.muted)
                            .child(format_count(f.total)),
                    );
                }
                let app = cx.weak_entity();
                let menu_folder = f.name.clone();
                let has_unread = f.unread > 0;
                let busy = self.pending.is_some();
                rows.push(
                    row.context_menu(move |menu, _window, _cx| {
                        Self::folder_context_menu(
                            menu,
                            app.clone(),
                            menu_folder.clone(),
                            has_unread,
                            busy,
                        )
                    })
                    .into_any_element(),
                );
            }
        }
        if has_account && rows.is_empty() {
            let empty = if !self.account_filter.trim().is_empty() {
                format!(
                    "Nenhuma conta encontrada para \"{}\"",
                    self.account_filter.trim()
                )
            } else if let Some(df) = self.domain_filter {
                format!("Nenhuma conta no filtro {}", df.label())
            } else {
                String::new()
            };
            if !empty.is_empty() {
                rows.push(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .text_size(px(12.0))
                        .text_color(p.muted)
                        .child(empty)
                        .into_any_element(),
                );
            }
        }
        if self.folders.is_empty() && !has_account {
            rows.push(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(p.muted)
                    .child("Nenhuma conta configurada")
                    .into_any_element(),
            );
            rows.push(
                div()
                    .px(px(6.0))
                    .pt(px(4.0))
                    .child(Self::action_button(
                        "fp-add-account",
                        KitIcon::Plus,
                        "Adicionar conta",
                        BtnStyle::Normal,
                        true,
                        cx,
                        |app, _cx| app.open_add_account(),
                    ))
                    .into_any_element(),
            );
        }

        let app = cx.weak_entity();
        let busy = self.pending.is_some();
        let more = Button::new("fp-more")
            .ghost()
            .xsmall()
            .w(px(30.0))
            .h(px(30.0))
            .icon(Icon::new(KitIcon::Ellipsis).size(px(18.0)))
            .tooltip("Mais ações")
            .dropdown_menu(move |menu, _window, _cx| {
                Self::fill_app_menu(menu, app.clone(), has_account, busy)
            });
        let compose_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_none()
            .px(px(10.0))
            .pt(px(8.0))
            .pb(px(8.0))
            .child(
                Button::new("fp-compose")
                    .primary()
                    .w(px(186.0))
                    .h(px(30.0))
                    .rounded(px(5.0))
                    .icon(Icon::new(KitIcon::Plus).size(px(15.0)))
                    .label("Nova mensagem")
                    .disabled(!has_account)
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.compose_new();
                        if app.compose.is_some() {
                            app.focus_request = Some(FieldId::ComposeTo);
                        }
                        cx.notify();
                    })),
            )
            .child(more);
        div()
            .flex()
            .flex_col()
            .w(px(width))
            .flex_none()
            .h_full()
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.border)
            .child(compose_row)
            .child({
                let mut filters: Vec<gpui::AnyElement> = Vec::new();
                filters.push(self.domain_filter_button(
                    "df-all",
                    "Todas",
                    self.domain_filter.is_none(),
                    cx,
                    |app, _cx| {
                        app.domain_filter = None;
                    },
                ));
                for df in DomainFilter::ALL {
                    let active = self.domain_filter == Some(df);
                    filters.push(self.domain_filter_button(
                        df.id(),
                        df.label(),
                        active,
                        cx,
                        move |app, _cx| {
                            app.domain_filter = if app.domain_filter == Some(df) {
                                None
                            } else {
                                Some(df)
                            };
                        },
                    ));
                }
                let account_filter_input = match self.inputs.get(&FieldId::AccountFilter) {
                    Some(state) => div()
                        .w_full()
                        .h(px(26.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(p.input)
                        .bg(p.surface)
                        .px(px(7.0))
                        .flex()
                        .items_center()
                        .child(
                            Input::new(state)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false)
                                .small()
                                .prefix(
                                    Icon::new(KitIcon::Search)
                                        .size(px(13.0))
                                        .text_color(p.muted),
                                )
                                .cleanable(true),
                        )
                        .into_any_element(),
                    None => div().w_full().into_any_element(),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .flex_none()
                    .px(px(10.0))
                    .pb(px(6.0))
                    .child(
                        div()
                            .w_full()
                            .pb(px(1.0))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.muted)
                            .child("Filtrar contas"),
                    )
                    .child(account_filter_input)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(3.0))
                            .children(filters),
                    )
            })
            .child(
                div()
                    .id("folder-scroll")
                    .track_scroll(&self.folder_scroll)
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .pt(px(1.0))
                    .pb(px(10.0))
                    .px(px(4.0))
                    .children(rows),
            )
            .into_any_element()
    }

    fn column_header(
        &self,
        id: &'static str,
        label: &str,
        col: SortCol,
        width: f32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let active = self.settings.sort_col == col;
        let desc = self.settings.sort_desc;
        let cell = div()
            .id(id)
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .w(px(width))
            .h_full()
            .pl(px(6.0))
            .pr(px(8.0))
            .cursor_pointer()
            .hover(|s| s.bg(p.hover))
            .on_click(cx.listener(move |app, _ev, _w, cx| app.set_sort(col, cx)))
            .children((col == SortCol::Date).then(|| {
                Icon::new(KitIcon::Clock)
                    .size(px(13.0))
                    .mr(px(3.0))
                    .text_color(p.muted)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active { p.fg } else { p.muted })
                    .child(label.to_string()),
            )
            .when(active, |d| {
                d.child(
                    Icon::new(if desc {
                        KitIcon::ChevronDown
                    } else {
                        KitIcon::ChevronUp
                    })
                    .size(px(12.0))
                    .text_color(p.muted),
                )
            });
        cell.into_any_element()
    }

    fn column_resize_handle(
        &self,
        id: &'static str,
        left_x: f32,
        which: ColResize,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let line_color = p.border;
        let accent = p.accent;
        let is_dragging = matches!(
            self.resize_drag,
            Some(ResizeDrag::Column { which: w, .. }) if w == which
        );
        div()
            .id(id)
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(left_x - 5.0))
            .w(px(10.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_col_resize()
            .occlude()
            .hover(move |s| s.bg(accent.opacity(0.16)))
            .child(
                div()
                    .w(px(if is_dragging { 2.0 } else { 1.0 }))
                    .h(px(if is_dragging { 20.0 } else { 15.0 }))
                    .rounded_full()
                    .bg(if is_dragging { accent } else { line_color }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let vw = window.viewport_size().width.as_f32();
                    let (_, _, eff_sender, eff_date) = app.list_column_widths(vw);
                    let (start_w, aux_w) = match which {
                        ColResize::Sender => (eff_sender, 0.0),
                        ColResize::Date => (eff_date, eff_sender),
                    };
                    app.resize_drag = Some(ResizeDrag::Column {
                        which,
                        start_x: ev.position.x.as_f32(),
                        start_w,
                        aux_w,
                    });
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn message_row(
        &self,
        row_ix: usize,
        window_width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        let row_info = self.rows[row_ix];
        let m = &self.metas[row_info.meta];
        let selected = self.selected_id.as_deref() == Some(m.id.as_str());
        let unread = m.is_unread();
        // Root row of a thread with replies: count toggle, and while
        // collapsed it stands for the whole thread (any unread, newest date).
        let thread = self.thread_badge(row_info);
        let collapsed = thread.filter(|t| !t.expanded);
        let show_unread = unread || collapsed.is_some_and(|t| t.unread > 0);
        let indent = f32::from(row_info.depth.min(thread_list::THREAD_MAX_INDENT))
            * thread_list::THREAD_INDENT;
        let flagged = m.flags.contains(Flags::FLAGGED);
        let vip_color = self.vip_color_for_addresses(&m.from);
        let is_sent_like = matches!(
            special_folder(&m.folder),
            Some(SpecialFolder::Sent | SpecialFolder::Drafts | SpecialFolder::Outbox)
        );
        let who = if is_sent_like && !m.to.is_empty() {
            format!("Para: {}", m.to)
        } else {
            m.sender_label().to_string()
        };
        let (status_w, subject_w, sender_w, date_w) = self.list_column_widths(window_width);
        let date_label = date_friendly(match collapsed {
            Some(t) => Some(t.latest),
            None => m.date.or(m.internal_date),
        });
        let date_shown = ellipsize(&date_label, (((date_w - 10.0).max(16.0)) / 11.0 * 0.95).max(2.0));
        let badge_px = if thread.is_some() { 36.0 } else { 0.0 };
        let subject_inner = (subject_w - indent - badge_px - 10.0).max(16.0);
        let subject_shown = ellipsize(
            if m.subject.is_empty() {
                "(sem assunto)"
            } else {
                &m.subject
            },
            (subject_inner / 12.5 * 0.95).max(2.0),
        );
        let sender_inner = (sender_w - 12.0 - if vip_color.is_some() { 16.0 } else { 0.0 }).max(16.0);
        let who_shown = ellipsize(&who, (sender_inner / 12.5 * 0.95).max(2.0));
        let text_color = if selected {
            p.accent_fg
        } else if show_unread {
            p.fg
        } else {
            p.fg.opacity(0.82)
        };
        let date_color = if selected {
            p.accent_fg.opacity(0.92)
        } else {
            p.muted
        };
        let id_clone = m.id.clone();
        let mut status = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_none()
            .w(px(status_w))
            .h_full()
            .pl(px(10.0))
            .overflow_hidden()
            .child(
                div().w(px(16.0)).h(px(16.0)).flex_none().flex().items_center().justify_center().child(
                    Icon::new(if flagged {
                        KitIcon::StarFill
                    } else {
                        KitIcon::Star
                    })
                    .size(px(if flagged { 14.0 } else { 15.0 }))
                    .text_color(if flagged {
                        p.warning
                    } else if selected {
                        p.accent_fg.opacity(0.82)
                    } else {
                        p.muted.opacity(0.32)
                    }),
                ),
            );
        if show_unread {
            status = status.child(
                Icon::new(KitIcon::Circle)
                    .size(px(12.0))
                    .flex_none()
                    .text_color(if selected { p.accent_fg } else { p.accent }),
            );
        } else if m.has_attachments {
            status = status.child(
                Icon::new(KitIcon::Paperclip)
                    .size(px(13.0))
                    .text_color(if selected { p.accent_fg } else { p.muted }),
            );
        }
        if show_unread && m.has_attachments {
            status = status.child(
                Icon::new(KitIcon::Paperclip)
                    .size(px(12.0))
                    .text_color(if selected { p.accent_fg } else { p.muted }),
            );
        }
        if let Some(dots) = self.tag_dots(&m.id, &m.tags, if selected { p.accent_fg } else { p.muted }) {
            status = status.child(dots);
        }
        let mut subject_cell = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .flex_none()
            .w(px(subject_w))
            .min_w_0()
            .pl(px(indent + 6.0))
            .pr(px(12.0));
        if let Some(badge) = thread {
            let (t, expanded) = (badge.thread, badge.expanded);
            subject_cell = subject_cell.child(
                Button::new(SharedString::from(format!("thread-{}", m.id)))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(if expanded {
                        KitIcon::ChevronDown
                    } else {
                        KitIcon::ChevronRight
                    }))
                    .label(badge.count.to_string())
                    .tooltip(if expanded {
                        "Recolher conversa (←)"
                    } else {
                        "Expandir conversa (→)"
                    })
                    .on_click(cx.listener(move |app, _ev, _w, cx| {
                        cx.stop_propagation();
                        app.toggle_thread(t);
                        cx.notify();
                    })),
            );
        }
        subject_cell = subject_cell.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else if show_unread {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(text_color)
                .child(subject_shown),
        );
        // Clicking the sender label copies the bare address (also the
        // recipient in Sent/Drafts rows, where the column shows "Para: …")
        // and shows inline + status-bar feedback instead of a dialog.
        let addr_source = if is_sent_like && !m.to.is_empty() {
            m.to.as_str()
        } else if !m.from.is_empty() {
            m.from.as_str()
        } else {
            m.to.as_str()
        };
        let copy_email = extract_email(addr_source);
        let just_copied = copy_email
            .as_deref()
            .is_some_and(|e| self.copied_recently(e));
        let sender_label = if just_copied {
            "✓ Copiado".to_string()
        } else {
            who_shown
        };
        let mut sender_label_el = div()
            .id(SharedString::from(format!("copy-sender-{}", m.id)))
            .truncate()
            .px(px(4.0))
            .py(px(1.0))
            .mx(px(-4.0))
            .rounded(px(4.0))
            .font_weight(if just_copied {
                FontWeight::SEMIBOLD
            } else if selected {
                FontWeight::MEDIUM
            } else if show_unread {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if just_copied { p.success } else { text_color })
            .child(sender_label);
        if let Some(email) = copy_email {
            let hover_bg = if selected {
                p.accent_fg.opacity(0.16)
            } else {
                p.hover
            };
            sender_label_el = sender_label_el
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.copy_address(&email, cx);
                }));
        }
        let mut sender_cell = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .flex_none()
            .w(px(sender_w))
            .min_w_0()
            .px(px(6.0))
            .text_size(px(12.5))
            .text_color(text_color);
        if let Some(vc) = vip_color {
            sender_cell = sender_cell.child(
                Icon::new(KitIcon::StarFill)
                    .size(px(11.0))
                    .flex_none()
                    .text_color(if selected { p.accent_fg } else { vc }),
            );
        }
        sender_cell = sender_cell.child(div().flex_1().min_w_0().child(sender_label_el));
        let date_cell = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .flex_none()
            .w(px(date_w))
            .min_w_0()
            .pl(px(4.0))
            .pr(px(10.0))
            .child(
                Icon::new(KitIcon::Clock)
                    .size(px(12.0))
                    .flex_none()
                    .text_color(date_color.opacity(0.8)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else if show_unread {
                        FontWeight::BOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(date_color)
                    .child(date_shown),
            );
        let mut row = div()
            .id(SharedString::from(format!("msg-{}", m.id)))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(26.0))
            .pr(px(8.0))
            .cursor_pointer()
            .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, _window, cx| {
                app.blur_fields();
                app.select_message(&id_clone);
                if ev.click_count() >= 2 {
                    app.open_message_window(&id_clone, cx);
                }
                cx.notify();
            }))
            .child(status)
            .child(subject_cell)
            .child(sender_cell)
            .child(date_cell);
        if let Some(vc) = vip_color {
            row = row.border_l_3().border_color(vc);
        }
        row = if selected {
            row.bg(p.accent)
        } else if let Some(vc) = vip_color {
            row.bg(vc.opacity(0.12))
                .hover(move |s| s.bg(vc.opacity(0.22)))
        } else {
            row.hover(|s| s.bg(p.hover))
        };
        let (vip_email, vip_current) = self.vip_menu_fields(&m.from);
        let ctx = MsgMenuCtx {
            id: m.id.clone(),
            folder: m.folder.to_string(),
            unread,
            flagged,
            in_junk: special_folder(&m.folder) == Some(SpecialFolder::Junk),
            folders: self
                .folders
                .iter()
                .map(|f| (f.name.clone(), self.folder_display_name(&f.name)))
                .collect(),
            tags: self.tag_menu_items(&m.tags),
            vip_email,
            vip_color: vip_current,
        };
        let app = cx.weak_entity();
        // Full-width slot: without it uniform_list sizes each row to its
        // content, and short names pull the columns inward.
        div()
            .w_full()
            .child(row.context_menu(move |menu, window, cx| {
                Self::message_context_menu(menu, window, cx, app.clone(), ctx.clone())
            }))
            .into_any_element()
    }

    fn message_list(
        &self,
        height: f32,
        window_width: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        let folder_info = self.folders.iter().find(|f| f.name == self.selected_folder);
        let total = folder_info.map(|f| f.total).unwrap_or(0);
        let folder_title = folder_ui_name(&self.selected_folder);
        let count = if self.search.trim().is_empty() {
            total
        } else {
            self.metas.len()
        };
        let count_label = if self.search.trim().is_empty() {
            format!(
                "{} {}",
                format_count(count),
                if count == 1 { "mensagem" } else { "mensagens" }
            )
        } else {
            format!(
                "{} resultado{} para “{}”",
                count,
                if count == 1 { "" } else { "s" },
                truncate(&self.search, 24)
            )
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(9.0))
            .px(px(14.0))
            .h(px(39.0))
            .flex_none()
            .child(
                div()
                    .text_size(px(17.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.fg)
                    .child(folder_title),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.muted)
                    .child(count_label),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("quick-filter")
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .rounded(px(4.0))
                    .px(px(6.0))
                    .py(px(3.0))
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.focus_request = Some(FieldId::Search);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(KitIcon::SlidersHorizontal)
                            .size(px(15.0))
                            .text_color(p.fg.opacity(0.75)),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.fg.opacity(0.78))
                            .child("Filtro rápido"),
                    ),
            );
        let (status_w, subject_w, sender_w, date_w) =
            self.list_column_widths(window_width);
        let columns = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(27.0))
            .pr(px(8.0))
            .flex_none()
            .bg(p.sidebar)
            .border_t_1()
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex_none()
                    .w(px(status_w))
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .pl(px(11.0))
                    .child(
                        Icon::new(KitIcon::ListTree)
                            .size(px(13.0))
                            .text_color(p.muted),
                    )
                    .child(
                        Icon::new(KitIcon::Star)
                            .size(px(13.0))
                            .text_color(p.muted),
                    )
                    .child(
                        Icon::new(KitIcon::Clock)
                            .size(px(13.0))
                            .text_color(p.muted),
                    ),
            )
            .child(self.column_header(
                "sort-subject",
                "Assunto",
                SortCol::Subject,
                subject_w,
                &p,
                cx,
            ))
            .child(self.column_header(
                "sort-sender",
                "Correspondentes",
                SortCol::Sender,
                sender_w,
                &p,
                cx,
            ))
            .child(self.column_header(
                "sort-date",
                "Data",
                SortCol::Date,
                date_w,
                &p,
                cx,
            ))
            .child(self.column_resize_handle(
                "col-resize-subject-sender",
                status_w + subject_w,
                ColResize::Sender,
                &p,
                cx,
            ))
            .child(self.column_resize_handle(
                "col-resize-sender-date",
                status_w + subject_w + sender_w,
                ColResize::Date,
                &p,
                cx,
            ));
        // Import belongs where it's needed: an Inbox that has never had mail.
        // With no account the welcome panel already offers import.
        let empty_inbox = self.search.is_empty()
            && total == 0
            && special_folder(&self.selected_folder) == Some(SpecialFolder::Inbox)
            && !self.profile.accounts.is_empty();
        let body: gpui::AnyElement = if self.metas.is_empty() {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .py(px(64.0))
                .child(
                    div()
                        .w(px(48.0))
                        .h(px(48.0))
                        .rounded_full()
                        .bg(p.soft)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(KitIcon::Inbox).text_color(p.muted)),
                )
                .child(
                    div()
                        .text_color(p.fg)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(if !self.search.is_empty() {
                            "Nenhum resultado"
                        } else if empty_inbox {
                            "Nenhuma mensagem ainda"
                        } else {
                            "Esta pasta está vazia"
                        }),
                )
                .child(
                    div()
                        .max_w(px(280.0))
                        .text_center()
                        .text_color(p.muted)
                        .text_xs()
                        .child(if !self.search.is_empty() {
                            "Tente outra pesquisa."
                        } else if empty_inbox {
                            "As novas mensagens aparecem aqui depois que a conta sincronizar. Se ela nunca sincronizou, confira a senha em Configurações › Contas."
                        } else {
                            ""
                        }),
                )
                .when(empty_inbox, |d| {
                    d.child(div().pt_2().child(Self::action_button(
                        "empty-sync",
                        KitIcon::RefreshCw,
                        "Sincronizar agora",
                        BtnStyle::Normal,
                        true,
                        cx,
                        |app, cx| app.start_sync(cx, true),
                    )))
                })
                .into_any_element()
        } else {
            // Virtualized: only visible rows are built (uniform row height).
            let list = gpui::uniform_list(
                "msg-list",
                self.rows.len(),
                cx.processor(|app, range: std::ops::Range<usize>, window, cx| {
                    let width = window.viewport_size().width.as_f32();
                    range
                        .map(|i| app.message_row(i, width, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.list_scroll)
            // definite height required: uniform_list paints only the
            // visible range of its own bounds, auto height collapses to 0
            .flex_1()
            .min_h_0()
            .w_full();
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(list)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .w_full()
            .flex_none()
            .h(px(height))
            .min_h_0()
            .bg(p.surface)
            .child(header)
            .child(columns)
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// iTIP invitation bar at the top of the reading pane: Accept /
    /// Tentative / Decline for a REQUEST, attendee responses for a REPLY,
    /// and calendar removal for a CANCEL of a known invitation.
    fn invitation_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let (inv, partstat) = {
            let c = self.reading_cache.as_ref()?;
            (c.invitation.clone()?, c.invite_partstat.clone())
        };
        let when = invite_when(inv.start, inv.end, inv.all_day);
        let where_ = if inv.location.is_empty() {
            String::new()
        } else {
            format!(" · {}", inv.location)
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap_2()
            .w_full()
            .min_w_0()
            .rounded_lg()
            .border_1()
            .border_color(p.accent.opacity(0.35))
            .bg(p.accent.opacity(0.06))
            .px(px(14.0))
            .py(px(12.0));
        match inv.method.as_str() {
            "REQUEST" => {
                let who = if inv.organizer.cn.is_empty() {
                    inv.organizer.email.clone()
                } else {
                    inv.organizer.cn.clone()
                };
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(KitIcon::CalendarDays).text_color(p.accent))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.fg)
                                .child(format!("{} invites you to “{}”", who, inv.summary)),
                        ),
                );
                col = col
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child(format!("{}{}", when, where_)),
                    )
                    .child({
                        let cur = partstat.unwrap_or_else(|| "NEEDS-ACTION".into());
                        let style = |want: &str| {
                            if cur == want {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Quiet
                            }
                        };
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .pt(px(2.0))
                            .child(Self::action_button(
                                "inv-accept",
                                KitIcon::CalendarDays,
                                "Accept",
                                style("ACCEPTED"),
                                true,
                                cx,
                                |app, cx| app.respond_invite("ACCEPTED", cx),
                            ))
                            .child(Self::action_button(
                                "inv-tentative",
                                KitIcon::Clock,
                                "Tentative",
                                style("TENTATIVE"),
                                true,
                                cx,
                                |app, cx| app.respond_invite("TENTATIVE", cx),
                            ))
                            .child(Self::action_button(
                                "inv-decline",
                                KitIcon::Trash,
                                "Decline",
                                style("DECLINED"),
                                true,
                                cx,
                                |app, cx| app.respond_invite("DECLINED", cx),
                            ))
                    });
            }
            "CANCEL" => {
                col = col
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(KitIcon::CalendarDays).text_color(p.muted))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .child(format!("“{}” was cancelled", inv.summary)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .pt(px(2.0))
                            .child(Self::action_button(
                                "inv-remove",
                                KitIcon::Trash,
                                "Remove from calendar",
                                BtnStyle::Quiet,
                                true,
                                cx,
                                |app, _cx| app.remove_invite_event(),
                            )),
                    );
            }
            "REPLY" => {
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(KitIcon::CalendarDays).text_color(p.accent))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.fg)
                                .child(format!("Responses to “{}”", inv.summary)),
                        ),
                );
                for a in &inv.attendees {
                    let who = if a.cn.is_empty() {
                        a.email.clone()
                    } else {
                        a.cn.clone()
                    };
                    col = col.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .text_xs()
                            .child(div().text_color(p.fg).child(who))
                            .child(div().text_color(p.muted).child(a.partstat.clone())),
                    );
                }
            }
            _ => return None,
        }
        Some(col.into_any_element())
    }

    /// iTIP reply: send METHOD:REPLY with `partstat` to the organizer,
    /// record the response, and (on ACCEPT) add the event to the default
    /// calendar.
    fn respond_invite(&mut self, partstat: &str, cx: &mut Context<Self>) {
        let Some(inv) = self
            .reading_cache
            .as_ref()
            .and_then(|c| c.invitation.clone())
        else {
            return;
        };
        let Some(msg) = self.message.clone() else {
            return;
        };
        // Prefer the attendee-matched account when it can actually send;
        // otherwise any account with SMTP.
        let account = self
            .profile
            .accounts
            .iter()
            .find(|a| {
                a.smtp.is_some()
                    && inv
                        .attendees
                        .iter()
                        .any(|t| t.email.eq_ignore_ascii_case(&a.email))
            })
            .or_else(|| self.profile.accounts.iter().find(|a| a.smtp.is_some()))
            .or_else(|| {
                self.profile.accounts.iter().find(|a| {
                    inv.attendees
                        .iter()
                        .any(|t| t.email.eq_ignore_ascii_case(&a.email))
                })
            })
            .cloned();
        let Some(account) = account else {
            self.set_status("No account to reply from");
            return;
        };
        let from = account.identity();
        let reply_ics = imip::build_reply(
            &inv,
            &from.email,
            from.name.as_deref(),
            partstat,
            bya_mime::now_unix(),
        );
        let mut c = ComposeMessage::default();
        c.from = from.clone();
        c.to = vec![MailAddress {
            name: if inv.organizer.cn.is_empty() {
                None
            } else {
                Some(inv.organizer.cn.clone())
            },
            email: inv.organizer.email.clone(),
        }];
        c.subject = if msg.subject.to_ascii_lowercase().starts_with("re:") {
            msg.subject.clone()
        } else {
            format!("Re: {}", msg.subject)
        };
        c.text_body = format!("{}: {}", partstat, inv.summary);
        c.attachments = vec![Attachment {
            filename: Some("invite.ics".into()),
            content_type: "text/calendar; method=REPLY".into(),
            data: reply_ics.into_bytes(),
            content_id: None,
            decoded_size: None,
            part_index: None,
        }];
        c.in_reply_to = msg.message_id.clone();
        if let Some(mid) = &msg.message_id {
            c.references = vec![mid.clone()];
        }
        let ts = bya_mime::now_unix();
        c.date = Some(ts);
        c.message_id = Some({
            use std::sync::atomic::{AtomicU64, Ordering};
            static INV_SEQ: AtomicU64 = AtomicU64::new(0);
            let ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            let seq = INV_SEQ.fetch_add(1, Ordering::Relaxed);
            bya_mime::make_message_id(
                ts,
                (ts as u64).wrapping_mul(0x9E3779B97F4A7C15)
                    ^ ns
                    ^ seq.rotate_left(17)
                    ^ (std::process::id() as u64).rotate_left(33),
                &account.email,
            )
        });
        let raw = bya_mime::build_message(&c);

        // Guards first: a recorded partstat or imported event must mean the
        // reply actually went out.
        if inv.organizer.email.is_empty() {
            self.set_status("Invitation has no organizer");
            return;
        }
        if account.smtp.is_none() {
            self.set_status("Account has no SMTP server configured");
            return;
        }
        if self.pending.is_some() {
            self.set_status("Busy — wait for the current operation to finish before replying");
            return;
        }

        let record = imip::InviteRecord {
            uid: inv.uid.clone(),
            method: inv.method.clone(),
            organizer: inv.organizer.email.clone(),
            organizer_cn: inv.organizer.cn.clone(),
            summary: inv.summary.clone(),
            location: inv.location.clone(),
            start: inv.start,
            end: inv.end,
            all_day: inv.all_day,
            partstat: partstat.to_string(),
            sequence: inv.sequence,
            message: format!("{}#{}", msg.folder, msg.id),
            updated: bya_mime::now_unix(),
        };
        let import_raw = (partstat == "ACCEPTED").then(|| inv.raw.clone());

        let store = self.store.clone();
        let profile_dir = self.profile_dir.clone();
        let (tx, rx) = channel::<PendingResult>();
        thread::spawn(move || {
            let text =
                match bya_app::send::send_message(&store, &profile_dir, &account, &c, &raw) {
                    Ok(sent) => {
                        let mut invites = imip::InviteStore::load(&profile_dir);
                        invites.upsert(record);
                        if let Some(ics) = import_raw {
                            let cal = CalendarStore::new(&profile_dir);
                            let def = cal.ensure_default();
                            let _ = cal.import_into(&def.id, &ics);
                        }
                        format!("OK: Sent — {}", sent.server_reply)
                    }
                    Err(e) => format!("ERR: {}", e),
                };
            let _ = tx.send(PendingResult {
                text,
                new_mail: Vec::new(),
                new_unread: Vec::new(),
                sync_errors: Vec::new(),
                synced_accounts: Vec::new(),
                notify: false,
            });
        });
        self.pending = Some(rx);
        self.pending_label = "Replying…".to_string();
        self.reading_cache = None;
        self.start_poll(cx);
    }

    /// iMIP cancel: drop the event from the calendar and forget the record.
    fn remove_invite_event(&mut self) {
        let Some(inv) = self
            .reading_cache
            .as_ref()
            .and_then(|c| c.invitation.clone())
        else {
            return;
        };
        let cal = CalendarStore::new(&self.profile_dir);
        let removed = cal.remove_event(&inv.uid);
        let mut invites = imip::InviteStore::load(&self.profile_dir);
        invites.remove(&inv.uid);
        self.reading_cache = None;
        self.set_status(if removed {
            "Removed from calendar"
        } else {
            "Invitation removed"
        });
    }
    fn fill_reader_more_menu(
        mut menu: gpui_kit::component::menu::PopupMenu,
        window: &mut Window,
        cx: &mut Context<gpui_kit::component::menu::PopupMenu>,
        app: gpui::WeakEntity<ByaMailApp>,
        st: ReaderMoreState,
    ) -> gpui_kit::component::menu::PopupMenu {
        use gpui_kit::component::menu::PopupMenuItem;
        let op_item = |label: &str, icon: KitIcon, op: &str| {
            let app = app.clone();
            let op = op.to_string();
            PopupMenuItem::new(label.to_string())
                .icon(Icon::new(icon))
                .on_click(move |_ev, _w, cx| {
                    let op = op.clone();
                    let _ = app.update(cx, move |app, cx| {
                        app.blur_fields();
                        app.act_selected(&op);
                        cx.notify();
                    });
                })
        };
        let reply_all = {
            let app = app.clone();
            PopupMenuItem::new("Responder a todos")
                .icon(Icon::new(KitIcon::ReplyAll))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.blur_fields();
                        app.compose_reply(true);
                        cx.notify();
                    });
                })
        };
        menu = menu
            .item(reply_all)
            .item(if st.unread {
                op_item("Marcar como lida", KitIcon::MailOpen, "read")
            } else {
                op_item("Marcar como não lida", KitIcon::Mail, "read")
            })
            .item(if st.flagged {
                op_item("Remover estrela", KitIcon::Star, "flag")
            } else {
                op_item("Adicionar estrela", KitIcon::Star, "flag")
            });
        {
            let app = app.clone();
            let tags = st.tag_items.clone();
            menu = menu.submenu("Etiquetas", window, cx, move |sub, _w, _cx| {
                ByaMailApp::fill_tag_menu(sub, app.clone(), tags.clone(), None)
            });
        }
        {
            let app = app.clone();
            let email = st.vip_email.clone();
            let color = st.vip_color.clone();
            menu = menu.submenu("VIP", window, cx, move |sub, _w, _cx| {
                ByaMailApp::fill_vip_menu(
                    sub,
                    app.clone(),
                    email.clone(),
                    color.clone(),
                    None,
                )
            });
        }
        if !st.targets.is_empty() {
            let targets = st.targets.clone();
            let move_app = app.clone();
            menu = menu.submenu("Mover para", window, cx, move |mut sub, _w, _cx| {
                for (folder, label) in &targets {
                    let app = move_app.clone();
                    let op = format!("move:{}", folder);
                    let folder_icon = folder_icon(folder);
                    sub = sub.item(
                        PopupMenuItem::new(label.clone())
                            .icon(Icon::new(folder_icon))
                            .on_click(move |_ev, _w, cx| {
                                let op = op.clone();
                                let _ = app.update(cx, move |app, cx| {
                                    app.blur_fields();
                                    app.act_selected(&op);
                                    cx.notify();
                                });
                            }),
                    );
                }
                sub
            });
        }
        if st.html_available {
            let app = app.clone();
            let show = st.show_source;
            menu = menu.separator().item(
                PopupMenuItem::new(if show {
                    "Ocultar código HTML"
                } else {
                    "Ver código HTML"
                })
                .icon(Icon::new(KitIcon::FileText))
                .on_click(move |_ev, _w, cx| {
                    let _ = app.update(cx, |app, cx| {
                        app.show_html_source = !show;
                        cx.notify();
                    });
                }),
            );
        }
        menu
    }

    /// Compact Thunderbird-style header actions: Reply, Forward, Archive,
    /// Spam, Delete, More (⋯) and Star. Labels collapse to icon + tooltip
    /// when the reading pane is narrow.
    fn reader_quick_actions(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let p = palette(cx);
        let msg = self.message.as_ref();
        let has = msg.is_some();
        let unread = msg.is_some_and(|m| m.is_unread());
        let flagged = msg.is_some_and(|m| m.flags.contains(Flags::FLAGGED));
        let in_junk = msg.is_some_and(|m| special_folder(&m.folder) == Some(SpecialFolder::Junk));
        let folder = msg.map(|m| m.folder.to_string()).unwrap_or_default();
        let (junk_label, junk_tip, junk_op) = if in_junk {
            ("Não é spam", "Marcar como não spam (⇧⌘J)", "notjunk")
        } else {
            ("Spam", "Marcar como spam (⇧⌘J)", "junk")
        };
        let lbl = |s: &'static str| if compact { "" } else { s };
        let (vip_email, vip_color) = match msg {
            Some(m) => {
                let found = m
                    .from
                    .iter()
                    .find_map(|a| self.vip_set.get(&a.email).map(|v| v.email.clone()))
                    .or_else(|| m.from.first().map(|a| a.email.clone()));
                let color = found
                    .as_deref()
                    .and_then(|e| self.vip_set.color_for(e))
                    .map(str::to_string);
                (found, color)
            }
            None => (None, None),
        };
        let more_state = ReaderMoreState {
            unread,
            flagged,
            html_available: msg.is_some_and(|m| m.html_body.is_some()),
            show_source: self.show_html_source,
            tag_items: self.tag_menu_items(msg.map(|m| m.tags.as_slice()).unwrap_or(&[])),
            targets: self
                .folders
                .iter()
                .filter(|f| !f.name.eq_ignore_ascii_case(&folder))
                .map(|f| (f.name.clone(), self.folder_display_name(&f.name)))
                .collect(),
            vip_email,
            vip_color,
        };
        let app = cx.weak_entity();
        let mut more = Button::new("rd-more")
            .xsmall()
            .h(px(25.0))
            .px(px(8.0))
            .rounded(px(5.0))
            .icon(Icon::new(KitIcon::Ellipsis).size(px(14.0)))
            .tooltip("Mais ações");
        if !compact {
            more = more.label("Mais");
        }
        let more = more
            .dropdown_menu(move |menu, window, cx| {
                Self::fill_reader_more_menu(menu, window, cx, app.clone(), more_state.clone())
            })
            .into_any_element();
        let star = Button::new("rd-flag")
            .ghost()
            .xsmall()
            .w(px(26.0))
            .h(px(26.0))
            .icon(
                Icon::new(if flagged {
                    KitIcon::StarFill
                } else {
                    KitIcon::Star
                })
                .size(px(17.0))
                .text_color(if flagged { p.warning } else { p.muted }),
            )
            .tooltip(if flagged {
                "Remover estrela (⇧⌘L)"
            } else {
                "Adicionar estrela (⇧⌘L)"
            })
            .disabled(!has)
            .on_click(cx.listener(|app, _ev, _w, cx| {
                app.act_selected("flag");
                cx.notify();
            }))
            .into_any_element();
        let mut out = vec![
            Self::compact_action_button(
                "rd-reply",
                KitIcon::Reply,
                lbl("Responder"),
                "Responder (⌘R)",
                has,
                cx,
                |app, _| app.compose_reply(false),
            ),
            Self::compact_action_button(
                "rd-forward",
                KitIcon::Forward,
                lbl("Encaminhar"),
                "Encaminhar (⇧⌘F)",
                has,
                cx,
                |app, _| app.compose_forward(),
            ),
            Self::compact_action_button(
                "rd-archive",
                KitIcon::Archive,
                lbl("Arquivar"),
                "Arquivar (⌃⌘A)",
                has,
                cx,
                |app, _| app.act_selected("archive"),
            ),
            Self::compact_action_button(
                "rd-junk",
                KitIcon::MailWarning,
                lbl(junk_label),
                junk_tip,
                has,
                cx,
                move |app, _| app.act_selected(junk_op),
            ),
            Self::compact_action_button(
                "rd-delete",
                KitIcon::Trash,
                lbl("Excluir"),
                "Excluir (⌫)",
                has,
                cx,
                |app, _| app.act_selected("delete"),
            ),
            more,
            star,
        ];
        out.shrink_to_fit();
        out
    }

    fn reading_pane(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let Some(msg) = self.message.as_ref() else {
            let mut col = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(p.canvas)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .px(px(32.0))
                .child(
                    div()
                        .w(px(72.0))
                        .h(px(72.0))
                        .rounded_full()
                        .bg(p.accent.opacity(0.1))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(KitIcon::MailOpen)
                                .size(px(30.0))
                                .text_color(p.accent),
                        ),
                );
            // First run: no account yet. Offer the two ways in: set up an
            // account, or bring existing mail over from Thunderbird.
            if self.profile.accounts.is_empty() {
                col = col
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child("Welcome to Bya Mail"),
                    )
                    .child(
                        div()
                            .max_w(px(360.0))
                            .text_center()
                            .text_sm()
                            .text_color(p.muted)
                            .child("Add an account to send and receive mail, or bring your mail over from Thunderbird."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .pt_2()
                            .child(Self::action_button(
                                "welcome-add",
                                KitIcon::Plus,
                                "Add Account…",
                                BtnStyle::Primary,
                                true,
                                cx,
                                |app, _cx| app.open_add_account(),
                            ))
                            .child(Self::action_button(
                                "welcome-import",
                                KitIcon::Download,
                                "Import from Thunderbird…",
                                BtnStyle::Normal,
                                true,
                                cx,
                                |app, _cx| app.import_mailboxes(),
                            )),
                    );
            } else {
                col = col.child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg)
                        .child("No message selected"),
                );
            }
            return col.into_any_element();
        };

        // Header identity: the sender's name leads, the address follows
        // muted; recipients show their display name (or bare address), and
        // every address in De/Para/Cc is clickable to copy it.
        let (from_name, from_email) = match msg.from.first() {
            Some(a) => match a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                Some(n) => (n.to_string(), a.email.clone()),
                None => (a.email.clone(), String::new()),
            },
            None => ("(unknown sender)".to_string(), String::new()),
        };
        let when = date_friendly(msg.date.or(msg.internal_date));

        // Inner reading-pane width in px: viewport minus rail, folder pane,
        // message list and body padding (28*2). Subject and body are
        // laid out by rich text views themselves.
        let vw = window.viewport_size().width.as_f32();
        let pane_inner_px = if self.is_message_window {
            (vw - 48.0).max(160.0)
        } else {
            (vw - RAIL_W - self.sidebar_width(vw) - 40.0).max(160.0)
        };
        // Build the display body once per message and the wrapped subject
        // once per width (bucketed to 10px so resizes do not rewrap every
        // frame); HTML source is capped at 64 KiB.
        let width_bucket = (pane_inner_px / 10.0) as i32;
        let stale = self
            .reading_cache
            .as_ref()
            .map(|c| c.folder != msg.folder || c.id != msg.id || c.width_bucket != width_bucket)
            .unwrap_or(true);
        if stale {
            let subject_text = if msg.subject.is_empty() {
                "(no subject)".to_string()
            } else {
                msg.subject.clone()
            };
            let (html, html_truncated) = match &msg.html_body {
                Some(h) => {
                    let mut end = h.len().min(HTML_SOURCE_CAP);
                    while end > 0 && !h.is_char_boundary(end) {
                        end -= 1;
                    }
                    (
                        Some(SharedString::from(h[..end].to_string())),
                        end < h.len(),
                    )
                }
                None => (None, false),
            };
            let same_msg = self
                .reading_cache
                .as_ref()
                .filter(|c| c.folder == msg.folder && c.id == msg.id);
            // First text/calendar attachment that parses as an iTIP
            // invitation, plus the local response recorded for it.
            let invitation = msg.attachments.iter().enumerate().find_map(|(idx, att)| {
                let ct = att.content_type.to_ascii_lowercase();
                let named_ics = att
                    .filename
                    .as_deref()
                    .map(|f| f.to_ascii_lowercase().ends_with(".ics"))
                    .unwrap_or(false);
                if !ct.starts_with("text/calendar") && !named_ics {
                    return None;
                }
                let data = if att.is_lazy() {
                    match self.store.read_attachment(&msg.folder, &msg.id, idx) {
                        Ok(a) => a,
                        Err(_) => return None,
                    }
                } else {
                    att.clone()
                };
                imip::parse_invitation(&String::from_utf8_lossy(&data.data)).ok()
            });
            let invite_partstat = invitation.as_ref().and_then(|inv| {
                imip::InviteStore::load(&self.profile_dir)
                    .get(&inv.uid)
                    .map(|r| r.partstat.clone())
            });
            let (body_html, web_html, remote_urls, web_rev) = match same_msg {
                Some(c) => (
                    c.body_html.clone(),
                    c.web_html.clone(),
                    c.remote_urls.clone(),
                    c.web_rev,
                ),
                None => {
                    let remote = self
                        .remote
                        .as_ref()
                        .filter(|r| r.folder == msg.folder && r.id == msg.id)
                        .map(|r| &r.images);
                    let urls = html_view::select_html(
                        msg.html_body.as_deref(),
                        self.settings.body_as_plain_text,
                    )
                    .map(html_view::remote_image_urls)
                    .unwrap_or_default();
                    let (display, web) = build_body_html(
                        &self.store,
                        msg,
                        remote,
                        self.settings.body_as_plain_text,
                    );
                    self.reading_build_gen = self.reading_build_gen.wrapping_add(1);
                    (
                        SharedString::from(display),
                        web.map(SharedString::from),
                        std::sync::Arc::new(urls),
                        self.reading_build_gen,
                    )
                }
            };
            self.reading_cache = Some(ReadingCache {
                folder: msg.folder.clone(),
                id: msg.id.clone(),
                width_bucket,
                body_html,
                web_html,
                web_rev,
                remote_urls,
                // Selectable rich text so the subject can be copied; the
                // view wraps it to the pane itself.
                subject: SharedString::from(format!("<p>{}</p>", escape_html(&subject_text))),
                html,
                html_truncated,
                invitation,
                invite_partstat,
            });
        }
        let subject_cached = self
            .reading_cache
            .as_ref()
            .map(|c| c.subject.clone())
            .unwrap_or_default();
        let web_html = self
            .reading_cache
            .as_ref()
            .and_then(|c| c.web_html.clone());
        let show_web = webview::SUPPORTED && web_html.is_some();
        if let Some(html) = web_html.as_ref().filter(|_| show_web) {
            let loading = self.remote.as_ref().is_some_and(|r| {
                r.folder == msg.folder && r.id == msg.id && r.loading
            });
            let rev = self.reading_cache.as_ref().map(|c| c.web_rev).unwrap_or(0);
            let key = if loading {
                format!("{}:{}:loading", msg.folder, msg.id)
            } else {
                format!("{}:{}:{}", msg.folder, msg.id, rev)
            };
            self.webview
                .show_html(window, html, &key, self.web_links.clone());
            self.web_shown = true;
        }
        let mut body_col = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(2.0))
            .text_sm()
            .text_color(p.fg)
            .line_height(px(22.0))
            .when(show_web, |d| d.flex_1().min_h_0());
        if let Some(bar) = self.invitation_bar(&p, cx) {
            body_col = body_col.child(bar);
        }
        if let Some(banner) = self.remote_images_banner(msg, &p, cx) {
            body_col = body_col.child(banner);
        }
        if show_web {
            let web = self.webview.clone();
            let slot = div()
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first() {
                        web.set_bounds(*b);
                    }
                })
                .child(div().w_full().flex_1().min_h_0());
            body_col = body_col.child(slot);
        } else {
            let body_html = self
                .reading_cache
                .as_ref()
                .map(|c| c.body_html.clone())
                .unwrap_or_default();
            let mailto = self.pending_mailto.clone();
            let body_view = gpui_base::TextView::html(
                gpui::ElementId::Name(SharedString::from(format!(
                    "body-{}-{}",
                    msg.folder, msg.id
                ))),
                body_html,
            )
            .selectable(true)
            .style(
                gpui_base::TextViewStyle::from_theme(&gpui_base::Theme::global(cx))
                    .with_foreground(p.fg)
                    .with_muted_foreground(p.muted)
                    .with_border(p.border)
                    .with_link(p.accent),
            )
            .on_link_click(move |url, _ev, window, cx| {
                let url = url.trim();
                if url.len() > 7 && url[..7].eq_ignore_ascii_case("mailto:") {
                    if let Ok(mut slot) = mailto.lock() {
                        *slot = Some(url[7..].to_string());
                    }
                    window.refresh();
                } else if is_openable_url(url) {
                    cx.open_url(url);
                }
            });
            body_col = body_col.child(div().w_full().min_w_0().child(body_view));
        }
        if !msg.attachments.is_empty() {
            let mut grid = div().flex().flex_row().flex_wrap().gap_2();
            for (att_idx, att) in msg.attachments.iter().enumerate() {
                grid = grid.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .w(px(280.0))
                        .rounded_lg()
                        .border_1()
                        .border_color(p.border)
                        .px(px(12.0))
                        .py(px(10.0))
                        .child(
                            div()
                                .w(px(36.0))
                                .h(px(36.0))
                                .flex_none()
                                .rounded_md()
                                .bg(p.accent.opacity(0.12))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(KitIcon::Paperclip).text_color(p.accent)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.fg)
                                        .child(
                                            att.filename
                                                .clone()
                                                .unwrap_or_else(|| "(unnamed)".into()),
                                        ),
                                )
                                .child(div().truncate().text_xs().text_color(p.muted).child(
                                    format!("{} · {}", att.content_type, fmt_size(att.size())),
                                )),
                        )
                        .child(self.icon_button(
                            SharedString::from(format!("att-save-{}", att_idx)),
                            KitIcon::Download,
                            "Save…",
                            true,
                            cx,
                            move |app, _cx| app.save_attachment(att_idx),
                        )),
                );
            }
            body_col = body_col
                .child(
                    div()
                        .flex_none()
                        .pt(px(20.0))
                        .pb(px(6.0))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.muted)
                        .child(format!(
                            "{} ATTACHMENT{}",
                            msg.attachments.len(),
                            if msg.attachments.len() == 1 { "" } else { "S" }
                        )),
                )
                .child(grid);
        }
        // View › HTML Source (⌥⌘U) shows the source under the message.
        if msg.html_body.is_some() && (!show_web || self.show_html_source) {
            let show = self.show_html_source;
            let mut wrap = div()
                .id("html-source-wrap")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap_2()
                .pt(px(16.0))
                .when(show_web, |d| d.max_h(px(160.0)).overflow_y_scroll());
            if show {
                if let Some(cache) = self.reading_cache.as_ref() {
                    if let Some(html) = &cache.html {
                        wrap = wrap.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .rounded_lg()
                                .bg(p.soft)
                                .p_3()
                                .text_xs()
                                .text_color(p.muted)
                                .whitespace_normal()
                                .child(html.clone()),
                        );
                    }
                    if cache.html_truncated {
                        wrap = wrap.child(
                            div()
                                .text_xs()
                                .text_color(p.muted)
                                .child("(HTML source truncated to the first 64 KB)"),
                        );
                    }
                }
            }
            body_col = body_col.child(wrap);
        }

        let reader_w = if self.is_message_window {
            (vw - 6.0).max(240.0)
        } else {
            (vw - RAIL_W - self.sidebar_width(vw) - 6.0).max(240.0)
        };
        let compact_actions = reader_w < 620.0;
        let quick_actions = self.reader_quick_actions(compact_actions, cx);
        let header_label = |text: &str| {
            div()
                .w(px(52.0))
                .flex_none()
                .text_size(px(11.5))
                .text_color(p.muted)
                .child(text.to_string())
        };
        let account_label = self.account_label_for_folder(&msg.folder);
        // Sender identity: click copies the bare address right away, with
        // the inline "✓ Copiado" swap + status-bar confirmation.
        let from_addr_source = if !from_email.is_empty() {
            from_email.as_str()
        } else {
            from_name.as_str()
        };
        let from_copyable = extract_email(from_addr_source);
        let from_copied = from_copyable
            .as_deref()
            .is_some_and(|e| self.copied_recently(e));
        let sender_hover = p.accent.opacity(0.12);
        let mut from_name_el = div()
            .id("copy-from-name")
            .flex_none()
            .max_w(px(220.0))
            .truncate()
            .px(px(4.0))
            .py(px(1.0))
            .mx(px(-4.0))
            .rounded(px(4.0))
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if from_copied { p.success } else { p.fg })
            .child(if from_copied && from_email.is_empty() {
                "✓ Copiado".to_string()
            } else {
                from_name.clone()
            });
        if let Some(email) = from_copyable.clone() {
            from_name_el = from_name_el
                .cursor_pointer()
                .hover(move |s| s.bg(sender_hover))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.copy_address(&email, cx);
                }));
        }
        let mut from_email_el = div()
            .id("copy-from-email")
            .min_w_0()
            .truncate()
            .px(px(4.0))
            .py(px(1.0))
            .mx(px(-4.0))
            .rounded(px(4.0))
            .text_size(px(11.0))
            .font_weight(if from_copied {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if from_copied { p.success } else { p.muted })
            .child(if from_copied {
                "✓ Copiado".to_string()
            } else {
                from_email.clone()
            });
        if let Some(email) = from_copyable {
            from_email_el = from_email_el
                .cursor_pointer()
                .hover(move |s| s.bg(sender_hover))
                .on_click(cx.listener(move |app, _ev, _w, cx| {
                    cx.stop_propagation();
                    app.copy_address(&email, cx);
                }));
        }
        let vip_badge = self.vip_for_message(msg).map(|(email, color)| {
            let tip: SharedString = format!("Remetente VIP: {} — nunca vai para Spam", email).into();
            div()
                .id(SharedString::from(format!("vip-badge-{}", msg.id)))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .flex_none()
                .px(px(7.0))
                .py(px(1.5))
                .rounded_full()
                .bg(color.opacity(0.16))
                .border_1()
                .border_color(color.opacity(0.55))
                .child(Icon::new(KitIcon::StarFill).size(px(10.0)).text_color(color))
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg)
                        .child("VIP"),
                )
                .tooltip(move |w, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx)
                })
                .into_any_element()
        });
        let header_col = div()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .px(px(18.0))
            .pt(px(6.0))
            .pb(px(7.0))
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .min_h(px(28.0))
                    .child(header_label("De"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(from_name_el)
                            .child(from_email_el)
                            .children(vip_badge),
                    )
                    .children(quick_actions),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(header_label("Para"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_x(px(4.0))
                            .gap_y(px(2.0))
                            .children(self.recipient_elems(&msg.to, "to", cx)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.muted)
                                    .child(account_label),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.muted)
                                    .child(when),
                            ),
                    ),
            )
            .when(!msg.cc.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(header_label("Cc"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_x(px(4.0))
                                .gap_y(px(2.0))
                                .children(self.recipient_elems(&msg.cc, "cc", cx)),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(6.0))
                    .pt(px(1.0))
                    .child(header_label("Assunto"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child(
                                gpui_base::TextView::html(
                                    gpui::ElementId::Name(SharedString::from(format!(
                                        "subject-{}-{}",
                                        msg.folder, msg.id
                                    ))),
                                    subject_cached,
                                )
                                .selectable(true),
                            ),
                    ),
            )
            .when_some(self.tag_line(&msg.tags, p.fg), |d, tags| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .pt(px(1.0))
                        .child(header_label("Etiquetas"))
                        .child(tags),
                )
            });
        let reader_body = if show_web {
            div()
                .w_full()
                .min_w_0()
                .flex_1()
                .min_h_0()
                .bg(p.canvas)
                .flex()
                .flex_col()
                .items_center()
                .px(px(24.0))
                .py(px(18.0))
                .child(
                    div()
                        .w_full()
                        .max_w(px(760.0))
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.border)
                        .rounded(px(6.0))
                        .px(px(28.0))
                        .py(px(22.0))
                        .shadow_sm()
                        .child(body_col),
                )
                .into_any_element()
        } else {
            div()
                .id("reading-scroll")
                .track_scroll(&self.reading_scroll)
                .overflow_y_scroll()
                .overflow_x_hidden()
                .w_full()
                .min_w_0()
                .flex_1()
                .min_h_0()
                .bg(p.canvas)
                .flex()
                .justify_center()
                .items_start()
                .px(px(24.0))
                .py(px(18.0))
                .child(
                    div()
                        .w_full()
                        .max_w(px(760.0))
                        .flex_none()
                        .bg(p.surface)
                        .border_1()
                        .border_color(p.border)
                        .rounded(px(6.0))
                        .px(px(28.0))
                        .py(px(22.0))
                        .shadow_sm()
                        .child(body_col),
                )
                .into_any_element()
        };
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(p.surface)
            .flex()
            .flex_col()
            .child(header_col)
            .child(reader_body)
            .into_any_element()
    }

    fn status_bar(&self, p: &Palette) -> gpui::AnyElement {
        let sending = self.send_rx.is_some();
        let busy = self.pending.is_some() || sending;
        let (dot, text) = if let Some((addr, _)) = &self.copy_notice {
            (
                p.success,
                format!("Endereço copiado para a área de transferência: {addr}"),
            )
        } else if sending {
            (p.warning, "Sending…".to_string())
        } else if self.pending.is_some() && self.pending_label == "Get Messages…" {
            let active: Vec<String> = self
                .syncing_accounts
                .iter()
                .map(|(_, name)| name.clone())
                .collect();
            let next: Vec<String> = self
                .sync_queue
                .iter()
                .map(|(_, name)| name.clone())
                .collect();
            let idle_queued: Vec<String> = self
                .pending_idle_accounts
                .iter()
                .map(|id| {
                    self.profile
                        .accounts
                        .iter()
                        .find(|a| &a.id == id)
                        .map(account_display_label)
                        .unwrap_or_else(|| id.clone())
                })
                .collect();
            (
                p.warning,
                format_sync_status(&active, self.sync_progress, &next, &idle_queued),
            )
        } else if busy {
            (
                p.warning,
                format!("{}  {}", self.pending_label, self.status),
            )
        } else {
            (p.success, self.status.clone())
        };
        let folder_label = if self.view == AppView::Mail {
            self.folder_display_name(&self.selected_folder)
        } else {
            "Calendar".to_string()
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px(px(12.0))
            .h(px(23.0))
            .flex_none()
            .bg(p.canvas)
            .border_t_1()
            .border_color(p.border)
            .text_size(px(11.0))
            .text_color(p.muted)
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .rounded_full()
                    .flex_none()
                    .bg(dot),
            )
            .child(div().flex_1().min_w_0().truncate().child(text))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(folder_label),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------ overlays
    fn overlay_shell(
        &self,
        title: &str,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
        content: gpui::AnyElement,
    ) -> gpui::AnyElement {
        self.overlay_shell_with_footer(title, width, height, cx, content, None)
    }

    /// `overlay_shell` with an action bar pinned below the scroll area, so
    /// a dialog's commit buttons stay visible however long its body is.
    fn overlay_shell_with_footer(
        &self,
        title: &str,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
        content: gpui::AnyElement,
        footer: Option<gpui::AnyElement>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        div()
            .id("overlay-backdrop")
            .absolute()
            .inset_0()
            // Modal: pointer and scroll-wheel events stop here instead of
            // also reaching the mail list or panes behind the dialog.
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0.0, 0.0, 0.0, 0.4))
            .on_click(cx.listener(|app, _ev, _w, cx| {
                // Clicking the dimmed backdrop closes light dialogs (not compose).
                if app.compose.is_none() {
                    app.close_top_overlay();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("overlay-panel")
                    .flex()
                    .flex_col()
                    .w(px(width))
                    .max_h(px(height))
                    .h(px(height))
                    .rounded(px(14.0))
                    .bg(p.surface)
                    .text_color(p.fg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_2xl()
                    .overflow_hidden()
                    // Swallow clicks so they don't reach the backdrop.
                    .on_click(|_ev, _w, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .pl(px(22.0))
                            .pr(px(12.0))
                            .h(px(54.0))
                            .flex_none()
                            .border_b_1()
                            .border_color(p.border)
                            .child(
                                div()
                                    .flex_1()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.to_string()),
                            )
                            .child(
                                Button::new("overlay-close")
                                    .ghost()
                                    .icon(Icon::new(KitIcon::X))
                                    .tooltip("Close (Esc)")
                                    .on_click(cx.listener(|app, _ev, _window, cx| {
                                        if app.compose.is_some() {
                                            app.close_compose(cx);
                                        } else {
                                            app.close_top_overlay();
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("overlay-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.overlay_scroll)
                            .child(content),
                    )
                    .when_some(footer, |panel, footer| {
                        panel.child(
                            div()
                                .flex_none()
                                .px_5()
                                .py_3()
                                .border_t_1()
                                .border_color(p.border)
                                .child(footer),
                        )
                    }),
            )
            .into_any_element()
    }

    fn compose_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let Some(state) = self.compose.as_ref() else {
            return div().into_any_element();
        };
        let busy = self.send_rx.is_some();

        let mut from_row = div().flex().flex_row().items_center().gap_2();
        if self.profile.accounts.len() <= 1 {
            let label = self
                .profile
                .accounts
                .first()
                .map(|a| format!("{} <{}>", a.name, a.email))
                .unwrap_or_else(|| "(no account)".into());
            from_row = from_row.child(div().text_sm().text_color(p.fg).child(label));
        } else {
            for a in &self.profile.accounts {
                let aid = a.id.clone();
                let label = format!("{} <{}>", a.name, a.email);
                let id = SharedString::from(format!("from-{}", a.id));
                from_row = from_row.child(self.chip(
                    id,
                    &label,
                    state.account_id == a.id,
                    cx,
                    move |app, _cx| {
                        if let Some(c) = &mut app.compose {
                            c.account_id = aid.clone();
                        }
                    },
                ));
            }
        }

        let mut body = div().flex().flex_col().gap_3().p_5();
        body = body
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    // Same label lane as `field_row`, so From, To, Cc,
                    // Bcc and Subject share one leading spine.
                    .child(
                        div()
                            .w(px(120.0))
                            .flex_none()
                            .text_sm()
                            .text_color(p.muted)
                            .child("From:"),
                    )
                    .child(from_row),
            )
            .child(self.field_row("To:", FieldId::ComposeTo, "compose-to", cx));
        if state.show_bcc {
            body = body
                .child(self.field_row("Cc:", FieldId::ComposeCc, "compose-cc", cx))
                .child(self.field_row("Bcc:", FieldId::ComposeBcc, "compose-bcc", cx));
        } else {
            // "Bcc" reveals its row from the end of the Cc row (Apple Mail).
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.field_row(
                        "Cc:",
                        FieldId::ComposeCc,
                        "compose-cc",
                        cx,
                    )))
                    .child(
                        Button::new("compose-show-bcc")
                            .ghost()
                            .label("Bcc")
                            .tooltip("Add a Bcc field")
                            .on_click(cx.listener(|app, _ev, _w, cx| {
                                if let Some(c) = &mut app.compose {
                                    c.show_bcc = true;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        let templates = load_templates(&self.profile_dir);
        if !templates.is_empty() {
            let mut row = div().flex().flex_row().items_center().gap_3().child(
                div()
                    .w(px(120.0))
                    .flex_none()
                    .text_sm()
                    .text_color(p.muted)
                    .child("Template:"),
            );
            for t in &templates {
                let tmpl = t.clone();
                row = row.child(self.button(
                    SharedString::from(format!("compose-template-{}", t.name)),
                    &t.name,
                    BtnStyle::Quiet,
                    true,
                    cx,
                    move |app, _cx| {
                        if let Some(c) = &mut app.compose {
                            c.apply_template(&tmpl);
                        }
                    },
                ));
            }
            body = body.child(row);
        }
        body = body
            .child(self.field_row("Subject:", FieldId::ComposeSubject, "compose-subject", cx))
            .child(div().h(px(1.0)).bg(p.border).my(px(2.0)))
            .child(self.text_input(FieldId::ComposeBody, "compose-body", true, cx));

        if !state.attachments.is_empty() {
            body = body.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child("Attachments"),
            );
            for (i, att) in state.attachments.iter().enumerate() {
                let idx = i;
                let id = SharedString::from(format!("compose-att-remove-{}", i));
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .bg(p.soft)
                        .px(px(12.0))
                        .py(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(p.fg)
                                .child(format!(
                                    "{} ({} bytes)",
                                    att.filename().unwrap_or("(unnamed)"),
                                    att.size()
                                )),
                        )
                        .child(self.button(
                            id,
                            "Remove",
                            BtnStyle::Danger,
                            true,
                            cx,
                            move |app, _cx| {
                                if let Some(c) = &mut app.compose {
                                    if idx < c.attachments.len() {
                                        c.attachments.remove(idx);
                                    }
                                }
                            },
                        )),
                );
            }
        }
        if !state.error.is_empty() {
            body = body.child(
                div()
                    .rounded_md()
                    .bg(p.danger_bg)
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_sm()
                    .text_color(p.danger)
                    .child(state.error.clone()),
            );
        }
        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                Button::new("compose-send")
                    .primary()
                    .label(if busy { "Sending…" } else { "Send" })
                    .loading(busy)
                    .disabled(busy)
                    .tooltip("Send (⌘↩)")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        app.compose_action(ComposeAction::Send, cx);
                        cx.notify();
                    })),
            )
            .child(self.button(
                "compose-draft",
                "Save Draft",
                BtnStyle::Normal,
                true,
                cx,
                |app, cx| app.compose_action(ComposeAction::Draft, cx),
            ))
            .child(self.button(
                "compose-later",
                "Send Later",
                BtnStyle::Normal,
                true,
                cx,
                |app, cx| app.compose_action(ComposeAction::Later, cx),
            ))
            .child(
                Button::new("compose-attach")
                    .ghost()
                    .icon(Icon::new(KitIcon::Paperclip))
                    .label("Attach…")
                    .on_click(cx.listener(|app, _ev, _w, cx| {
                        if let Some(paths) = rfd::FileDialog::new().pick_files() {
                            if let Some(c) = &mut app.compose {
                                for p in paths {
                                    c.attachments.push(ComposeAttachment::from_path(p));
                                }
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(self.button(
                "compose-discard",
                "Discard",
                BtnStyle::Danger,
                true,
                cx,
                |app, _cx| {
                    app.compose = None;
                    app.set_status("Compose discarded");
                },
            ));
        self.overlay_shell_with_footer(
            "New Message",
            760.0,
            680.0,
            cx,
            body.into_any_element(),
            Some(footer.into_any_element()),
        )
    }

    fn addressbook_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let mut body = div().flex().flex_col().gap_3().p_5();
        body = body
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().text_color(p.muted).child("Search:"))
                    .child(div().w(px(240.0)).child(self.text_input(
                        FieldId::AddrSearch,
                        "addr-search",
                        false,
                        cx,
                    )))
                    .child(self.button(
                        "addr-import",
                        "Import vCard…",
                        BtnStyle::Normal,
                        true,
                        cx,
                        |app, _cx| {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("vCard", &["vcf"])
                                .pick_file()
                            {
                                if let Ok(text) = std::fs::read_to_string(&path) {
                                    let contacts = AddressBook::from_vcard(&text);
                                    let n = contacts.len();
                                    for c in contacts {
                                        app.address_book.upsert(c);
                                    }
                                    let _ = app.address_book.save(&app.profile_dir.clone());
                                    app.set_status(format!("Imported {} contacts", n));
                                }
                            }
                        },
                    ))
                    .child(self.button(
                        "addr-reload",
                        "Atualizar dos e-mails",
                        BtnStyle::Normal,
                        true,
                        cx,
                        |app, cx| app.start_contacts_harvest(cx),
                    ))
                    .child(self.button(
                        "addr-export",
                        "Export vCard…",
                        BtnStyle::Normal,
                        true,
                        cx,
                        |app, _cx| {
                            if let Some(path) = rfd::FileDialog::new()
                                .set_file_name("addressbook.vcf")
                                .save_file()
                            {
                                let _ = std::fs::write(&path, app.address_book.to_vcard());
                                app.set_status("Address book exported");
                            }
                        },
                    )),
            )
            .child(div().h(px(1.0)).bg(p.border));
        let mut contacts: Vec<&Contact> = if self.addr_search.trim().is_empty() {
            self.address_book.contacts.iter().collect()
        } else {
            self.address_book.search(&self.addr_search)
        };
        contacts.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.emails.cmp(&b.emails))
        });
        body = body.child(
            div()
                .text_xs()
                .text_color(p.muted)
                .child(format!("{} contato(s)", contacts.len())),
        );
        if contacts.is_empty() {
            body = body.child(div().text_sm().text_color(p.muted).child(
                "Nenhum contato ainda. Os contatos são criados automaticamente a partir dos remetentes dos seus e-mails (exceto spam).",
            ));
        }
        for c in contacts {
            let mut row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .py(px(4.0))
                .border_b_1()
                .border_color(p.border)
                .child(self.avatar(&c.name, 30.0))
                .child(
                    div()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg)
                        .child(c.name.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(p.muted)
                        .child(c.emails.join(", ")),
                );
            if !c.phones.is_empty() {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .child(format!("tel {}", c.phones.join(", "))),
                );
            }
            if let Some(email) = c.emails.first().cloned() {
                row = row.child(div().flex_1()).child(self.button(
                    SharedString::from(format!("addr-remove-{email}")),
                    "Remover",
                    BtnStyle::Quiet,
                    true,
                    cx,
                    move |app, _cx| {
                        if app.address_book.suppress_email(&email) {
                            let _ = app.address_book.save(&app.profile_dir);
                            app.set_status("Contato removido");
                        }
                    },
                ));
            }
            body = body.child(row);
        }
        body = body
            .child(div().h(px(1.0)).bg(p.border))
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child("Add contact"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().flex_1().child(self.text_input(
                        FieldId::ContactName,
                        "contact-name",
                        false,
                        cx,
                    )))
                    .child(div().flex_1().child(self.text_input(
                        FieldId::ContactEmail,
                        "contact-email",
                        false,
                        cx,
                    )))
                    .child(div().flex_1().child(self.text_input(
                        FieldId::ContactPhone,
                        "contact-phone",
                        false,
                        cx,
                    )))
                    .child(self.button(
                        "contact-add",
                        "Add",
                        BtnStyle::Primary,
                        true,
                        cx,
                        |app, _cx| {
                            if !app.contact_email.trim().is_empty() {
                                app.address_book.upsert(Contact {
                                    id: String::new(),
                                    name: if app.contact_name.trim().is_empty() {
                                        app.contact_email.clone()
                                    } else {
                                        app.contact_name.trim().to_string()
                                    },
                                    emails: vec![app.contact_email.trim().to_string()],
                                    phones: if app.contact_phone.trim().is_empty() {
                                        vec![]
                                    } else {
                                        vec![app.contact_phone.trim().to_string()]
                                    },
                                    org: None,
                                    notes: None,
                                });
                                let _ = app.address_book.save(&app.profile_dir.clone());
                                app.set_status("Contact saved");
                                app.contact_name.clear();
                                app.contact_email.clear();
                                app.contact_phone.clear();
                            }
                        },
                    )),
            );
        self.overlay_shell("Address Book", 680.0, 600.0, cx, body.into_any_element())
    }

    fn toggle_row(
        &self,
        id: &'static str,
        label: &str,
        desc: &str,
        value: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut ByaMailApp, &mut Context<ByaMailApp>) + 'static,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .rounded_lg()
            .px(px(12.0))
            .py(px(9.0))
            .hover(|s| s.bg(p.hover))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.0))
                    .child(div().text_sm().text_color(p.fg).child(label.to_string()))
                    .when(!desc.is_empty(), |d| {
                        d.child(div().text_xs().text_color(p.muted).child(desc.to_string()))
                    }),
            )
            .child(Switch::new(id).checked(value).on_change(cx.listener(
                move |app, _checked, _window, cx| {
                    f(app, cx);
                    cx.notify();
                },
            )))
            .into_any_element()
    }

    fn settings_section(p: &Palette, title: &str) -> gpui::AnyElement {
        div()
            .pt(px(6.0))
            .pb(px(2.0))
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.fg)
            .child(title.to_string())
            .into_any_element()
    }

    /// Default background-sync interval picker with "Apply to all" button.
    fn sync_interval_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let current = self.settings.sync_interval_minutes;
        let has_accounts = !self.profile.accounts.is_empty();
        let mut chips = div().flex().flex_row().flex_wrap().items_center().gap(px(6.0));
        for (minutes, label) in [
            (0u32, "Off"),
            (1, "1 min"),
            (2, "2 min"),
            (5, "5 min"),
            (10, "10 min"),
            (15, "15 min"),
            (30, "30 min"),
            (60, "60 min"),
        ] {
            let id = SharedString::from(format!("sync-interval-{}", minutes));
            chips = chips.child(
                self.chip(id, label, current == minutes, cx, move |app, cx| {
                    app.set_sync_interval(minutes, cx)
                }),
            );
        }
        chips = chips.child(
            div().pl(px(4.0)).child(
                self.button(
                    "sync-interval-apply-all",
                    "Apply to all",
                    BtnStyle::Normal,
                    has_accounts,
                    cx,
                    |app, cx| app.apply_sync_interval_to_all(cx),
                ),
            ),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(9.0))
            .rounded_lg()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.fg)
                            .child("Default sync interval"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Applies to every account using the default. Click \"Apply to all\" to reset custom per-account intervals to this value."),
                    ),
            )
            .child(chips)
            .into_any_element()
    }

    fn per_account_sync_rows(&self, p: &Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(Self::settings_section(p, "Per-account intervals"));
        let default_label = fmt_sync_interval(self.settings.sync_interval_minutes);
        for acct in &self.profile.accounts {
            let override_val = self.settings.account_sync_intervals.get(&acct.id).copied();
            let subtitle = match override_val {
                None => format!("Using default ({})", default_label),
                Some(m) => format!("Custom: {}", fmt_sync_interval(m)),
            };
            let title = if acct.name.is_empty() || acct.name == acct.email {
                acct.email.clone()
            } else {
                format!("{} ({})", acct.name, acct.email)
            };
            let mut chips = div().flex().flex_row().flex_wrap().items_center().gap(px(4.0));
            let acct_id_default = acct.id.clone();
            chips = chips.child(self.chip(
                SharedString::from(format!("acct-sync-{}-default", acct.id)),
                "Default",
                override_val.is_none(),
                cx,
                move |app, cx| app.set_account_sync_interval(acct_id_default.clone(), None, cx),
            ));
            for (minutes, label) in [
                (0u32, "Off"),
                (1, "1m"),
                (2, "2m"),
                (5, "5m"),
                (10, "10m"),
                (15, "15m"),
                (30, "30m"),
                (60, "60m"),
            ] {
                let acct_id = acct.id.clone();
                chips = chips.child(self.chip(
                    SharedString::from(format!("acct-sync-{}-{}", acct.id, minutes)),
                    label,
                    override_val == Some(minutes),
                    cx,
                    move |app, cx| {
                        app.set_account_sync_interval(acct_id.clone(), Some(minutes), cx)
                    },
                ));
            }
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded_lg()
                    .hover(|s| s.bg(p.hover))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(p.fg)
                                    .child(title),
                            )
                            .child(div().text_xs().text_color(p.muted).child(subtitle)),
                    )
                    .child(chips),
            );
        }
        col.into_any_element()
    }

    /// Segmented tab bar shared across all Settings panes.
    fn settings_tabs(&self, selected: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        use gpui_kit::component::tab::{Tab, TabBar};
        let app = cx.weak_entity();
        TabBar::new("settings-tabs")
            .segmented()
            .selected_index(selected)
            .child(Tab::new().label("General"))
            .child(Tab::new().label("Sync"))
            .child(Tab::new().label("Privacy"))
            .child(Tab::new().label("Filters & Tags"))
            .child(Tab::new().label("VIP"))
            .child(Tab::new().label("Accounts"))
            .on_click(move |ix, _window, cx| {
                let ix = *ix;
                let _ = app.update(cx, |app, cx| {
                    app.blur_fields();
                    app.overlay_scroll
                        .set_offset(gpui::point(px(0.0), px(0.0)));
                    match ix {
                        0 => {
                            app.settings_tab = SettingsTab::General;
                            app.show_settings = true;
                            app.show_accounts = false;
                        }
                        1 => {
                            app.settings_tab = SettingsTab::Sync;
                            app.show_settings = true;
                            app.show_accounts = false;
                        }
                        2 => {
                            app.settings_tab = SettingsTab::Privacy;
                            app.show_settings = true;
                            app.show_accounts = false;
                        }
                        3 => {
                            app.settings_tab = SettingsTab::FiltersTags;
                            app.show_settings = true;
                            app.show_accounts = false;
                        }
                        4 => {
                            app.vip_set = VipSet::load(&app.profile_dir);
                            app.settings_tab = SettingsTab::Vip;
                            app.show_settings = true;
                            app.show_accounts = false;
                        }
                        _ => {
                            app.show_settings = false;
                            app.show_accounts = true;
                            app.set_accounts_page(accounts_view::AccountsPage::List);
                        }
                    }
                    cx.notify();
                });
            })
            .into_any_element()
    }

    fn settings_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let s = &self.settings;
        let selected_tab = match self.settings_tab {
            SettingsTab::General => 0,
            SettingsTab::Sync => 1,
            SettingsTab::Privacy => 2,
            SettingsTab::FiltersTags => 3,
            SettingsTab::Vip => 4,
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_5()
            .child(div().pb_2().child(self.settings_tabs(selected_tab, cx)));

        match self.settings_tab {
            SettingsTab::General => {
                body = body
                    .child(Self::settings_section(&p, "Appearance"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .px(px(12.0))
                            .py(px(9.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(div().text_sm().text_color(p.fg).child("Theme"))
                                    .child(
                                        div().text_xs().text_color(p.muted).child(
                                            "System follows your OS appearance; Light uses soft daylight tones; Dark uses night tones.",
                                        ),
                                    ),
                            )
                            .child(self.chip("theme-system", "System", s.theme == ThemePref::System, cx, |app, cx| app.set_theme_pref(ThemePref::System, cx)))
                            .child(self.chip("theme-light", "Light", s.theme == ThemePref::Light, cx, |app, cx| app.set_theme_pref(ThemePref::Light, cx)))
                            .child(self.chip("theme-dark", "Dark", s.theme == ThemePref::Dark, cx, |app, cx| app.set_theme_pref(ThemePref::Dark, cx))),
                    )
                    .child(Self::settings_section(&p, "Reading & list"))
                    .child(self.toggle_row(
                        "set-mark-read",
                        "Mark messages as read when opened",
                        "Selecting a message clears its unread flag.",
                        s.mark_read_on_open,
                        cx,
                        |app, _cx| {
                            app.settings.mark_read_on_open = !app.settings.mark_read_on_open;
                            if !app.settings.mark_read_on_open {
                                app.mark_read_gen += 1;
                                app.pending_mark_read = None;
                            }
                            app.save_settings();
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .px(px(12.0))
                            .py(px(9.0))
                            .when(!s.mark_read_on_open, |d| d.opacity(0.5))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(p.fg)
                                            .child("Mark as read delay"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child("Wait before clearing the unread flag while viewing a message."),
                                    ),
                            )
                            .child(self.chip("read-delay-0", "Immediate", s.mark_read_delay_secs == 0, cx, |app, _cx| {
                                app.settings.mark_read_delay_secs = 0;
                                app.save_settings();
                            }))
                            .child(self.chip("read-delay-2", "2 s", s.mark_read_delay_secs == 2, cx, |app, _cx| {
                                app.settings.mark_read_delay_secs = 2;
                                app.save_settings();
                            }))
                            .child(self.chip("read-delay-5", "5 s", s.mark_read_delay_secs == 5, cx, |app, _cx| {
                                app.settings.mark_read_delay_secs = 5;
                                app.save_settings();
                            })),
                    )
                    .child(self.toggle_row(
                        "set-threaded",
                        "Threaded view",
                        "Group replies into conversation threads in the message list.",
                        s.threaded,
                        cx,
                        |app, _cx| {
                            app.toggle_threaded();
                            app.scroll_to_selected();
                        },
                    ))
                    .child(self.toggle_row(
                        "set-confirm-delete",
                        "Confirm before deleting",
                        "Ask for confirmation before a message is moved to Trash.",
                        s.confirm_delete,
                        cx,
                        |app, _cx| {
                            app.settings.confirm_delete = !app.settings.confirm_delete;
                            app.save_settings();
                        },
                    ))
                    .child(self.toggle_row(
                        "set-body-plain",
                        "Show HTML mail as plain text",
                        "Thunderbird's Plain Text body view: ignore the HTML part of multipart mail. Plain-text-only mail is unchanged.",
                        s.body_as_plain_text,
                        cx,
                        |app, _cx| {
                            app.settings.body_as_plain_text = !app.settings.body_as_plain_text;
                            app.reading_cache = None;
                            app.save_settings();
                        },
                    ))
                    .child(self.toggle_row(
                        "set-html-default",
                        "Show HTML source by default",
                        "Expand the HTML source block in the reading pane.",
                        s.show_html_default,
                        cx,
                        |app, _cx| {
                            app.settings.show_html_default = !app.settings.show_html_default;
                            app.show_html_source = app.settings.show_html_default;
                            app.save_settings();
                        },
                    ))
                    .child(div().h(px(1.0)).bg(p.border).my(px(6.0)))
                    .child(Self::settings_section(&p, "Profile"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .px(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(p.muted)
                                    .child(self.profile_dir.display().to_string()),
                            )
                            .child(self.button("set-about", "About Bya Mail…", BtnStyle::Quiet, true, cx, |app, _cx| {
                                app.show_settings = false;
                                app.show_about = true;
                            })),
                    );
            }
            SettingsTab::Sync => {
                body = body
                    .child(Self::settings_section(&p, "Sync & Notifications"))
                    .child(self.toggle_row(
                        "set-auto-sync",
                        "Sync on startup",
                        "Get Messages runs once when the app opens.",
                        s.auto_sync_on_startup,
                        cx,
                        |app, _cx| {
                            app.settings.auto_sync_on_startup = !app.settings.auto_sync_on_startup;
                            if app.settings.auto_sync_on_startup {
                                app.auto_sync_done = false;
                            }
                            app.save_settings();
                        },
                    ))
                    .child(self.toggle_row(
                        "set-idle-watch",
                        "Push mail (IMAP IDLE)",
                        "Watch INBOX with IMAP IDLE and sync only the account that received mail. Periodic sync stays as a slower fallback. Takes effect immediately.",
                        s.idle_watch_enabled,
                        cx,
                        |app, cx| {
                            app.settings.idle_watch_enabled = !app.settings.idle_watch_enabled;
                            if app.settings.idle_watch_enabled {
                                app.start_idle_watcher();
                            } else {
                                if let Some(stop) = app.idle_stop.take() {
                                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                app.idle_rx = None;
                                app.idle_active_accounts.clear();
                                app.pending_idle_accounts.clear();
                            }
                            app.restart_sync_timer(cx);
                            app.save_settings();
                        },
                    ))
                    .child(self.toggle_row(
                        "set-desktop-notifications",
                        "Desktop notifications",
                        "Show a notification when background sync, startup sync, or IMAP IDLE finds new mail.",
                        s.desktop_notifications_enabled,
                        cx,
                        |app, _cx| {
                            app.settings.desktop_notifications_enabled =
                                !app.settings.desktop_notifications_enabled;
                            app.save_settings();
                        },
                    ))
                    .child(div().h(px(1.0)).bg(p.border).my(px(4.0)))
                    .child(self.sync_interval_row(cx));
                if !self.profile.accounts.is_empty() {
                    body = body
                        .child(div().h(px(1.0)).bg(p.border).my(px(4.0)))
                        .child(self.per_account_sync_rows(&p, cx));
                }
            }
            SettingsTab::Privacy => {
                let junk_counts = {
                    let f = SpamFilter::load(&self.profile_dir);
                    (f.ham_msgs, f.spam_msgs)
                };
                body = body
                    .child(Self::settings_section(&p, "Remote images"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .px(px(12.0))
                            .py(px(9.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(p.fg)
                                            .child("Load remote images in HTML mail"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child("Always load displays images immediately without cookies or Referer. Switch to Always ask to block them until you click Load."),
                                    ),
                            )
                            .child(self.chip("remote-img-always", "Always load", s.auto_load_remote_images, cx, |app, cx| {
                                app.settings.auto_load_remote_images = true;
                                app.save_settings();
                                app.maybe_auto_load_remote_images(cx);
                            }))
                            .child(self.chip("remote-img-ask", "Always ask", !s.auto_load_remote_images, cx, |app, _cx| {
                                app.settings.auto_load_remote_images = false;
                                app.save_settings();
                            })),
                    )
                    .child(div().h(px(1.0)).bg(p.border).my(px(4.0)))
                    .child(Self::settings_section(&p, "Junk filtering"))
                    .child(self.toggle_row(
                        "set-junk-filter",
                        "Filter junk mail automatically",
                        "Adaptive filter on new mail: messages scoring 90%+ spam move to Junk. Needs ~100 Junk and ~100 Not-Junk marks to activate; address-book senders are never junked.",
                        s.junk_filter_enabled,
                        cx,
                        |app, _cx| {
                            app.settings.junk_filter_enabled = !app.settings.junk_filter_enabled;
                            app.save_settings();
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .px(px(12.0))
                            .py(px(9.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(p.fg)
                                            .child("Junk training data"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child(format!(
                                                "{} ham / {} spam messages trained.",
                                                junk_counts.0, junk_counts.1
                                            )),
                                    ),
                            )
                            .child(self.button("set-junk-reset", "Reset…", BtnStyle::Normal, true, cx, |app, _cx| {
                                let mut filter = SpamFilter::load(&app.profile_dir);
                                filter.reset();
                                let _ = filter.save(&app.profile_dir);
                                app.set_status("Junk training data reset");
                            })),
                    );
            }
            SettingsTab::FiltersTags => {
                let filter_count = {
                    let rules = bya_core::filters::load_filters(&self.profile_dir);
                    (rules.len(), rules.iter().filter(|r| r.enabled).count())
                };
                body = body
                    .child(Self::settings_section(&p, "Message filters"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            .px(px(12.0))
                            .py(px(9.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(div().text_sm().text_color(p.fg).child(match filter_count {
                                        (0, _) => "No filters".to_string(),
                                        (n, on) => format!("{} filter(s), {} enabled", n, on),
                                    }))
                                    .child(
                                        div().text_xs().text_color(p.muted).child(
                                            "Sort new Inbox mail automatically: move, tag, mark read, star, junk or delete messages that match your rules.",
                                        ),
                                    ),
                            )
                            .child(self.button("set-filters", "Edit Filters…", BtnStyle::Normal, true, cx, |app, _cx| {
                                app.show_settings = false;
                                app.open_filters();
                            })),
                    )
                    .child(div().h(px(1.0)).bg(p.border).my(px(4.0)))
                    .child(self.tag_settings(&p, cx));
            }
            SettingsTab::Vip => {
                body = body.child(self.vip_settings(&p, cx));
            }
        }
        self.overlay_shell(
            "Settings",
            SETTINGS_W,
            SETTINGS_H,
            cx,
            body.into_any_element(),
        )
    }

    fn confirm_delete_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let subject = self
            .confirm_delete_target
            .as_ref()
            .map(|(_, _, s)| {
                if s.is_empty() {
                    "(no subject)".to_string()
                } else {
                    truncate(s, 80)
                }
            })
            .or_else(|| {
                self.message.as_ref().map(|m| {
                    if m.subject.is_empty() {
                        "(no subject)".to_string()
                    } else {
                        truncate(&m.subject, 80)
                    }
                })
            })
            .unwrap_or_default();
        // Title names the object; body adds only the consequence.
        let body = div()
            .p_5()
            .text_sm()
            .text_color(p.muted)
            .child("The message moves to Trash.");
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap_2()
            .child(self.button(
                "confirm-delete-cancel",
                "Cancel",
                BtnStyle::Normal,
                true,
                cx,
                |app, _cx| {
                    app.confirm_delete = false;
                    app.confirm_delete_target = None;
                },
            ))
            .child(self.button(
                "confirm-delete-yes",
                "Delete",
                BtnStyle::Danger,
                true,
                cx,
                |app, _cx| {
                    app.confirm_delete = false;
                    if let Some((folder, id, _)) = app.confirm_delete_target.take() {
                        app.act_on_target(&folder, &id, "delete");
                    }
                },
            ));
        self.overlay_shell_with_footer(
            &format!("Delete “{}”?", truncate(&subject, 48)),
            440.0,
            200.0,
            cx,
            body.into_any_element(),
            Some(footer.into_any_element()),
        )
    }

    fn new_folder_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let can_create = !self.new_folder_name.trim().trim_matches('/').is_empty();
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .child(self.text_input(FieldId::NewFolderName, "new-folder-name", false, cx))
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child("The folder is also created on your mail server at the next sync."),
            );
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap_2()
            .child(self.button(
                "new-folder-cancel",
                "Cancel",
                BtnStyle::Normal,
                true,
                cx,
                |app, _| {
                    app.show_new_folder = false;
                    app.blur_fields();
                },
            ))
            .child(self.button(
                "new-folder-create",
                "Create",
                BtnStyle::Primary,
                can_create,
                cx,
                |app, _| app.create_folder_from_dialog(),
            ));
        self.overlay_shell_with_footer(
            "New Folder",
            420.0,
            230.0,
            cx,
            body.into_any_element(),
            Some(footer.into_any_element()),
        )
    }

    fn confirm_delete_folder_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let name = self.confirm_delete_folder.clone().unwrap_or_default();
        let count = self
            .folders
            .iter()
            .find(|f| f.name == name)
            .map_or(0, |f| f.total);
        let detail = match count {
            0 => "The folder is removed here and on your mail server. This can’t be undone."
                .to_string(),
            1 => "Its 1 message is deleted here and on your mail server. This can’t be undone."
                .to_string(),
            n => format!(
                "Its {n} messages are deleted here and on your mail server. This can’t be undone."
            ),
        };
        let body = div().p_5().text_sm().text_color(p.muted).child(detail);
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .gap_2()
            .child(self.button(
                "delete-folder-cancel",
                "Cancel",
                BtnStyle::Normal,
                true,
                cx,
                |app, _| app.confirm_delete_folder = None,
            ))
            .child(self.button(
                "delete-folder-yes",
                "Delete",
                BtnStyle::Danger,
                true,
                cx,
                |app, _| app.delete_folder_confirmed(),
            ));
        self.overlay_shell_with_footer(
            &format!("Delete “{name}”?"),
            440.0,
            200.0,
            cx,
            body.into_any_element(),
            Some(footer.into_any_element()),
        )
    }

    fn about_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .p_8()
            .child(app_icon("app-icon-about", 56.0, 12.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.fg)
                    .child("Bya Mail"),
            )
            .child(div().text_sm().text_color(p.muted).child(
                "A mail client in Rust — an independent reimplementation of a desktop mail engine.",
            ))
            .child(
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child(format!("Profile: {}", self.profile_dir.display())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child(format!("Accounts: {}", self.profile.accounts.len())),
            );
        self.overlay_shell("About Bya Mail", 440.0, 360.0, cx, body.into_any_element())
    }
}

impl Render for ByaMailApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The native WebKit view floats above GPUI content; it is shown
        // only when the reading pane includes an HTML body this frame and
        // no modal overlay is open (see the end of this method / message
        // window render).
        self.start_web_link_poll(cx);
        self.web_shown = false;
        if self.is_message_window {
            return self.render_message_window(window, cx).into_any_element();
        }
        let mailto = self.pending_mailto.lock().ok().and_then(|mut m| m.take());
        if let Some(mailto) = mailto {
            self.compose_mailto(&mailto);
        }
        if !self.next_frame_armed {
            self.next_frame_armed = true;
            let entity = cx.weak_entity();
            window.on_next_frame(move |_window, cx| {
                let _ = entity.update(cx, |app, cx| {
                    app.first_frame_rendered = true;
                    if app.poll_pending(cx) {
                        cx.notify();
                    }
                });
            });
        }
        self.sync_inputs(window, cx);
        match &self.compose {
            Some(c) if self.compose_baseline.is_none() => {
                self.compose_baseline = Some(compose_fingerprint(c));
            }
            None => self.compose_baseline = None,
            _ => {}
        }
        if let Some((folder, id)) = self.pending_mark_read.take() {
            self.schedule_mark_read(folder, id, cx);
        }
        if self.push_requested && self.first_frame_rendered {
            self.push_requested = false;
            self.schedule_push(cx);
        }
        if self.first_frame_rendered
            && !self.is_message_window
            && self.contacts_rx.is_none()
            && (!self.contacts_harvest_started || self.contacts_dirty)
        {
            self.contacts_harvest_started = true;
            self.contacts_dirty = false;
            self.spawn_contacts_harvest();
            self.start_poll(cx);
        }
        if self.settings.auto_sync_on_startup && !self.auto_sync_done {
            self.auto_sync_done = true;
            if !self.profile.accounts.is_empty() {
                self.start_sync(cx, true);
            }
        }
        // Resolve the theme preference against the live window appearance
        // (System follows OS light/dark changes while running). Guarded by
        // `applied_mode` so the refresh Theme::change triggers cannot loop.
        let want_mode = self.settings.theme.resolve(window.appearance());
        if self.applied_mode != Some(want_mode) {
            self.applied_mode = Some(want_mode);
            apply_theme_mode(want_mode, self.settings.theme, cx);
        }
        // Dock icon badge mirrors the unread Inbox count.
        let dock = (self.inbox_unread() > 0).then(|| self.inbox_unread().to_string());
        if dock != self.dock_badge {
            set_dock_badge(dock.as_deref());
            self.dock_badge = dock;
        }
        let p = palette(cx);
        let viewport = window.viewport_size();
        let sidebar_w = self.sidebar_width(viewport.width.as_f32());
        let list_h = self.list_height(viewport.height.as_f32());
        let sidebar_divider = div()
            .id("sidebar-resize")
            .flex_none()
            .w(px(6.0))
            .h_full()
            .flex()
            .justify_center()
            .cursor_col_resize()
            .hover(|s| s.bg(p.accent.opacity(0.18)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, ev: &MouseDownEvent, window, cx| {
                    let vw = window.viewport_size().width.as_f32();
                    app.resize_drag = Some(ResizeDrag::Sidebar {
                        start_x: ev.position.x.as_f32(),
                        start_w: app.sidebar_width(vw),
                    });
                    cx.notify();
                }),
            )
            .child(div().w(px(1.0)).h_full().bg(p.border));
        let list_divider = div()
            .id("list-resize")
            .flex_none()
            .w_full()
            .h(px(6.0))
            .flex()
            .items_center()
            .cursor_row_resize()
            .hover(|s| s.bg(p.accent.opacity(0.18)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, ev: &MouseDownEvent, window, cx| {
                    let vh = window.viewport_size().height.as_f32();
                    app.resize_drag = Some(ResizeDrag::List {
                        start_y: ev.position.y.as_f32(),
                        start_h: app.list_height(vh),
                    });
                    cx.notify();
                }),
            )
            .child(div().w_full().h(px(1.0)).bg(p.border));
        let content = match self.view {
            AppView::Mail => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.toolbar(cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(self.message_list(list_h, viewport.width.as_f32(), cx))
                        .child(list_divider)
                        .child(self.reading_pane(window, cx)),
                )
                .into_any_element(),
            AppView::Calendar => self.calendar_view(cx),
        };
        if self.view == AppView::Mail {
            self.maybe_auto_load_remote_images(cx);
        }
        let main = match self.view {
            AppView::Mail => div()
                .flex()
                .flex_row()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.folder_pane(sidebar_w, cx))
                .child(sidebar_divider)
                .child(content),
            AppView::Calendar => div().flex().flex_row().flex_1().min_h_0().child(content),
        };
        self.sync_menus(cx);
        let root = self.register_commands(div().id("root"), cx);
        let mut root = root
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|app, ev: &KeyDownEvent, window, cx| {
                let focused_input = app.focused_field(window, cx).is_some();
                app.handle_root_key(ev, focused_input, window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(p.surface)
            .text_color(p.fg)
            .child(self.title_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .child(self.nav_rail(cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(main)
                            .child(self.status_bar(&p)),
                    ),
            );
        if let Some(drag) = self.resize_drag {
            let overlay = div()
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_move(cx.listener(
                    |app, event: &MouseMoveEvent, window, cx| {
                        let vp = window.viewport_size();
                        let vw = vp.width.as_f32();
                        let vh = vp.height.as_f32();
                        match app.resize_drag {
                            Some(ResizeDrag::Sidebar { start_x, start_w }) => {
                                let max = (vw - RAIL_W - MIN_CONTENT_W).max(MIN_SIDEBAR_W);
                                app.sidebar_w = (start_w + event.position.x.as_f32() - start_x)
                                    .clamp(MIN_SIDEBAR_W, max);
                            }
                            Some(ResizeDrag::List { start_y, start_h }) => {
                                let max = (vh - 280.0).max(MIN_LIST_H);
                                app.list_h = (start_h + event.position.y.as_f32() - start_y)
                                    .clamp(MIN_LIST_H, max);
                            }
                            Some(ResizeDrag::Column {
                                which,
                                start_x,
                                start_w,
                                aux_w,
                            }) => {
                                let dx = event.position.x.as_f32() - start_x;
                                let (_, subject_w, sender_w, date_w) =
                                    app.list_column_widths(vw);
                                let available = sender_w + subject_w + date_w;
                                match which {
                                    ColResize::Sender => {
                                        // Handle on the subject/sender boundary:
                                        // dragging right grows subject, shrinks sender.
                                        let max_sender = (available
                                            - date_w.max(MIN_DATE_COL_W)
                                            - MIN_SUBJECT_COL_W)
                                            .max(MIN_SENDER_COL_W);
                                        app.col_sender_w = (start_w - dx)
                                            .clamp(MIN_SENDER_COL_W, max_sender);
                                    }
                                    ColResize::Date => {
                                        // Handle on the sender/date boundary:
                                        // dragging right grows sender, shrinks date.
                                        let min_dx = MIN_SENDER_COL_W - aux_w;
                                        let max_dx = start_w - MIN_DATE_COL_W;
                                        let dx = dx.clamp(min_dx.min(max_dx), max_dx.max(min_dx));
                                        app.col_sender_w = (aux_w + dx).max(MIN_SENDER_COL_W);
                                        app.col_date_w = (start_w - dx).max(MIN_DATE_COL_W);
                                    }
                                }
                            }
                            None => {}
                        }
                        cx.notify();
                    },
                ))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|app, _ev, _window, cx| {
                        app.resize_drag = None;
                        app.settings.sidebar_w = app.sidebar_w;
                        app.settings.list_h = app.list_h;
                        app.settings.col_sender_w = app.col_sender_w;
                        app.settings.col_date_w = app.col_date_w;
                        app.save_settings();
                        cx.notify();
                    }),
                );
            root = root.child(match drag {
                ResizeDrag::Sidebar { .. } | ResizeDrag::Column { .. } => {
                    overlay.cursor_col_resize()
                }
                ResizeDrag::List { .. } => overlay.cursor_row_resize(),
            });
        }
        if self.compose.is_some() {
            root = root.child(self.compose_overlay(cx));
        } else if self.confirm_delete {
            root = root.child(self.confirm_delete_overlay(cx));
        } else if self.confirm_delete_folder.is_some() {
            root = root.child(self.confirm_delete_folder_overlay(cx));
        } else if self.show_new_folder {
            root = root.child(self.new_folder_overlay(cx));
        } else if self.confirm_remove_account.is_some() {
            root = root.child(self.confirm_remove_account_overlay(cx));
        } else if self.show_accounts {
            root = root.child(self.accounts_overlay(cx));
        } else if self.show_addrbook {
            root = root.child(self.addressbook_overlay(cx));
        } else if self.show_filters {
            root = root.child(self.filters_overlay(cx));
        } else if self.show_settings {
            root = root.child(self.settings_overlay(cx));
        } else if self.show_event_editor {
            root = root.child(self.event_editor_overlay(cx));
        } else if self.show_about {
            root = root.child(self.about_overlay(cx));
        }
        let overlay_open = self.compose.is_some()
            || self.confirm_delete
            || self.confirm_delete_folder.is_some()
            || self.show_new_folder
            || self.confirm_remove_account.is_some()
            || self.show_accounts
            || self.show_addrbook
            || self.show_filters
            || self.show_settings
            || self.show_event_editor
            || self.show_about
            || self.resize_drag.is_some();
        self.webview.set_visible(self.web_shown && !overlay_open);
        root.into_any_element()
    }
}

impl ByaMailApp {
    /// Render the single-message window: custom title bar with the subject,
    /// the regular reading pane, and the modal overlays (so reply, forward
    /// or compose opened from here still show).
    fn render_message_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if !self.next_frame_armed {
            self.next_frame_armed = true;
            let entity = cx.weak_entity();
            window.on_next_frame(move |_window, cx| {
                let _ = entity.update(cx, |app, cx| {
                    app.first_frame_rendered = true;
                    if app.poll_pending(cx) {
                        cx.notify();
                    }
                });
            });
        }
        self.sync_inputs(window, cx);
        match &self.compose {
            Some(c) if self.compose_baseline.is_none() => {
                self.compose_baseline = Some(compose_fingerprint(c));
            }
            None => self.compose_baseline = None,
            _ => {}
        }
        if self.push_requested && self.first_frame_rendered {
            self.push_requested = false;
            self.schedule_push(cx);
        }
        let p = palette(cx);
        let subject = self
            .message
            .as_ref()
            .map(|m| m.subject.trim().to_string())
            .unwrap_or_default();
        let title = if subject.is_empty() {
            "Bya Mail".to_string()
        } else {
            truncate(&subject, 64)
        };
        let pane = self.reading_pane(window, cx);
        let mut root = self.register_commands(
            div()
                .id("message-window-root")
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(|app, ev: &KeyDownEvent, window, cx| {
                    let focused_input = app.focused_field(window, cx).is_some();
                    app.handle_root_key(ev, focused_input, window, cx);
                }))
                .size_full()
                .flex()
                .flex_col()
                .bg(p.surface)
                .text_color(p.fg)
                .child(
                    TitleBar::new().h(px(44.0)).child(
                        div()
                            .w_full()
                            .h_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.fg)
                                    .child(title),
                            ),
                    ),
                )
                .child(pane),
            cx,
        );
        if self.compose.is_some() {
            root = root.child(self.compose_overlay(cx));
        } else if self.confirm_delete {
            root = root.child(self.confirm_delete_overlay(cx));
        } else if self.confirm_delete_folder.is_some() {
            root = root.child(self.confirm_delete_folder_overlay(cx));
        } else if self.show_new_folder {
            root = root.child(self.new_folder_overlay(cx));
        } else if self.confirm_remove_account.is_some() {
            root = root.child(self.confirm_remove_account_overlay(cx));
        } else if self.show_accounts {
            root = root.child(self.accounts_overlay(cx));
        }
        let overlay_open = self.compose.is_some()
            || self.confirm_delete
            || self.confirm_delete_folder.is_some()
            || self.show_new_folder
            || self.confirm_remove_account.is_some()
            || self.show_accounts;
        self.webview.set_visible(self.web_shown && !overlay_open);
        root.into_any_element()
    }
}

/// Human-friendly account label for status messages and notifications.
fn account_display_label(a: &Account) -> String {
    if !a.name.trim().is_empty() {
        a.name.clone()
    } else if !a.email.trim().is_empty() {
        a.email.clone()
    } else {
        a.id.clone()
    }
}

/// Live status-bar text while syncing accounts, showing active names,
/// `(index/total)` progress, upcoming accounts in the batch, and any
/// IMAP IDLE pushes queued to run next.
fn format_sync_status(
    active: &[String],
    progress: Option<(usize, usize)>,
    next: &[String],
    idle_queued: &[String],
) -> String {
    let head = match (progress, active.is_empty()) {
        (Some((_, 1)), false) | (None, false) => format!("Syncing: {}", active.join(" · ")),
        (Some((idx, total)), false) => format!("Syncing ({idx}/{total}): {}", active.join(" · ")),
        (Some((idx, total)), true) => format!("Syncing ({idx}/{total})…"),
        (None, true) => "Syncing…".to_string(),
    };
    let mut parts = vec![head];
    if !next.is_empty() {
        parts.push(format!("Next: {}", next.join(", ")));
    }
    if !idle_queued.is_empty() {
        parts.push(format!("Queued: {}", idle_queued.join(", ")));
    }
    parts.join("  ·  ")
}

/// Status-bar text for a finished sync, in the `OK:`/`ERR:` form
/// `poll_pending` expects. `parts` are the per-account event lines
/// already reported; on failure they are kept ahead of the error so
/// the accounts that did sync are not hidden.
fn sync_status_text(result: Result<(), String>, parts: &[String]) -> String {
    match result {
        Err(e) if parts.is_empty() => format!("ERR: {}", e),
        Err(e) => format!("ERR: {} · {}", parts.join(" · "), e),
        Ok(()) if parts.is_empty() => "ERR: no servers configured for any account".to_string(),
        Ok(()) => format!("OK: {}", parts.join(" · ")),
    }
}

/// Desktop-notification title/body for a background sync's new mail:
/// one line per account that received mail.
fn new_mail_notification(new_mail: &[(String, usize)]) -> (String, String) {
    let total: usize = new_mail.iter().map(|(_, n)| n).sum();
    let title = if total == 1 {
        "Bya Mail — 1 new message".to_string()
    } else {
        format!("Bya Mail — {total} new messages")
    };
    let body = if new_mail.len() == 1 {
        new_mail[0].0.clone()
    } else if new_mail.len() <= 3 {
        new_mail
            .iter()
            .map(|(account, n)| format!("{account}: {n}"))
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        let head = new_mail[..3]
            .iter()
            .map(|(account, n)| format!("{account}: {n}"))
            .collect::<Vec<_>>()
            .join(" · ");
        format!("{head} · +{} more", new_mail.len() - 3)
    };
    (title, body)
}

/// macOS platform glue driven through libobjc directly (GPUI 0.3
/// exposes neither a dock-badge nor a notification API): the Dock
/// badge and new-mail notifications. No-op elsewhere.
#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void, CString};

    // Fixed (non-variadic) prototypes: on Darwin arm64 a variadic call
    // passes trailing args on the stack, but objc_msgSend reads them
    // from registers — calling it variadic segfaults.
    type MsgSend0 = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    type MsgSend1 = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
    /// (recv, sel, NSUInteger, ptr) — requestAuthorizationWithOptions:completionHandler:
    type MsgSend2 =
        unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_void) -> *mut c_void;
    /// (recv, sel, ptr, ptr) — addNotificationRequest:withCompletionHandler:
    type MsgSend2Ptr =
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
    /// (recv, sel, ptr, ptr, ptr) — requestWithIdentifier:content:trigger:
    type MsgSend3 = unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
    ) -> *mut c_void;

    #[link(name = "Foundation", kind = "framework")]
    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        static _NSConcreteStackBlock: c_void;
    }

    /// Resolved objc_msgSend + class/selector/NSString helpers.
    struct Objc {
        send0: MsgSend0,
        send1: MsgSend1,
        send2: MsgSend2,
        send2ptr: MsgSend2Ptr,
        send3: MsgSend3,
    }

    impl Objc {
        fn load() -> Option<Objc> {
            // Resolve objc_msgSend via dlopen/dlsym instead of declaring it:
            // a `fn() -> !` declaration lets LTO assume noreturn when the
            // address folds to a fixed-prototype call (segfaulted release),
            // and dlsym(RTLD_DEFAULT) misses libobjc (loaded RTLD_LOCAL).
            const RTLD_NOW: i32 = 2;
            let lib = unsafe { dlopen(c"/usr/lib/libobjc.A.dylib".as_ptr().cast(), RTLD_NOW) };
            if lib.is_null() {
                return None;
            }
            let addr = unsafe { dlsym(lib, c"objc_msgSend".as_ptr().cast()) };
            if addr.is_null() {
                return None;
            }
            Some(Objc {
                send0: unsafe { std::mem::transmute(addr) },
                send1: unsafe { std::mem::transmute(addr) },
                send2: unsafe { std::mem::transmute(addr) },
                send2ptr: unsafe { std::mem::transmute(addr) },
                send3: unsafe { std::mem::transmute(addr) },
            })
        }

        fn sel(&self, s: &[u8]) -> *mut c_void {
            unsafe { sel_registerName(s.as_ptr().cast()) }
        }

        fn class(&self, name: &[u8]) -> *mut c_void {
            unsafe { objc_getClass(name.as_ptr().cast()) }
        }

        /// `UNUserNotificationCenter.currentNotificationCenter`. Requires a
        /// bundle identifier: the bare dev binary (target/release/bya-gui,
        /// not inside a .app) has none and the call throws
        /// NSInternalInconsistencyException. Null when unbundled.
        fn notification_center(&self) -> *mut c_void {
            unsafe {
                let bundle_cls = self.class(b"NSBundle\0");
                if bundle_cls.is_null() {
                    return std::ptr::null_mut();
                }
                let main = (self.send0)(bundle_cls, self.sel(b"mainBundle\0"));
                if main.is_null() {
                    return std::ptr::null_mut();
                }
                let id = (self.send0)(main, self.sel(b"bundleIdentifier\0"));
                if id.is_null() {
                    return std::ptr::null_mut();
                }
                let center_cls = self.class(b"UNUserNotificationCenter\0");
                if center_cls.is_null() {
                    return std::ptr::null_mut();
                }
                (self.send0)(center_cls, self.sel(b"currentNotificationCenter\0"))
            }
        }

        /// NSString for a Rust string (autoreleased; read-only use).
        fn ns_string(&self, s: &str) -> *mut c_void {
            let Ok(ctext) = CString::new(s) else {
                return std::ptr::null_mut();
            };
            let ns_cls = self.class(b"NSString\0");
            if ns_cls.is_null() {
                return std::ptr::null_mut();
            }
            unsafe {
                (self.send1)(
                    ns_cls,
                    self.sel(b"stringWithUTF8String:\0"),
                    ctext.as_ptr() as *mut c_void,
                )
            }
        }
    }

    /// Request UNUserNotificationCenter authorization (alert + sound +
    /// badge) once: macOS hides NSDockTile.badgeLabel for bundles
    /// authorized without .badge, and GPUI's own system-notification
    /// request is Alert|Sound only (anomalyco/rune#1305).
    fn request_notification_auth(o: &Objc) {
        static AUTH_ONCE: std::sync::Once = std::sync::Once::new();
        AUTH_ONCE.call_once(|| {
            unsafe extern "C" fn on_authorized(
                _blk: *const c_void,
                _granted: bool,
                _err: *mut c_void,
            ) {
            }
            #[repr(C)]
            struct BlockDesc {
                reserved: usize,
                size: usize,
            }
            #[repr(C)]
            struct Block {
                isa: *const c_void,
                flags: i32,
                reserved: i32,
                invoke: usize,
                desc: *const BlockDesc,
            }
            static DESC: BlockDesc = BlockDesc {
                reserved: 0,
                size: std::mem::size_of::<Block>(),
            };
            let mut blk = Block {
                isa: std::ptr::addr_of!(_NSConcreteStackBlock),
                flags: 0,
                reserved: 0,
                invoke: on_authorized as *const () as usize,
                desc: &DESC,
            };
            let center = o.notification_center();
            if center.is_null() {
                return;
            }
            // UNAuthorizationOptionBadge|Sound|Alert = 1|2|4
            unsafe {
                (o.send2)(
                    center,
                    o.sel(b"requestAuthorizationWithOptions:completionHandler:\0"),
                    7,
                    &mut blk as *mut Block as *mut c_void,
                )
            };
        });
    }

    /// macOS Dock badge (app-icon count): drive `NSApp.dockTile.badgeLabel`.
    pub fn set_dock_badge(label: Option<&str>) {
        let Some(o) = Objc::load() else {
            return;
        };
        if label.is_some() {
            request_notification_auth(&o);
        }
        let app_cls = o.class(b"NSApplication\0");
        if app_cls.is_null() {
            return;
        }
        let app = unsafe { (o.send0)(app_cls, o.sel(b"sharedApplication\0")) };
        let tile = unsafe { (o.send0)(app, o.sel(b"dockTile\0")) };
        if tile.is_null() {
            return;
        }
        let set_badge = o.sel(b"setBadgeLabel:\0");
        match label {
            Some(text) => {
                let ns = o.ns_string(text);
                if !ns.is_null() {
                    unsafe {
                        (o.send1)(
                            tile,
                            o.sel(b"setShowsApplicationBadge:\0"),
                            std::ptr::dangling_mut::<c_void>(),
                        );
                        (o.send1)(tile, set_badge, ns);
                    }
                }
            }
            None => unsafe {
                (o.send1)(tile, set_badge, std::ptr::null_mut());
            },
        }
        unsafe { (o.send0)(tile, o.sel(b"display\0")) };
    }

    /// Post a new-mail notification. Fixed identifier: a later post
    /// replaces the previous one instead of stacking.
    pub fn post_new_mail_notification(title: &str, body: &str) {
        let Some(o) = Objc::load() else {
            return;
        };
        request_notification_auth(&o);
        unsafe {
            // content = [[UNMutableNotificationContent alloc] init]
            let cls = o.class(b"UNMutableNotificationContent\0");
            if cls.is_null() {
                return;
            }
            let content = (o.send0)(cls, o.sel(b"alloc\0"));
            if content.is_null() {
                return;
            }
            let content = (o.send0)(content, o.sel(b"init\0"));
            if content.is_null() {
                return;
            }
            let title_ns = o.ns_string(title);
            let body_ns = o.ns_string(body);
            if title_ns.is_null() || body_ns.is_null() {
                return;
            }
            (o.send1)(content, o.sel(b"setTitle:\0"), title_ns);
            (o.send1)(content, o.sel(b"setBody:\0"), body_ns);
            // Default notification sound.
            let sound_cls = o.class(b"UNNotificationSound\0");
            if !sound_cls.is_null() {
                let sound = (o.send0)(sound_cls, o.sel(b"defaultSound\0"));
                if !sound.is_null() {
                    (o.send1)(content, o.sel(b"setSound:\0"), sound);
                }
            }
            // request = [UNNotificationRequest requestWithIdentifier:content:trigger:]
            let req_cls = o.class(b"UNNotificationRequest\0");
            if req_cls.is_null() {
                return;
            }
            static NOTIF_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let seq = NOTIF_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let notif_id = format!("bya-new-mail-{}-{seq}", std::process::id());
            let request = (o.send3)(
                req_cls,
                o.sel(b"requestWithIdentifier:content:trigger:\0"),
                o.ns_string(&notif_id),
                content,
                std::ptr::null_mut(),
            );
            if request.is_null() {
                return;
            }
            let center = o.notification_center();
            if center.is_null() {
                return;
            }
            (o.send2ptr)(
                center,
                o.sel(b"addNotificationRequest:withCompletionHandler:\0"),
                request,
                std::ptr::null_mut(),
            );
        }
    }
}

/// Where Thunderbird keeps its profiles on this platform.
fn thunderbird_profiles_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Thunderbird").join("Profiles"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Thunderbird/Profiles"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".thunderbird"))
    }
}

#[cfg(target_os = "macos")]
fn set_dock_badge(label: Option<&str>) {
    macos::set_dock_badge(label)
}

#[cfg(target_os = "macos")]
fn post_new_mail_notification(title: &str, body: &str) {
    macos::post_new_mail_notification(title, body)
}

#[cfg(not(target_os = "macos"))]
fn set_dock_badge(_label: Option<&str>) {}

#[cfg(not(target_os = "macos"))]
fn post_new_mail_notification(_title: &str, _body: &str) {}

fn open_main_window(profile_dir: PathBuf, cx: &mut App, startup_rx: Option<Receiver<StartupData>>) {
    let bounds = Bounds::centered(None, size(px(1100.0), px(720.0)), cx);
    gpui_kit::open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // Wayland app_id / X11 WM_CLASS: matches the Linux desktop
            // entry (packaging/linux/com.byamail.ByaMail.desktop).
            app_id: Some("com.byamail.ByaMail".into()),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(SharedString::from("Bya Mail")),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        },
        cx,
        |window, cx| {
            cx.new(|cx| {
                let mut app = ByaMailApp::new(profile_dir, cx, startup_rx);
                app.init_inputs(window, cx);
                app
            })
        },
    )
    .detach_and_log_err(cx);
}

fn main() {
    let mut profile_arg: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--profile" => profile_arg = args.next().map(PathBuf::from),
            "--help" | "-h" => {
                println!(
                    "Bya Mail {} — desktop mail client\n\nUSAGE:\n  bya-gui [--profile DIR]\n\nOPTIONS:\n  --profile DIR   use DIR as profile (default $BYA_HOME or ~/.bya)\n  -h, --help      show this help\n  -V, --version   show version\n\nENV: BYA_HOME (profile dir, default ~/.bya)",
                    env!("CARGO_PKG_VERSION")
                );
                return;
            }
            "--version" | "-V" => {
                println!("bya-gui {} (Bya Mail)", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => {}
        }
    }
    #[cfg(target_os = "linux")]
    {
        let has_display = std::env::var("DISPLAY").is_ok_and(|v| !v.is_empty())
            || std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty());
        if !has_display {
            eprintln!(
                "Bya Mail needs a graphical display (X11 or Wayland). Run `bya-gui --help` for usage."
            );
            std::process::exit(2);
        }
    }
    let profile_dir = resolve_profile_dir(profile_arg.as_deref());
    // No quit-mode override: GPUI's platform default applies (macOS keeps
    // the app running when the last window closes; elsewhere it quits).
    // macOS can therefore sit windowless, so reopen on Dock activation.
    let app = gpui_kit::application().with_assets(AppAssets);
    // Start the folder/meta scan now — after platform construction
    // (whose AppKit first-touch the scan workers would contend with)
    // but before `run()` creates the window — so the data is ready
    // when the first frame lands instead of ~100 ms after it.
    // `Store::init` here only creates the default folder skeleton on
    // a fresh profile; `ByaMailApp::new` re-runs it as a no-op.
    let early_store = Store::new(profile_dir.join("Mail"));
    let _ = early_store.init();
    // First run: bring Thunderbird accounts over before the window opens
    // (fast, no passwords copied). Local mailboxes follow in the background.
    if Profile::load(&profile_dir).accounts.is_empty() {
        if let Some(tb) = bya_app::thunderbird::find_profile(None) {
            let _ = bya_app::thunderbird::import_accounts(&profile_dir, &tb);
        }
    }
    let initial_folder = Profile::load(&profile_dir)
        .accounts
        .first()
        .map(|a| scoped_folder(&a.id, FOLDER_INBOX))
        .unwrap_or_else(|| FOLDER_INBOX.to_string());
    let startup_rx = spawn_startup_load(early_store, profile_dir.clone(), initial_folder);
    let reopen_profile = profile_dir.clone();
    app.on_reopen(move |cx: &mut App| {
        if cx.windows().is_empty() {
            open_main_window(reopen_profile.clone(), cx, None);
            cx.activate(true);
        }
    });
    app.run(|cx: &mut App| {
        gpui_kit::init(cx);
        bind_command_keys(cx);
        install_brand_theme(cx);
        // Load the branded config now so the first frame is already blue;
        // the window's own preference is applied on its first render.
        Theme::change(cx.window_appearance(), None, cx);
        open_main_window(profile_dir, cx, Some(startup_rx));
        cx.activate(true);
    });
}

/// Row index to select after the row at `old_pos` disappeared from a
/// list that now has `len` rows: the same slot (the next row below),
/// clamped to the last row (the one above) when it was at the bottom.
fn selection_after_removal(old_pos: usize, len: usize) -> Option<usize> {
    (len > 0).then(|| old_pos.min(len - 1))
}

/// Extract the bare address from a formatted sender string
/// ("Name <a@b>", "a@b", or a list with several addresses). Returns None
/// when the string has no usable address (e.g. a bare display name).
fn extract_email(raw: &str) -> Option<String> {
    bya_mime::parse_address_list(raw)
        .into_iter()
        .map(|a| {
            a.email
                .trim()
                .trim_matches(|c| c == '<' || c == '>')
                .to_string()
        })
        .find(|e| {
            let Some((local, domain)) = e.split_once('@') else {
                return false;
            };
            !local.is_empty() && !domain.is_empty() && !domain.chars().any(char::is_whitespace)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_after_removal_prefers_next_below_then_above() {
        // Middle row deleted: stay at that index, now the next row below.
        assert_eq!(selection_after_removal(2, 4), Some(2));
        // Bottom row deleted: clamp to the new last row (the one above).
        assert_eq!(selection_after_removal(3, 3), Some(2));
        // Top row deleted: next below is now at index 0.
        assert_eq!(selection_after_removal(0, 3), Some(0));
        // Empty listing: nothing to select.
        assert_eq!(selection_after_removal(0, 0), None);
    }

    #[test]
    fn extract_email_handles_name_addr_and_lists() {
        assert_eq!(
            extract_email("Mariana Costa <mariana.costa@businessclinic.com.br>").as_deref(),
            Some("mariana.costa@businessclinic.com.br")
        );
        assert_eq!(
            extract_email("mariana@example.com").as_deref(),
            Some("mariana@example.com")
        );
        assert_eq!(
            extract_email("\"Doe, Jane\" <jane@example.com>, bob@example.org").as_deref(),
            Some("jane@example.com")
        );
        // Display name without an address cannot be copied.
        assert_eq!(extract_email("Mariana Costa"), None);
        assert_eq!(extract_email("(unknown sender)"), None);
        assert_eq!(extract_email(""), None);
    }

    #[test]
    fn endpoints_parse() {
        assert_eq!(
            endpoint("mail.example.com:993", 143),
            ("mail.example.com".into(), 993)
        );
        assert_eq!(
            endpoint("mail.example.com", 143),
            ("mail.example.com".into(), 143)
        );
        assert_eq!(
            endpoint("  mail.example.com:465 ", 587).0,
            "mail.example.com"
        );
    }

    #[test]
    fn server_from_skips_empty() {
        assert!(server_from("", "u", Security::Tls, 993, "").is_none());
        let c = server_from("h:123", "u", Security::Tls, 993, "PW").unwrap();
        assert_eq!(c.port, 123);
        assert_eq!(c.password_env.as_deref(), Some("PW"));
        let c2 = server_from("h", "u", Security::Plain, 143, "").unwrap();
        assert_eq!(c2.password_env, None);
    }

    #[test]
    fn date_friendly_formats() {
        assert_eq!(date_friendly(None), "");
        assert_eq!(date_friendly_local(Some(0)), "01/01/1970, 00:00");
        let now = today_days() * 86400 + 13 * 3600 + 5 * 60;
        assert_eq!(date_friendly_local(Some(now)), "13:05");
    }

    #[test]
    fn date_long_formats() {
        let today = 20_804; // Thu 17 Dec 2026
        let at = |day: i64| day * 86400 + 19 * 3600 + 24 * 60;
        assert_eq!(date_long_local(at(today), today), "Today at 19:24");
        assert_eq!(date_long_local(at(today - 1), today), "Yesterday at 19:24");
        assert_eq!(date_long_local(at(today - 3), today), "Monday at 19:24");
        assert_eq!(date_long_local(at(today - 30), today), "17 Nov at 19:24");
        assert_eq!(
            date_long_local(at(today - 400), today),
            "12 Nov 2025 at 19:24"
        );
    }

    #[test]
    fn mailbox_folder_mapping() {
        let f = |p: &str| mailbox_folder_for(Path::new(p));
        assert_eq!(f("/tb/Mail/Local Folders/Inbox").as_deref(), Some("Inbox"));
        assert_eq!(
            f("/tb/Mail/Local Folders/Sent Messages").as_deref(),
            Some("Sent")
        );
        assert_eq!(f("/tb/Mail/Local Folders/Inbox.msf"), None);
        assert_eq!(f("/tb/Work.sbd/Projects").as_deref(), Some("Work/Projects"));
        assert_eq!(
            f("/tb/Work.sbd/2026.sbd/Q1").as_deref(),
            Some("Work/2026/Q1")
        );
        assert_eq!(f("/x/receipts.mbox").as_deref(), Some("receipts"));
        assert_eq!(f("/x/inbox.mbox").as_deref(), Some("Inbox"));
        // A nested folder that happens to be called "Sent" stays nested.
        assert_eq!(f("/tb/Work.sbd/Sent").as_deref(), Some("Work/Sent"));
    }

    #[test]
    fn display_names_cases() {
        assert_eq!(
            display_names("Maya Lindqvist <maya@x.studio>"),
            "Maya Lindqvist"
        );
        assert_eq!(
            display_names("\"Keller, Jonas\" <j@x.studio>"),
            "Keller, Jonas"
        );
        assert_eq!(display_names("<n@github.com>"), "n@github.com");
        assert_eq!(display_names("plain@x.com"), "plain@x.com");
        assert_eq!(
            display_names("A <a@x>, \"B, C\" <b@x>, d@x"),
            "A, B, C, d@x"
        );
        assert_eq!(display_names(""), "");
    }

    #[test]
    fn escape_html_cases() {
        assert_eq!(escape_html("A <b> & \"c\""), "A &lt;b&gt; &amp; \"c\"");
    }

    #[test]
    fn link_ranges_cases() {
        let text = "see <https://example.com/a?b=1>. and www.example.org/x, then http://x.io!";
        let ranges: Vec<String> = html_view::find_urls(text)
            .iter()
            .map(|(r, _)| text[r.clone()].to_string())
            .collect();
        assert_eq!(
            ranges,
            vec![
                "https://example.com/a?b=1",
                "www.example.org/x",
                "http://x.io"
            ]
        );
        assert!(html_view::find_urls("no links here").is_empty());
    }

    #[test]
    fn ellipsize_cases() {
        // Fits: untouched.
        assert_eq!(ellipsize("short", 20.0), "short");
        assert_eq!(ellipsize("", 20.0), "");
        // Cut: ends with ellipsis, result within budget, prefix preserved.
        let long = "Anthropic <no-reply-XOVLGTwwaZRTLynba-gg@anthropic.com>";
        let cut = ellipsize(long, 15.0);
        assert!(cut.ends_with('…'), "cut: {cut:?}");
        assert!(long.starts_with(cut.trim_end_matches('…')), "cut: {cut:?}");
        assert!(
            cut.chars().map(char_em).sum::<f32>() <= 15.0,
            "cut over budget: {cut:?}"
        );
        // Budget smaller than one char + ellipsis: still just the ellipsis.
        assert_eq!(ellipsize("hello", 0.4), "…");
    }

    #[test]
    fn theme_pref_resolves_and_defaults() {
        assert_eq!(
            ThemePref::System.resolve(WindowAppearance::Dark),
            ThemeMode::Dark
        );
        assert_eq!(
            ThemePref::System.resolve(WindowAppearance::Light),
            ThemeMode::Light
        );
        assert_eq!(
            ThemePref::Dark.resolve(WindowAppearance::Light),
            ThemeMode::Dark
        );
        assert_eq!(
            ThemePref::Light.resolve(WindowAppearance::Dark),
            ThemeMode::Light
        );
        // settings.json written before the theme field existed: System.
        let old = r#"{"mark_read_on_open":true,"confirm_delete":true,"auto_sync_on_startup":false,"show_html_default":false}"#;
        let s: GuiSettings = serde_json::from_str(old).unwrap();
        assert_eq!(s.theme, ThemePref::System);
        assert!(!s.body_as_plain_text);
        assert!(s.junk_filter_enabled);
        // Background sync defaults off for pre-biff settings files.
        assert_eq!(s.sync_interval_minutes, 0);
        // New settings defaults for old settings.json files.
        assert!(s.auto_load_remote_images);
        assert!(s.desktop_notifications_enabled);
        assert_eq!(s.mark_read_delay_secs, 0);
        assert!(s.account_sync_intervals.is_empty());
    }

    #[test]
    fn sync_interval_parses() {
        let s: GuiSettings = serde_json::from_str(
            r#"{"mark_read_on_open":true,"confirm_delete":true,"auto_sync_on_startup":false,"show_html_default":false,"sync_interval_minutes":10,"auto_load_remote_images":false,"desktop_notifications_enabled":false,"mark_read_delay_secs":2,"account_sync_intervals":{"work":5}}"#,
        )
        .unwrap();
        assert_eq!(s.sync_interval_minutes, 10);
        assert!(!s.auto_load_remote_images);
        assert!(!s.desktop_notifications_enabled);
        assert_eq!(s.mark_read_delay_secs, 2);
        assert_eq!(s.account_sync_intervals.get("work"), Some(&5));
    }

    #[test]
    fn folder_rows_add_headers_for_missing_parents() {
        use FolderRow::*;
        assert_eq!(
            folder_rows(&[
                "Inbox",
                "JIRA",
                "[Gmail]/Important",
                "[Gmail]/Starred",
                "A",
                "A/B",
                "X/Y/Z"
            ]),
            vec![
                Folder(0),
                Folder(1),
                Group("[Gmail]".into()),
                Folder(2),
                Folder(3),
                Folder(4),
                Folder(5),
                Group("X".into()),
                Group("X/Y".into()),
                Folder(6),
            ]
        );
    }

    #[test]
    fn format_sync_status_shows_active_and_upcoming_accounts() {
        assert_eq!(format_sync_status(&[], None, &[], &[]), "Syncing…");
        assert_eq!(
            format_sync_status(
                &["Trabalho".into()],
                Some((1, 1)),
                &[],
                &[]
            ),
            "Syncing: Trabalho"
        );
        assert_eq!(
            format_sync_status(
                &["Trabalho".into()],
                Some((2, 4)),
                &["Pessoal".into(), "Vendas".into()],
                &["Suporte".into()]
            ),
            "Syncing (2/4): Trabalho  ·  Next: Pessoal, Vendas  ·  Queued: Suporte"
        );
        assert_eq!(
            format_sync_status(
                &["Conta A".into(), "Conta B".into()],
                Some((2, 5)),
                &["Conta C".into()],
                &[]
            ),
            "Syncing (2/5): Conta A · Conta B  ·  Next: Conta C"
        );
        assert_eq!(
            format_sync_status(&[], None, &["Gmail".into(), "Work".into()], &[]),
            "Syncing…  ·  Next: Gmail, Work"
        );
    }

    #[test]
    fn sync_status_text_has_prefixes() {
        let parts = vec![
            "IMAP sync a: 2 new messages (1 filtered)".to_string(),
            "CalDAV a: 0 calendar change(s) applied".to_string(),
        ];
        assert_eq!(
            sync_status_text(Ok(()), &parts),
            "OK: IMAP sync a: 2 new messages (1 filtered) · CalDAV a: 0 calendar change(s) applied"
        );
        assert_eq!(
            sync_status_text(Err("IMAP b: login failed".into()), &parts[..1]),
            "ERR: IMAP sync a: 2 new messages (1 filtered) · IMAP b: login failed"
        );
        assert_eq!(sync_status_text(Err("x".into()), &[]), "ERR: x");
        assert!(sync_status_text(Ok(()), &[]).starts_with("ERR: no servers"));
    }

    #[test]
    fn domain_filter_matches_exact_domains() {
        assert!(DomainFilter::Gmail.matches_email("4inmaster@gmail.com"));
        assert!(!DomainFilter::FourInMaster.matches_email("4inmaster@gmail.com"));
        assert!(DomainFilter::FourInMaster.matches_email("SAC@4inmaster.com"));
        assert!(DomainFilter::FourInMaster.matches_email("Financeiro@4inmaster.com.br"));
        assert!(DomainFilter::EmissorGratis.matches_email("info@emissor.gratis"));
        assert!(DomainFilter::BusinessClinic.matches_email("alex@businessclinic.com.br"));
        assert!(DomainFilter::Bya.matches_email("contato@bya.ia.br"));
        assert!(!DomainFilter::Bya.matches_email("comercial@bkp.ia.br"));
        assert!(!DomainFilter::Gmail.matches_email("no-at-sign"));
    }

    #[test]
    fn account_filter_matches_domain_and_address() {
        assert!(account_matches_filter("ifoundhim@hotmail.com", "", "Hotmail"));
        assert!(account_matches_filter("other@hotmail.com", "", " hotmail "));
        assert!(account_matches_filter("ifoundhim@hotmail.com", "", "ifoundhim"));
        assert!(account_matches_filter("ifoundhim@hotmail.com", "", "ifoundhim hotmail"));
        assert!(!account_matches_filter("a@gmail.com", "", "hotmail"));
        assert!(account_matches_filter("a@gmail.com", "", ""));
        assert!(account_matches_filter("", "Trabalho", "trabalho"));
    }

    #[test]
    fn new_mail_notification_text() {
        let (title, body) = new_mail_notification(&[("alice@gmail.com".to_string(), 3usize)]);
        assert_eq!(title, "Bya Mail — 3 new messages");
        assert_eq!(body, "alice@gmail.com");

        let (title, body) = new_mail_notification(&[("a@x.com".to_string(), 1usize)]);
        assert_eq!(title, "Bya Mail — 1 new message");
        assert_eq!(body, "a@x.com");

        let (title, body) = new_mail_notification(&[
            ("a@x.com".to_string(), 2usize),
            ("b@y.com".to_string(), 1usize),
        ]);
        assert_eq!(title, "Bya Mail — 3 new messages");
        assert_eq!(body, "a@x.com: 2 · b@y.com: 1");

        let (title, body) = new_mail_notification(&[
            ("Work".to_string(), 2usize),
            ("Personal".to_string(), 1usize),
            ("Sales".to_string(), 4usize),
            ("Support".to_string(), 1usize),
            ("Billing".to_string(), 3usize),
        ]);
        assert_eq!(title, "Bya Mail — 11 new messages");
        assert_eq!(body, "Work: 2 · Personal: 1 · Sales: 4 · +2 more");
    }

    #[test]
    fn idle_active_accounts_use_slow_safety_interval() {
        assert_eq!(interval_with_idle(30, false), 30);
        assert_eq!(interval_with_idle(30, true), IDLE_SAFETY_SYNC_MINUTES);
        assert_eq!(interval_with_idle(720, true), 720);
        assert_eq!(interval_with_idle(0, true), 0);
        assert_eq!(interval_with_idle(0, false), 0);
    }
}
