// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! VIP correspondents in the GUI: the VIP menu (message row context
//! menu and reading-pane More menu), the colored highlight in the
//! message list and reading header, and the VIP section of Settings.
//! Definitions live in `bya_core::VipSet` (`<profile>/vip-senders.json`).
//! A VIP sender is protected from automatic junk classification and
//! filters, and its mail is highlighted in the chosen color.

use super::*;
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use bya_core::tags as tagmod;

/// Colors offered for VIP highlighting. Names keep the picker readable
/// without relying on color alone.
pub(crate) const VIP_COLORS: [(&str, &str); 10] = [
    ("Amarelo", "#f2b705"),
    ("Laranja", "#ff8a00"),
    ("Dourado", "#c99a06"),
    ("Vermelho", "#e5484d"),
    ("Verde", "#2f9e44"),
    ("Azul", "#3b82f6"),
    ("Roxo", "#8b5cf6"),
    ("Rosa", "#d6336c"),
    ("Turquesa", "#0d9488"),
    ("Cinza", "#8c959f"),
];

/// Text inputs this module owns (created with the others).
pub(crate) const VIP_INPUTS: [FieldId; 1] = [FieldId::VipEmail];

pub(crate) fn default_color() -> &'static str {
    VIP_COLORS[0].1
}

pub(crate) fn vip_hsla(hex: &str) -> Hsla {
    rgb(tagmod::color_rgb(hex).unwrap_or(0x8c959f)).into()
}

pub(crate) fn color_name(hex: &str) -> String {
    VIP_COLORS
        .iter()
        .find(|(_, c)| c.eq_ignore_ascii_case(hex))
        .map(|(n, _)| n.to_string())
        .unwrap_or_else(|| hex.to_string())
}

fn swatch(color: Hsla, size_px: f32) -> gpui::Div {
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_none()
        .rounded_full()
        .bg(color)
}

impl ByaMailApp {
    /// Highlight color of the VIP entry matching a raw From header (if
    /// any address in it is a VIP sender).
    pub(crate) fn vip_color_for_addresses(&self, from: &str) -> Option<Hsla> {
        bya_mime::parse_address_list(from)
            .iter()
            .find_map(|a| self.vip_set.color_for(&a.email).map(vip_hsla))
    }

    /// `(email, color)` of the VIP sender of a loaded message.
    pub(crate) fn vip_for_message(&self, msg: &Message) -> Option<(String, Hsla)> {
        msg.from.iter().find_map(|a| {
            self.vip_set
                .get(&a.email)
                .map(|v| (v.email.clone(), vip_hsla(&v.color)))
        })
    }

    /// Email + current color used by the VIP menu for a From header.
    pub(crate) fn vip_menu_fields(&self, from: &str) -> (Option<String>, Option<String>) {
        let addrs = bya_mime::parse_address_list(from);
        if let Some(v) = addrs.iter().find_map(|a| self.vip_set.get(&a.email)) {
            return (Some(v.email.clone()), Some(v.color.clone()));
        }
        let email = addrs
            .first()
            .map(|a| a.email.clone())
            .or_else(|| extract_email(from));
        (email, None)
    }

    pub(crate) fn open_vip_settings(&mut self) {
        self.blur_fields();
        self.vip_set = VipSet::load(&self.profile_dir);
        if self.new_vip_color.is_empty() {
            self.new_vip_color = default_color().to_string();
        }
        self.settings_tab = SettingsTab::Vip;
        self.show_accounts = false;
        self.show_settings = true;
    }

    pub(crate) fn save_vip_set(&mut self) {
        if let Err(e) = self.vip_set.save(&self.profile_dir) {
            self.set_status(format!("Could not save VIP senders: {}", e));
        }
    }

    pub(crate) fn add_vip_from_settings(&mut self) {
        let raw = self.new_vip_email.trim().to_string();
        let color = self.new_vip_color.clone();
        if !self.vip_set.add(&raw, &color) {
            self.set_status("Digite um endereço de e-mail válido");
            return;
        }
        self.save_vip_set();
        let email = raw.trim().to_ascii_lowercase();
        // A VIP is never junk: drop any explicit block for this sender.
        let mut blocked = bya_core::JunkSenders::load(&self.profile_dir);
        blocked.remove(&email);
        let _ = blocked.save(&self.profile_dir);
        self.new_vip_email.clear();
        self.set_status(format!("VIP adicionado: {}", email));
    }

    pub(crate) fn remove_vip(&mut self, email: &str) {
        if self.vip_set.remove(email) {
            self.save_vip_set();
            self.set_status(format!("VIP removido: {}", email));
        }
    }

    /// Apply a VIP menu op (`vip:<#hex>` / `vip-remove`) to the sender
    /// of message `id` in `folder`.
    pub(crate) fn apply_vip_op(&mut self, folder: &str, id: &str, op: &str) {
        let msg = match self.store.read_message(folder, id) {
            Ok(m) => m,
            Err(e) => {
                self.set_status(format!("VIP failed: {}", e));
                return;
            }
        };
        let emails: Vec<String> = msg
            .from
            .iter()
            .map(|a| a.email.clone())
            .filter(|e| e.contains('@'))
            .collect();
        if emails.is_empty() {
            self.set_status("Remetente sem endereço de e-mail");
            return;
        }
        if let Some(hex) = op.strip_prefix("vip:") {
            for e in &emails {
                self.vip_set.add(e, hex);
            }
            self.save_vip_set();
            // VIP protection overrides the explicit junk-sender block.
            let mut blocked = bya_core::JunkSenders::load(&self.profile_dir);
            for e in &emails {
                blocked.remove(e);
            }
            let _ = blocked.save(&self.profile_dir);
            let mut moved = false;
            if special_folder(folder) == Some(SpecialFolder::Junk) {
                let inbox = scoped_sibling(folder, FOLDER_INBOX);
                if !self.store.folder_exists(&inbox) {
                    let _ = self.store.create_folder(&inbox);
                }
                if self.store.move_message(folder, id, &inbox).is_ok() {
                    moved = true;
                }
            }
            let who = emails.first().cloned().unwrap_or_default();
            self.set_status(format!("VIP: {} ({})", who, color_name(hex)));
            if moved {
                self.push_requested = true;
                self.refresh_folders();
                self.refresh_messages();
            }
        } else if op == "vip-remove" {
            for e in &emails {
                self.vip_set.remove(e);
            }
            self.save_vip_set();
            let who = emails.first().cloned().unwrap_or_default();
            self.set_status(format!("VIP removido: {}", who));
        }
    }

    /// Color dropdown: swatch + color name per entry.
    fn vip_color_picker(
        &self,
        id: SharedString,
        current: &str,
        cx: &mut Context<Self>,
        set: impl Fn(&mut ByaMailApp, &str) + 'static,
    ) -> gpui::AnyElement {
        let entity = cx.weak_entity();
        let set = std::rc::Rc::new(set);
        let current = current.to_string();
        Button::new(id)
            .small()
            .outline()
            .label(color_name(&current))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _w, _cx| {
                for (name, hex) in VIP_COLORS {
                    let entity = entity.clone();
                    let set = set.clone();
                    let color = vip_hsla(hex);
                    menu = menu.item(
                        PopupMenuItem::element(move |_w, _cx| {
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(swatch(color, 10.0))
                                .child(name)
                        })
                        .checked(hex.eq_ignore_ascii_case(&current))
                        .on_click(move |_ev, _w, cx| {
                            let _ = entity.update(cx, |app, cx| {
                                set(app, hex);
                                cx.notify();
                            });
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// Settings › VIP: the VIP sender list (color, remove) and add row.
    pub(crate) fn vip_settings(&self, p: &Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div().flex().flex_col().gap_1().child(Self::settings_section(p, "VIP"));
        col = col.child(
            div()
                .px(px(12.0))
                .pb_1()
                .text_xs()
                .text_color(p.muted)
                .child(
                    "E-mails de remetentes VIP nunca vão para o Spam — mesmo com filtro \
                     automático, regras ou lista de bloqueio — e ficam destacados na cor \
                     escolhida. Marque um remetente pelo botão direito na mensagem ou pelo \
                     menu Mais (⋯), ou adicione o endereço abaixo.",
                ),
        );
        for v in &self.vip_set.senders {
            let email = v.email.clone();
            let email_del = v.email.clone();
            let color = vip_hsla(&v.color);
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px(px(12.0))
                    .py(px(5.0))
                    .child(swatch(color, 10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(p.fg)
                            .child(v.email.clone()),
                    )
                    .child(self.vip_color_picker(
                        SharedString::from(format!("vip-color-{}", v.email)),
                        &v.color,
                        cx,
                        move |app, hex| {
                            app.vip_set.set_color(&email, hex);
                            app.save_vip_set();
                            app.set_status(format!("Cor de VIP atualizada: {}", email));
                        },
                    ))
                    .child(self.icon_button(
                        SharedString::from(format!("vip-del-{}", v.email)),
                        KitIcon::Trash,
                        &format!("Remover VIP “{}”", v.email),
                        true,
                        cx,
                        move |app, _cx| app.remove_vip(&email_del),
                    )),
            );
        }
        if self.vip_set.senders.is_empty() {
            col = col.child(
                div()
                    .px(px(12.0))
                    .py(px(5.0))
                    .text_sm()
                    .text_color(p.muted)
                    .child(
                        "Nenhum remetente VIP. Adicione um endereço abaixo ou marque uma \
                         mensagem como VIP.",
                    ),
            );
        }
        let can_add = !self.new_vip_email.trim().is_empty();
        col.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px(px(12.0))
                .pt_1()
                .child(self.text_input(FieldId::VipEmail, "vip-new-email", false, cx))
                .child(self.vip_color_picker(
                    "vip-new-color".into(),
                    &self.new_vip_color,
                    cx,
                    |app, hex| app.new_vip_color = hex.to_string(),
                ))
                .child(self.button(
                    "vip-add",
                    "Adicionar VIP",
                    BtnStyle::Normal,
                    can_add,
                    cx,
                    |app, _cx| app.add_vip_from_settings(),
                )),
        )
        .into_any_element()
    }

    /// Fill the VIP submenu: one color per VIP highlight, Remove VIP and
    /// Manage VIPs…. `row_id` selects that row first (row context menu);
    /// `None` acts on the current selection (reading-pane More menu).
    pub(crate) fn fill_vip_menu(
        mut menu: PopupMenu,
        app: gpui::WeakEntity<ByaMailApp>,
        vip_email: Option<String>,
        current_color: Option<String>,
        row_id: Option<String>,
    ) -> PopupMenu {
        let has_sender = vip_email.is_some();
        let run = |app: &gpui::WeakEntity<ByaMailApp>,
                   row_id: &Option<String>,
                   op: String,
                   cx: &mut App| {
            let row_id = row_id.clone();
            let _ = app.update(cx, move |app, cx| {
                app.blur_fields();
                if let Some(id) = &row_id {
                    app.select_for_action(id);
                }
                app.act_selected(&op);
                cx.notify();
            });
        };
        for (name, hex) in VIP_COLORS {
            let color = vip_hsla(hex);
            let checked = current_color
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(hex));
            let app = app.clone();
            let row_id = row_id.clone();
            let op = format!("vip:{}", hex);
            menu = menu.item(
                PopupMenuItem::element(move |_w, _cx| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .min_w(px(140.0))
                        .child(swatch(color, 10.0))
                        .child(name)
                })
                .checked(checked)
                .disabled(!has_sender)
                .on_click(move |_ev, _w, cx| run(&app, &row_id, op.clone(), cx)),
            );
        }
        let remove_app = app.clone();
        let remove_id = row_id.clone();
        menu = menu.separator().item(
            PopupMenuItem::new("Remover VIP".to_string())
                .disabled(current_color.is_none())
                .on_click(move |_ev, _w, cx| {
                    run(&remove_app, &remove_id, "vip-remove".into(), cx)
                }),
        );
        menu.item(
            PopupMenuItem::new("Gerenciar VIPs…".to_string()).on_click(move |_ev, _w, cx| {
                let _ = app.update(cx, |app, cx| {
                    app.open_vip_settings();
                    cx.notify();
                });
            }),
        )
    }
}
