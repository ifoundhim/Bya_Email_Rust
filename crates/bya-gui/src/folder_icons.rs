// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Full-colour folder icons for the folder tree, matching the Mozilla
//! Thunderbird "Coloured" icon style: a blue inbox, violet drafts, green
//! sent, red flame for junk, grey trash and amber folders.
//!
//! GPUI's `svg()` paints only a single-colour alpha mask, so the
//! multi-colour artwork lives as PNG assets under `assets/folder-icons/`
//! and is served through `AppAssets`.

/// Asset path for a folder icon, picked by Thunderbird special-folder
/// semantics and common localised names.
pub fn folder_icon_path(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if n.contains("inbox") || n.contains("entrada") {
        "icons/folder-icons/inbox.png"
    } else if n.contains("draft") || n.contains("rascunho") {
        "icons/folder-icons/drafts.png"
    } else if n.contains("sent") || n.contains("enviad") {
        "icons/folder-icons/sent.png"
    } else if n.contains("junk") || n.contains("spam") {
        "icons/folder-icons/spam.png"
    } else if n.contains("trash") || n.contains("lixeira") || n.contains("deleted") {
        "icons/folder-icons/trash.png"
    } else if n.contains("archive") || n.contains("arquivo morto") {
        "icons/folder-icons/archive.png"
    } else if n.contains("outbox") || n.contains("saved") {
        "icons/folder-icons/outbox.png"
    } else if n.contains("defer") || n.contains("snooz") || n.contains("adiad") {
        "icons/folder-icons/clock.png"
    } else {
        "icons/folder-icons/folder.png"
    }
}

pub fn account_icon_path() -> &'static str {
    "icons/folder-icons/account.png"
}
