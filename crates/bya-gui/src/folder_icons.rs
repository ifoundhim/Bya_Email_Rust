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
    let lower = name.to_ascii_lowercase();
    let leaf = lower.rsplit('/').next().unwrap_or(&lower).trim();
    let tokens: Vec<&str> = leaf
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let has = |words: &[&str]| {
        words.iter().any(|w| leaf == *w || tokens.contains(w))
    };
    let negated = tokens
        .iter()
        .any(|t| matches!(*t, "not" | "no" | "non" | "anti" | "não" | "nao"));
    if has(&["inbox", "entrada", "caixa de entrada"]) {
        "icons/folder-icons/inbox.png"
    } else if has(&["draft", "drafts", "rascunho", "rascunhos"]) {
        "icons/folder-icons/drafts.png"
    } else if has(&["sent", "enviado", "enviados", "enviadas"]) {
        "icons/folder-icons/sent.png"
    } else if !negated && has(&["junk", "spam", "lixo eletrônico", "lixo eletronico"]) {
        "icons/folder-icons/spam.png"
    } else if has(&["trash", "lixeira", "deleted", "excluídos", "excluidos"]) {
        "icons/folder-icons/trash.png"
    } else if has(&["archive", "archived", "arquivo morto", "arquivo"]) {
        "icons/folder-icons/archive.png"
    } else if has(&["outbox", "saved", "caixa de saída", "caixa de saida"]) {
        "icons/folder-icons/outbox.png"
    } else if has(&["deferred", "snoozed", "adiados", "adiadas"]) {
        "icons/folder-icons/clock.png"
    } else {
        "icons/folder-icons/folder.png"
    }
}

pub fn account_icon_path() -> &'static str {
    "icons/folder-icons/account.png"
}
