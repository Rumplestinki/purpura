//! Panel de chat: mensajes, entrada y momentos (la tarjeta de usuario está en `user_card`).

use std::sync::Arc;

use eframe::egui::{self, Color32, RichText, Sense};

use super::chat_store::ChannelChat;
use super::moderation::{ChatCommand, Moderation, PendingKind, normalize_me, parse_command};
use super::{App, BadgeMap, ChatTab, UserCard, layout, style, widgets};
use crate::chat::{ChatCmd, ChatLine, ChatNotice, LineKind, ReplyTarget, Token};
use crate::images::{ImageCache, ImgKind};

pub(super) enum LineAction {
    None,
    Card(Box<UserCard>),
    OpenChannel(String),
    Unban(String),
    Reply(String, String),
    ReplyMessage(ReplyTarget),
    Mention(String),
    Delete(String),
    Timeout(String, String, u32),
    Ban(String, String),
    Warn(String, String),
    Ignore(String),
}

/// Pulso de la pestaña «Momentos (n)» al registrarse uno.
const MOMENT_PULSE_SECS: f32 = 0.25;

/// Tinte de acento (0–1) de la pestaña «Momentos (n)» `since` después del último momento y
/// si hay que repintar en el siguiente fotograma: arranca teñida y vuelve a su color en
/// `dur` segundos; fuera de esa ventana (o con `dur == 0`) ni tiñe ni repinta.
fn moment_pulse(since: Option<std::time::Duration>, dur: f32) -> (f32, bool) {
    let Some(since) = since else {
        return (0.0, false);
    };
    let t = since.as_secs_f32();
    if dur <= 0.0 || t >= dur {
        return (0.0, false);
    }
    (1.0 - t / dur, true)
}

impl App {
    /// Chat a la derecha. Si el ancho guardado no cabe, se usa un panel aparte de ancho fijo
    /// para que el redimensionable conserve el ancho elegido cuando la ventana vuelva a crecer.
    pub(super) fn draw_chat_panel(&mut self, ui: &mut egui::Ui, max_width: f32) {
        let frame = egui::Frame::new()
            .fill(style::panel())
            .inner_margin(egui::Margin::symmetric(8, 6));
        if self.cfg.chat_width > max_width {
            egui::Panel::right("chat_panel_fit")
                .exact_size(max_width)
                .resizable(false)
                .frame(frame)
                .show(ui, |ui| self.draw_chat_contents(ui));
            return;
        }
        let resp = egui::Panel::right("chat_panel")
            .resizable(true)
            .default_size(self.cfg.chat_width)
            .size_range(layout::MIN_CHAT_W..=max_width)
            .frame(frame)
            .show(ui, |ui| self.draw_chat_contents(ui));
        let w = resp.response.rect.width();
        if super::user_resized(ui.ctx(), w, self.cfg.chat_width) {
            self.cfg.chat_width = w;
            self.mark_dirty();
        }
    }

    /// Chat debajo del vídeo (ventana estrecha pero alta).
    pub(super) fn draw_chat_bottom(&mut self, ui: &mut egui::Ui, height: f32) {
        let resp = egui::Panel::bottom("chat_bottom")
            .exact_size(height)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(style::panel())
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| self.draw_chat_contents(ui));
        let r = resp.response.rect;
        ui.painter().hline(
            r.x_range(),
            r.top(),
            egui::Stroke::new(1.0, style::border()),
        );
    }

    pub(super) fn draw_chat_contents(&mut self, ui: &mut egui::Ui) {
        let Some(login) = self.focused_chat_login() else {
            self.clear_all_chat_pauses();
            widgets::empty_state(
                ui,
                "💬",
                "Sin chat",
                "El chat sólo está disponible en directos.",
            );
            return;
        };
        self.draw_focused_chat(ui, &login);
    }

    pub(super) fn draw_focused_chat(&mut self, ui: &mut egui::Ui, login: &str) {
        let Some(mut chat) = self.chats.remove(login) else {
            widgets::loading(ui);
            return;
        };

        // Pestañas, herramientas y modos del chat en una sola fila (el canal ya se ve bajo el
        // vídeo: no hace falta repetirlo aquí).
        let modes = chat_modes(&chat);
        let mut chat_tabs =
            widgets::TabGroup::new(ui.scope_id().with(("chat_tabs", chat.login.as_str())));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if widgets::nav_tab(ui, &mut chat_tabs, "Chat", chat.tab == ChatTab::Chat, 13.0)
                .clicked()
            {
                chat.tab = ChatTab::Chat;
            }
            let moments_label = if chat.unread_moments > 0 {
                format!("🔥 Momentos ({})", chat.unread_moments)
            } else {
                format!("Momentos ({})", chat.moments.len())
            };
            let since_moment = chat.last_moment_at.map(|at| at.elapsed());
            let (pulse, pulsing) = moment_pulse(since_moment, style::motion(MOMENT_PULSE_SECS));
            if pulsing {
                ui.ctx().request_repaint();
            }
            if widgets::nav_tab_tinted(
                ui,
                &mut chat_tabs,
                &moments_label,
                chat.tab == ChatTab::Moments,
                13.0,
                pulse,
            )
            .clicked()
            {
                chat.tab = ChatTab::Moments;
                chat.unread_moments = 0;
            }
            let popped = self.chat_window;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.chat_tools_row(ui, &mut chat, popped);
                mode_tags(ui, &modes);
            });
        });
        let line = ui.cursor().top() - 1.0;
        ui.painter().hline(
            ui.max_rect().x_range(),
            line,
            egui::Stroke::new(1.0, style::border()),
        );
        chat_tabs.finish(ui);
        ui.add_space(4.0);

        match chat.tab {
            ChatTab::Chat => self.draw_chat_tab(ui, &mut chat),
            ChatTab::Moments => {
                self.resume_chat_and_others(&mut chat);
                self.draw_moments_tab(ui, &mut chat);
            }
        }
        self.chats.insert(login.to_string(), chat);
    }

    /// Nombre visible del canal (el de la API si ya se conoce).
    fn display_name(&self, login: &str) -> String {
        self.stream_info
            .get(login)
            .map(|s| s.user_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| login.to_string())
    }

    fn draw_chat_tab(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        // La confirmación de moderación va arriba: así se reserva su sitio antes de medir la lista.
        self.draw_pending(ui, chat);

        let preview_tokens = self.cached_input_preview(ui.ctx(), chat);
        let preview_h = if preview_tokens.is_some() {
            (self.cfg.chat_font_size * 2.0).round() + 16.0
        } else {
            0.0
        };

        // Mensajes, o la tarjeta del usuario elegido en su lugar.
        let input_h = 64.0 + if chat.reply_to.is_some() { 44.0 } else { 0.0 } + preview_h;
        // Con poco sitio (chat debajo y una confirmación abierta) la lista cede antes que la
        // entrada, que debe seguir visible.
        let list_h = (ui.available_height() - input_h).max(30.0);
        let actions = if chat.user_card.is_some() {
            self.resume_chat_and_others(chat);
            self.draw_user_card(ui, chat, list_h)
        } else {
            self.draw_chat_list(ui, chat, list_h)
        };

        for a in actions {
            self.apply_line_action(chat, a);
        }

        // Entrada.
        ui.add_space(4.0);
        if let Some(target) = chat.reply_to.clone()
            && draw_reply_banner(ui, &target, chat.picker.open)
        {
            chat.reply_to = None;
        }
        if let Some(tokens) = preview_tokens.as_deref() {
            draw_input_preview(ui, tokens, self.cfg.chat_font_size, &mut self.images);
        }
        let logged = self.logged_in();
        let input_id = egui::Id::unique(("chat_input", chat.login.as_str()));
        // En el chat combinado del mosaico se escribe en el canal que tiene el sonido.
        let hint = if !logged {
            "Inicia sesión para escribir".to_string()
        } else if self.combined_chat_active() {
            format!(
                "Enviar a {} (el canal con sonido)",
                self.display_name(&chat.login)
            )
        } else {
            "Enviar un mensaje (Tab completa emotes y nombres)".to_string()
        };
        let panel = ui.max_rect();
        let mut picker_button: Option<egui::Rect> = None;
        let row = ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 30.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if logged {
                    let b = widgets::ghost_button("☺", 17.0).selected(chat.picker.open);
                    let r = ui.add(b).on_hover_text("Emotes");
                    if r.clicked() {
                        chat.picker.open = !chat.picker.open;
                    }
                    picker_button = Some(r.rect);
                }
                ui.add_enabled(
                    logged,
                    egui::TextEdit::singleline(&mut chat.input)
                        .id(input_id)
                        .hint_text(hint)
                        .desired_width(ui.available_width())
                        .lock_focus(true)
                        .char_limit(500),
                )
            },
        );
        let resp = row.inner;
        if chat.picker.open {
            let ctx = ui.ctx().clone();
            self.draw_emote_picker(
                &ctx,
                chat,
                row.response.rect,
                panel,
                input_id,
                picker_button,
            );
        }
        if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Tab)) {
            self.autocomplete(ui.ctx(), input_id, chat);
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let text = chat.input.trim().to_string();
            if !text.is_empty() {
                self.send_chat(chat, text);
                chat.input.clear();
            }
            resp.request_focus();
        }
        if !logged && ui.link("Iniciar sesión").clicked() {
            self.navigate(super::Page::Settings);
        }
    }

    /// `margin`: margen vertical según la densidad; `tag`: canal del mensaje (chat combinado).
    pub(super) fn draw_line(
        &mut self,
        ui: &mut egui::Ui,
        line: &ChatLine,
        font: f32,
        is_mod: bool,
        margin: i8,
        tag: Option<&str>,
    ) -> LineAction {
        if let Some(notice) = &line.notice {
            let ctx = NoticeRenderCtx {
                font,
                show_timestamps: self.cfg.show_timestamps,
                show_badges: self.cfg.show_badges,
                tag,
                channel_badges: self.channel_badges.get(&line.channel),
                global_badges: &self.global_badges,
            };
            return draw_notice_card(ui, line, notice, &ctx, &mut self.images);
        }
        let mut action = LineAction::None;
        let bg = if line.mention {
            Some(style::MENTION_BG)
        } else if line.highlight {
            Some(style::highlight_bg())
        } else if line.kind == LineKind::System {
            Some(tint_surface(style::accent(), 0.10))
        } else {
            None
        };
        let focused_channel = self.tiles.get(self.focused).and_then(|t| t.chat_login());
        let can_reply = can_reply_to_line(line, focused_channel, tag);
        let frame = egui::Frame::new()
            .fill(bg.unwrap_or(Color32::TRANSPARENT))
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(4, margin));
        let row_resp = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(sys) = &line.system_text {
                ui.label(
                    RichText::new(sys)
                        .italics()
                        .size(font - 1.0)
                        .color(style::accent_soft()),
                );
            }
            if line.kind == LineKind::System && line.text.trim().is_empty() {
                return;
            }
            if line.text.is_empty() && line.display.is_empty() {
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
                if self.cfg.show_timestamps {
                    ui.label(widgets::dim(line.time.format("%H:%M").to_string()).size(font - 3.0));
                }
                if let Some(channel) = tag {
                    widgets::tag(ui, channel, style::name_color(channel), style::panel_hi());
                }
                if let Some((who, text)) = &line.reply_to {
                    let snippet = truncate_reply_preview(text, 40);
                    let reply_label = if snippet.is_empty() {
                        format!("↩ @{who}")
                    } else {
                        format!("↩ @{who}: {snippet}")
                    };
                    ui.label(widgets::dim(reply_label).size(font - 3.0));
                    ui.end_row();
                }
                if self.cfg.show_badges {
                    draw_badges(
                        ui,
                        &line.badges,
                        self.channel_badges.get(&line.channel),
                        &self.global_badges,
                        &mut self.images,
                        font + 2.0,
                    );
                }
                let color = line
                    .color
                    .map(style::readable)
                    .unwrap_or_else(|| style::name_color(&line.login));
                let name = ui.add(
                    egui::Label::new(author_label_job(
                        &line.display,
                        color,
                        font,
                        line.kind != LineKind::Action,
                        ui.text_valign(),
                    ))
                    .sense(Sense::click()),
                );
                if name.clicked() {
                    action = LineAction::Card(Box::new(UserCard::from_line(line)));
                }
                name.context_menu(|ui| {
                    if can_reply && ui.button("↩ Responder").clicked() {
                        action = LineAction::ReplyMessage(ReplyTarget {
                            id: line.id.clone(),
                            author: line.display.clone(),
                            text: line.text.clone(),
                        });
                        ui.close();
                    }
                    if ui.button("@ Mencionar").clicked() {
                        action = LineAction::Mention(line.display.clone());
                        ui.close();
                    }
                    if ui.button("📋 Copiar mensaje").clicked() {
                        ui.ctx().copy_text(line.text.clone());
                        ui.close();
                    }
                    if ui.button("🚫 Ignorar a este usuario").clicked() {
                        action = LineAction::Ignore(line.login.clone());
                        ui.close();
                    }
                    if is_mod {
                        ui.separator();
                        if ui.button("🗑 Borrar mensaje").clicked() {
                            action = LineAction::Delete(line.id.clone());
                            ui.close();
                        }
                        if ui.button("⏱ Expulsar 10 min").clicked() {
                            action =
                                LineAction::Timeout(line.login.clone(), line.user_id.clone(), 600);
                            ui.close();
                        }
                        if ui.button("⛔ Banear…").clicked() {
                            action = LineAction::Ban(line.login.clone(), line.user_id.clone());
                            ui.close();
                        }
                    }
                });
                if line.deleted {
                    ui.label(widgets::dim("‹mensaje eliminado›").italics().size(font));
                    return;
                }
                let text_color = if line.kind == LineKind::Action {
                    color
                } else {
                    style::TEXT
                };
                draw_tokens(ui, &line.tokens, font, text_color, &mut self.images);
                if let Some(bits) = line.bits {
                    ui.label(
                        RichText::new(format!("💎 {bits}"))
                            .size(font - 1.0)
                            .color(style::accent()),
                    );
                }
            });
        });
        if matches!(action, LineAction::None)
            && let Some(target) =
                draw_hover_reply_button(ui, row_resp.response.rect, line, can_reply)
        {
            action = LineAction::ReplyMessage(target);
        }
        action
    }

    fn apply_line_action(&mut self, chat: &mut ChannelChat, action: LineAction) {
        match action {
            LineAction::None => {}
            LineAction::Card(card) => self.open_user_card(chat, *card),
            LineAction::OpenChannel(login) => self.navigate(super::Page::Channel(login)),
            LineAction::Unban(login) => self.moderate(chat, Moderation::Unban(login)),
            LineAction::Reply(id, name) => {
                let target = resolve_reply_from_chat(chat, id, name);
                set_reply_target(chat, target);
            }
            LineAction::ReplyMessage(target) => set_reply_target(chat, target),
            LineAction::Mention(name) => {
                if !chat.input.is_empty() && !chat.input.ends_with(' ') {
                    chat.input.push(' ');
                }
                chat.input.push_str(&format!("@{name} "));
            }
            LineAction::Delete(id) => self.moderate(chat, Moderation::Delete(id)),
            LineAction::Timeout(login, uid, secs) => {
                self.moderate(chat, Moderation::Timeout(login, uid, secs, String::new()))
            }
            // Banear y advertir piden confirmación (un clic por error no debe banear a nadie).
            LineAction::Ban(login, uid) => self.ask(chat, PendingKind::Ban, login, uid),
            LineAction::Warn(login, uid) => self.ask(chat, PendingKind::Warn, login, uid),
            LineAction::Ignore(login) => {
                let text = if self.toggle_ignored(&login) {
                    format!(
                        "Ignoras a {login}: sus mensajes no se mostrarán. Se deshace en su ficha o en Ajustes → Chat."
                    )
                } else {
                    format!("Ya no ignoras a {login}.")
                };
                chat.local_notice(&text);
                chat.user_card = None;
            }
        }
    }

    fn autocomplete(&self, ctx: &egui::Context, id: egui::Id, chat: &mut ChannelChat) {
        let start = chat.input.rfind(' ').map(|i| i + 1).unwrap_or(0);
        let word = chat.input[start..].to_string();
        if word.is_empty() {
            return;
        }
        let (prefix, at) = match word.strip_prefix('@') {
            Some(w) => (w.to_lowercase(), true),
            None => (word.to_lowercase(), false),
        };
        let mut candidates: Vec<String> = chat
            .chatters
            .iter()
            .rev()
            .filter(|n| n.to_lowercase().starts_with(&prefix))
            .map(|n| format!("@{n}"))
            .collect();
        if !at {
            let mut emotes: Vec<&String> = chat
                .emotes
                .keys()
                .chain(self.global_emotes.keys())
                .filter(|c| c.to_lowercase().starts_with(&prefix))
                .collect();
            emotes.sort();
            emotes.dedup();
            candidates.splice(0..0, emotes.into_iter().cloned());
        }
        if candidates.is_empty() {
            return;
        }
        // Si la palabra ya es un candidato, se pasa al siguiente (Tab repetido).
        let next = candidates
            .iter()
            .position(|c| c.eq_ignore_ascii_case(&word))
            .map(|i| (i + 1) % candidates.len())
            .unwrap_or(0);
        chat.input.replace_range(start.., &candidates[next]);
        chat.input.push(' ');
        if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
            let end = chat.input.chars().count();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(end),
                )));
            state.store(ctx, id);
        }
    }

    fn send_chat(&mut self, chat: &mut ChannelChat, text: String) {
        let text = normalize_me(&text);
        if let Some(cmd) = text.strip_prefix('/') {
            match parse_command(cmd) {
                ChatCommand::Send => {}
                ChatCommand::Help => {
                    chat.local_notice(super::moderation::help());
                    return;
                }
                ChatCommand::Error(e) => {
                    chat.local_notice(&e);
                    return;
                }
                // Escrito a mano: se ejecuta sin pedir confirmación.
                ChatCommand::Mod(action) => {
                    self.moderate(chat, action);
                    return;
                }
            }
        }
        let session = self.session().map(|s| (s.user_id, s.login));
        let (cmd, own_line) = prepare_outgoing_chat(
            chat,
            text,
            session
                .as_ref()
                .map(|(uid, login)| (uid.as_str(), login.as_str())),
            &self.global_emotes,
        );
        let _ = self.chat_tx.send(cmd);
        // Twitch no reenvía nuestros propios mensajes: se añaden localmente.
        if let Some(line) = own_line {
            chat.push_chat_line(line);
        }
    }

    /// Obtiene los tokens de vista previa del cuadro de entrada (sólo si contienen algún emote
    /// conocido), reutilizando la caché en memoria temporal de `egui` para no tokenizar por fotograma.
    fn cached_input_preview(
        &self,
        ctx: &egui::Context,
        chat: &ChannelChat,
    ) -> Option<Arc<[Token]>> {
        if chat.input.trim().is_empty() {
            return None;
        }
        let catalog = InputEmoteCatalog {
            twitch: &chat.twitch_emotes,
            twitch_ver: chat.twitch_emotes_ver,
            channel: &chat.emotes,
            channel_ver: chat.emotes_ver,
            global: &self.global_emotes,
            global_ver: self.global_emotes_ver,
        };
        let id = egui::Id::unique(("chat_input_preview", chat.login.as_str()));
        ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<InputPreviewCache>(id);
            cache.get_or_build(&chat.input, &catalog)
        })
    }

    fn draw_moments_tab(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        chat.unread_moments = 0;
        ui.label(
            widgets::dim(format!(
                "Picos de actividad del chat. Puedes volver a ellos mientras sigan en el búfer de retroceso ({} min).",
                self.cfg.rewind_minutes
            ))
            .size(12.0),
        );
        if !self.cfg.moments_enabled {
            ui.label(RichText::new("La detección está desactivada en Ajustes.").color(style::WARN));
        }
        ui.add_space(6.0);
        let tile_idx = self
            .tiles
            .iter()
            .position(|t| t.live_login() == Some(chat.login.as_str()));
        let cache = tile_idx.and_then(|i| self.tiles[i].props().cache);
        let mut seek: Option<(usize, f64)> = None;
        let mut clip: Option<(usize, f64)> = None;
        egui::ScrollArea::vertical()
            .id_salt("moments")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if chat.moments.is_empty() {
                    ui.label(widgets::dim(
                        "Aún no hay momentos. Aparecerán cuando el chat explote. 🔥",
                    ));
                }
                for m in chat.moments.iter().rev() {
                    egui::Frame::new()
                        .fill(style::panel_hi())
                        .corner_radius(6)
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let ago = (chrono::Local::now() - m.at).num_seconds().max(0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("🔥 {}", m.at.format("%H:%M:%S")))
                                        .family(style::bold()),
                                );
                                ui.label(widgets::dim(format!(
                                    "hace {}",
                                    widgets::clock(ago as f64)
                                )));
                            });
                            ui.label(widgets::dim(format!(
                                "{} mensajes en 10 s (×{:.1} de lo normal)",
                                m.moment.messages, m.moment.ratio
                            )));
                            if !m.moment.top_words.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    for w in &m.moment.top_words {
                                        egui::Frame::new()
                                            .fill(style::accent_dim())
                                            .corner_radius(4)
                                            .inner_margin(egui::Margin::symmetric(6, 1))
                                            .show(ui, |ui| {
                                                ui.label(RichText::new(w).size(12.0));
                                            });
                                    }
                                });
                            }
                            let target = m.player_pos.map(|p| p - 8.0);
                            let available = match (tile_idx, target, cache) {
                                (Some(_), Some(t), Some((s, e))) => t >= s && t <= e,
                                _ => false,
                            };
                            ui.horizontal(|ui| {
                                let ver = ui.add_enabled(available, egui::Button::new("▶ Ver"));
                                if ver.clicked()
                                    && let (Some(i), Some(t)) = (tile_idx, target)
                                {
                                    seek = Some((i, t));
                                }
                                let c =
                                    ui.add_enabled(available, egui::Button::new("🎬 Guardar clip"));
                                if c.clicked()
                                    && let (Some(i), Some(t)) = (tile_idx, target)
                                {
                                    clip = Some((i, t + 8.0));
                                }
                                if !available {
                                    ui.label(widgets::dim("fuera del búfer").size(11.0));
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
            });
        if let Some((i, t)) = seek {
            self.seek_absolute(i, t);
        }
        if let Some((i, t)) = clip {
            self.save_clip(i, Some(t));
        }
    }
}

/// Catálogo de emotes y versiones que invalidan la caché de vista previa del campo de entrada.
struct InputEmoteCatalog<'a> {
    twitch: &'a [crate::helix::TwitchEmote],
    twitch_ver: u64,
    channel: &'a crate::emotes::EmoteMap,
    channel_ver: u64,
    global: &'a crate::emotes::EmoteMap,
    global_ver: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InputPreviewKey {
    text: String,
    twitch_ver: u64,
    channel_ver: u64,
    global_ver: u64,
}

/// Caché de tokenización para la vista previa de emotes al escribir: sólo vuelve a tokenizar
/// cuando cambia el texto o alguna versión de los catálogos de emotes.
#[derive(Debug, Clone, Default)]
struct InputPreviewCache {
    key: Option<InputPreviewKey>,
    tokens: Arc<[Token]>,
    has_emote: bool,
    rebuilds: usize,
}

impl InputPreviewCache {
    fn matches(&self, text: &str, catalog: &InputEmoteCatalog<'_>) -> bool {
        self.key.as_ref().is_some_and(|k| {
            k.text == text
                && k.twitch_ver == catalog.twitch_ver
                && k.channel_ver == catalog.channel_ver
                && k.global_ver == catalog.global_ver
        })
    }

    fn get_or_build(
        &mut self,
        text: &str,
        catalog: &InputEmoteCatalog<'_>,
    ) -> Option<Arc<[Token]>> {
        if self.matches(text, catalog) {
            return self.has_emote.then(|| Arc::clone(&self.tokens));
        }
        let body = text.strip_prefix("/me ").unwrap_or(text);
        let tokens: Arc<[Token]> = if body.trim().is_empty() {
            Arc::from([])
        } else {
            let (_, toks) =
                tokenize_own_message(body, catalog.twitch, catalog.channel, catalog.global);
            toks.into()
        };
        let has_emote = tokens.iter().any(|t| matches!(t, Token::Emote { .. }));
        self.key = Some(InputPreviewKey {
            text: text.to_string(),
            twitch_ver: catalog.twitch_ver,
            channel_ver: catalog.channel_ver,
            global_ver: catalog.global_ver,
        });
        self.tokens = Arc::clone(&tokens);
        self.has_emote = has_emote;
        self.rebuilds += 1;
        has_emote.then_some(tokens)
    }
}

/// Dibuja la línea de vista previa de emotes encima del cuadro de escritura, usando el mismo
/// dibujado de tokens que las líneas del chat y una etiqueta tenue «Vista previa».
fn draw_input_preview(ui: &mut egui::Ui, tokens: &[Token], font: f32, images: &mut ImageCache) {
    let frame = egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::border()))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 4));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
            ui.label(widgets::faint("Vista previa").size(11.0));
            draw_tokens(ui, tokens, font, style::TEXT, images);
        });
    });
    ui.add_space(3.0);
}

/// Regla única que decide si se puede responder a `line` (menú contextual y botón al pasar
/// el ratón): excluye tarjetas de aviso/sistema, mensajes borrados, mensajes sin id y, en el
/// chat combinado, los mensajes de otros canales distintos al enfocado.
fn can_reply_to_line(line: &ChatLine, focused_channel: Option<&str>, tag: Option<&str>) -> bool {
    if line.kind == LineKind::System || line.notice.is_some() || line.deleted || line.id.is_empty()
    {
        return false;
    }
    tag.is_none() || focused_channel == Some(line.channel.as_str())
}

/// Colapsa saltos de línea/espacios repetidos en una sola línea y recorta con «…» si supera
/// `max_chars` caracteres.
fn truncate_reply_preview(text: &str, max_chars: usize) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if max_chars == 0 {
        return String::new();
    }
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let keep = max_chars.saturating_sub(1);
    let mut cut: String = collapsed.chars().take(keep).collect();
    let trimmed = cut.trim_end().len();
    cut.truncate(trimmed);
    cut.push('…');
    cut
}

fn hover_reply_button_rect(row_rect: egui::Rect) -> egui::Rect {
    let size = egui::vec2(24.0, 20.0);
    let x = (row_rect.right() - size.x - 3.0).max(row_rect.left());
    let y = row_rect.top() + ((row_rect.height() - size.y).max(0.0) * 0.5).min(4.0);
    egui::Rect::from_min_size(egui::pos2(x, y), size)
}

/// Muestra el botón «↩» a la derecha únicamente en la fila bajo el ratón (sin desplazar el
/// texto de la línea). Devuelve el objetivo de respuesta si se pulsa.
fn draw_hover_reply_button(
    ui: &mut egui::Ui,
    row_rect: egui::Rect,
    line: &ChatLine,
    can_reply: bool,
) -> Option<ReplyTarget> {
    if !can_reply || !ui.rect_contains_pointer(row_rect) {
        return None;
    }
    let btn_rect = hover_reply_button_rect(row_rect);
    let button = egui::Button::new(RichText::new("↩").size(12.0).color(style::TEXT))
        .fill(style::panel_hi())
        .stroke(egui::Stroke::new(1.0, style::border()))
        .corner_radius(4);
    let clicked = ui
        .push_id(("hover_reply", line.id.as_str()), |ui| {
            ui.put(btn_rect, button)
                .on_hover_text("Responder")
                .clicked()
        })
        .inner;
    clicked.then(|| ReplyTarget {
        id: line.id.clone(),
        author: line.display.clone(),
        text: line.text.clone(),
    })
}

/// Aviso de respuesta encima del campo de entrada: «Respuesta a @nombre:», una línea con el
/// texto original recortado con «…» y cancelación con ✕ o Esc. Devuelve `true` si se cancela.
fn draw_reply_banner(ui: &mut egui::Ui, target: &ReplyTarget, picker_open: bool) -> bool {
    let mut cancelled = !picker_open && ui.input(|i| i.key_pressed(egui::Key::Escape));
    let frame = egui::Frame::new()
        .fill(style::panel_hi())
        .stroke(egui::Stroke::new(1.0, style::border()))
        .corner_radius(4)
        .inner_margin(egui::Margin {
            left: 10,
            right: 6,
            top: 4,
            bottom: 4,
        });
    let resp = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Respuesta a @{}:", target.author))
                    .size(11.5)
                    .family(style::bold())
                    .color(style::accent_soft()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("✕")
                    .on_hover_text("Cancelar respuesta (Esc)")
                    .clicked()
                {
                    cancelled = true;
                }
            });
        });
        let preview = truncate_reply_preview(&target.text, 90);
        if !preview.is_empty() {
            ui.add(egui::Label::new(widgets::dim(preview).size(11.5)).truncate());
        }
    });
    let rect = resp.response.rect;
    let bar = egui::Rect::from_min_max(rect.min, egui::pos2(rect.min.x + 2.5, rect.max.y));
    ui.painter().rect_filled(
        bar,
        egui::CornerRadius {
            nw: 4,
            sw: 4,
            ne: 0,
            se: 0,
        },
        style::accent(),
    );
    cancelled
}

fn set_reply_target(chat: &mut ChannelChat, target: ReplyTarget) {
    chat.reply_to = Some(target);
}

fn resolve_reply_from_chat(chat: &ChannelChat, id: String, author: String) -> ReplyTarget {
    let text = chat
        .lines
        .iter()
        .rev()
        .find(|l| l.id == id)
        .map(|l| l.text.clone())
        .unwrap_or_default();
    ReplyTarget { id, author, text }
}

/// Prepara la orden IRC y la línea local propia al enviar un mensaje, consumiendo `chat.reply_to`
/// y conservando tanto el id para `reply-parent-msg-id` como el texto original respondido.
fn prepare_outgoing_chat(
    chat: &mut ChannelChat,
    text: String,
    session: Option<(&str, &str)>,
    global_emotes: &crate::emotes::EmoteMap,
) -> (ChatCmd, Option<ChatLine>) {
    let reply = chat.reply_to.take();
    let cmd = ChatCmd::Say {
        channel: chat.login.clone(),
        text: text.clone(),
        reply_to: reply.as_ref().map(|r| r.id.clone()),
    };
    let own_line = session.map(|(user_id, login)| {
        let (is_action, body) = match text.strip_prefix("/me ") {
            Some(b) => (true, b.to_string()),
            None => (false, text),
        };
        let (twitch_emotes, tokens) =
            tokenize_own_message(&body, &chat.twitch_emotes, &chat.emotes, global_emotes);
        ChatLine {
            id: format!(
                "own-{}",
                chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
            ),
            channel: chat.login.clone(),
            user_id: user_id.to_string(),
            login: login.to_string(),
            display: login.to_string(),
            color: None,
            badges: Vec::new(),
            text: body,
            twitch_emotes,
            kind: if is_action {
                LineKind::Action
            } else {
                LineKind::Normal
            },
            system_text: None,
            notice: None,
            time: chrono::Local::now(),
            reply_to: reply.map(|r| (r.author, r.text)),
            bits: None,
            tokens,
            deleted: false,
            mention: false,
            highlight: false,
            historical: false,
        }
    });
    (cmd, own_line)
}

/// Aspecto visual de una tarjeta de aviso de Twitch (icono y color de acento).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoticeVisual {
    icon: &'static str,
    accent: Color32,
}

fn notice_visual(notice: &ChatNotice) -> NoticeVisual {
    match notice {
        ChatNotice::Sub { .. }
        | ChatNotice::Resub { .. }
        | ChatNotice::GiftPaidUpgrade
        | ChatNotice::PrimePaidUpgrade { .. } => NoticeVisual {
            icon: "👑",
            accent: style::accent(),
        },
        ChatNotice::SubGift { .. } | ChatNotice::SubMysteryGift { .. } => NoticeVisual {
            icon: "🎁",
            accent: style::accent(),
        },
        ChatNotice::Raid { .. } => NoticeVisual {
            icon: "⚡",
            accent: style::accent(),
        },
        ChatNotice::Announcement { color } => {
            let accent = match color.as_deref() {
                Some("BLUE") => Color32::from_rgb(59, 130, 246),
                Some("GREEN") => Color32::from_rgb(34, 197, 94),
                Some("ORANGE") => Color32::from_rgb(249, 115, 22),
                Some("PURPLE") => Color32::from_rgb(139, 92, 246),
                _ => style::accent(),
            };
            NoticeVisual {
                icon: "📣", accent
            }
        }
        ChatNotice::Other(_) => NoticeVisual {
            icon: "",
            accent: style::accent(),
        },
    }
}

/// Tiñe suavemente la superficie del tema con `accent` (`amount` en 0..1).
fn tint_surface(accent: Color32, amount: f32) -> Color32 {
    let base = style::surface();
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * amount).round() as u8;
    Color32::from_rgb(
        mix(base.r(), accent.r()),
        mix(base.g(), accent.g()),
        mix(base.b(), accent.b()),
    )
}

struct NoticeRenderCtx<'a> {
    font: f32,
    show_timestamps: bool,
    show_badges: bool,
    tag: Option<&'a str>,
    channel_badges: Option<&'a BadgeMap>,
    global_badges: &'a BadgeMap,
}

fn draw_badges(
    ui: &mut egui::Ui,
    badges: &[(String, String)],
    channel_badges: Option<&BadgeMap>,
    global_badges: &BadgeMap,
    images: &mut ImageCache,
    height: f32,
) {
    for (set, ver) in badges {
        let key = (set.clone(), ver.clone());
        let found = channel_badges
            .and_then(|m| m.get(&key))
            .or_else(|| global_badges.get(&key));
        if let Some((url, title)) = found
            && let Some(r) = widgets::inline_image(ui, images, url, ImgKind::Badge, height)
        {
            r.on_hover_text(title.as_str());
        }
    }
}

/// Dibuja una lista de tokens del chat (texto, emotes, enlaces y menciones).
fn draw_tokens(
    ui: &mut egui::Ui,
    tokens: &[Token],
    font: f32,
    text_color: Color32,
    images: &mut ImageCache,
) {
    let emote_h = (font * 2.0).round();
    for tok in tokens {
        match tok {
            Token::Text(t) => {
                ui.label(RichText::new(t).size(font).color(text_color));
            }
            Token::Emote {
                code, url, source, ..
            } => match widgets::inline_image(ui, images, url, ImgKind::Emote, emote_h) {
                Some(r) => {
                    r.on_hover_text(format!("{code} ({source})"));
                }
                None => {
                    ui.label(RichText::new(code).size(font).color(style::TEXT_DIM));
                }
            },
            Token::Link(url) => {
                let target = crate::chat::link_target(url);
                let tip = target.as_deref().unwrap_or("Abrir en el navegador");
                if ui
                    .link(RichText::new(url).size(font))
                    .on_hover_text(tip)
                    .clicked()
                    && let Some(target) = target
                {
                    let _ = open::that(target);
                }
            }
            Token::Mention(m) => {
                ui.label(
                    RichText::new(m)
                        .size(font)
                        .family(style::bold())
                        .color(style::TEXT),
                );
            }
        }
    }
}

/// Dibuja una tarjeta de aviso de Twitch (`USERNOTICE`) con borde izquierdo de acento,
/// fondo tintado suave, icono, texto en español y mensaje opcional del usuario dentro.
fn draw_notice_card(
    ui: &mut egui::Ui,
    line: &ChatLine,
    notice: &ChatNotice,
    ctx: &NoticeRenderCtx<'_>,
    images: &mut ImageCache,
) -> LineAction {
    let mut action = LineAction::None;
    let vis = notice_visual(notice);
    let font = ctx.font;
    let is_announcement = matches!(notice, ChatNotice::Announcement { .. });
    let is_other = matches!(notice, ChatNotice::Other(_));
    let text_es = crate::chat::format_notice(notice);
    let has_body = !line.tokens.is_empty() || !line.text.trim().is_empty();

    if is_other {
        let frame = egui::Frame::new()
            .fill(tint_surface(vis.accent, 0.10))
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(8, 5));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !text_es.is_empty() {
                ui.label(
                    RichText::new(&text_es)
                        .italics()
                        .size(font - 1.0)
                        .color(style::accent_soft()),
                );
            }
            if has_body {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
                    draw_tokens(ui, &line.tokens, font, style::TEXT, images);
                });
            }
        });
        return action;
    }

    let bg = tint_surface(vis.accent, 0.14);
    let frame = egui::Frame::new()
        .fill(bg)
        .corner_radius(4)
        .inner_margin(egui::Margin {
            left: 11,
            right: 8,
            top: 6,
            bottom: 6,
        });
    let resp = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let author_color = line
            .color
            .map(style::readable)
            .unwrap_or_else(|| style::name_color(&line.login));

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 1.0);
            if ctx.show_timestamps {
                ui.label(widgets::dim(line.time.format("%H:%M").to_string()).size(font - 3.0));
            }
            if let Some(channel) = ctx.tag {
                widgets::tag(ui, channel, style::name_color(channel), style::panel_hi());
            }
            if !vis.icon.is_empty() {
                ui.label(RichText::new(vis.icon).size(font));
            }
            if notice.shows_sender_in_header() && !line.display.is_empty() {
                let name = ui.add(
                    egui::Label::new(author_label_job(
                        &line.display,
                        author_color,
                        font,
                        false,
                        ui.text_valign(),
                    ))
                    .sense(Sense::click()),
                );
                if name.clicked() {
                    action = LineAction::Card(Box::new(UserCard::from_line(line)));
                }
            }
            if is_announcement {
                ui.label(
                    RichText::new(&text_es)
                        .size(font - 1.0)
                        .family(style::bold())
                        .color(vis.accent),
                );
            } else {
                ui.label(RichText::new(&text_es).size(font).color(style::TEXT));
            }
        });

        if has_body {
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
                if is_announcement {
                    if ctx.show_badges {
                        draw_badges(
                            ui,
                            &line.badges,
                            ctx.channel_badges,
                            ctx.global_badges,
                            images,
                            font + 2.0,
                        );
                    }
                    if !line.display.is_empty() {
                        let name = ui.add(
                            egui::Label::new(author_label_job(
                                &line.display,
                                author_color,
                                font,
                                true,
                                ui.text_valign(),
                            ))
                            .sense(Sense::click()),
                        );
                        if name.clicked() {
                            action = LineAction::Card(Box::new(UserCard::from_line(line)));
                        }
                    }
                }
                if !line.tokens.is_empty() {
                    draw_tokens(ui, &line.tokens, font, style::TEXT, images);
                } else {
                    ui.label(RichText::new(&line.text).size(font).color(style::TEXT));
                }
            });
        }
    });

    // Borde izquierdo de color acento, al estilo de las tarjetas de aviso de Twitch.
    let rect = resp.response.rect;
    let bar = egui::Rect::from_min_max(rect.min, egui::pos2(rect.min.x + 3.0, rect.max.y));
    ui.painter().rect_filled(
        bar,
        egui::CornerRadius {
            nw: 4,
            sw: 4,
            ne: 0,
            se: 0,
        },
        vis.accent,
    );
    action
}

/// Construye el `LayoutJob` del nombre de usuario en el chat, pegando `:` en fuente normal
/// para mensajes normales (las acciones `/me` van sin dos puntos).
fn author_label_job(
    display: &str,
    color: Color32,
    font: f32,
    with_colon: bool,
    valign: egui::Align,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        display,
        0.0,
        egui::TextFormat {
            font_id: style::bold_font(font),
            color,
            valign,
            ..Default::default()
        },
    );
    if with_colon {
        job.append(
            ":",
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::proportional(font),
                color: style::TEXT,
                valign,
                ..Default::default()
            },
        );
    }
    job
}

/// Modos activos del chat como etiquetas cortas con su explicación.
/// Modos del chat junto a las pestañas; si no caben todos, uno solo con la lista al pasar el
/// ratón.
fn mode_tags(ui: &mut egui::Ui, modes: &[(String, String)]) {
    if modes.is_empty() {
        return;
    }
    ui.add_space(4.0);
    ui.spacing_mut().item_spacing.x = 4.0;
    let needed: f32 = modes
        .iter()
        .map(|(text, _)| text.chars().count() as f32 * 7.0 + 18.0)
        .sum();
    if needed <= ui.available_width() - 8.0 {
        for (text, tip) in modes {
            widgets::tag(ui, text, style::TEXT_DIM, style::panel_hi()).on_hover_text(tip);
        }
        return;
    }
    let tip = modes
        .iter()
        .map(|(text, desc)| format!("{text} — {desc}"))
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    widgets::tag(
        ui,
        &format!("🔒 {}", modes.len()),
        style::TEXT_DIM,
        style::panel_hi(),
    )
    .on_hover_text(tip);
}

fn chat_modes(chat: &ChannelChat) -> Vec<(String, String)> {
    let mut modes = Vec::new();
    if let Some(s) = chat.slow_secs {
        modes.push((
            format!("🐢 {s} s"),
            format!("Modo lento: un mensaje cada {s} s"),
        ));
    }
    if chat.subs_only {
        modes.push(("⭐ Subs".into(), "Sólo suscriptores pueden escribir".into()));
    }
    if chat.emote_only {
        modes.push(("😀 Emotes".into(), "Sólo se permiten emotes".into()));
    }
    if chat.unique_chat {
        modes.push((
            "1× Únicos".into(),
            "Mensajes únicos: no se puede repetir un mensaje reciente".into(),
        ));
    }
    if let Some(m) = chat.followers_mins {
        let (tag, tip) = if m <= 0 {
            (
                "👥 Seguidores".to_string(),
                "Sólo seguidores pueden escribir".to_string(),
            )
        } else {
            let span = minutes_text(m);
            (
                format!("👥 {span}"),
                format!("Sólo seguidores con al menos {span} siguiendo el canal"),
            )
        };
        modes.push((tag, tip));
    }
    if chat.is_mod {
        modes.push(("🛡 Mod".into(), "Eres moderador en este canal".into()))
    }
    modes
}

/// Minutos en la unidad mayor exacta: 10080 → «1 sem.», 1440 → «1 día», 90 → «90 min».
fn minutes_text(m: i64) -> String {
    const UNITS: [(i64, &str, &str); 4] = [
        (10_080, "sem.", "sem."),
        (1440, "día", "días"),
        (60, "h", "h"),
        (1, "min", "min"),
    ];
    for (size, one, many) in UNITS {
        if m >= size && m % size == 0 {
            let n = m / size;
            return format!("{n} {}", if n == 1 { one } else { many });
        }
    }
    format!("{m} min")
}

/// Separa los mensajes anteriores (historial) de los que llegan en directo.
pub(super) fn history_divider(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let w = ui.available_width();
        let label = widgets::faint("mensajes anteriores ↑ · en directo ↓").size(11.0);
        let galley_w = 190.0;
        let side = ((w - galley_w) / 2.0 - 8.0).max(0.0);
        let y = ui.cursor().center().y + 6.0;
        let x = ui.cursor().left();
        let stroke = egui::Stroke::new(1.0, style::border());
        ui.painter().hline(x..=x + side, y, stroke);
        ui.painter().hline(x + w - side..=x + w, y, stroke);
        ui.add_space(side + 8.0);
        ui.label(label);
    });
    ui.add_space(4.0);
}

/// Resuelve los emotes propios de Twitch y tokeniza el mensaje enviado localmente.
fn tokenize_own_message(
    body: &str,
    twitch_emotes: &[crate::helix::TwitchEmote],
    channel_emotes: &crate::emotes::EmoteMap,
    global_emotes: &crate::emotes::EmoteMap,
) -> (Vec<(usize, usize, String)>, Vec<Token>) {
    let own_emotes: std::collections::HashMap<String, String> = twitch_emotes
        .iter()
        .map(|e| (e.name.clone(), e.id.clone()))
        .collect();
    let ranges = crate::chat::own_twitch_emotes(body, &own_emotes);
    let tokens = crate::chat::tokenize(body, &ranges, |w| {
        channel_emotes.get(w).or_else(|| global_emotes.get(w))
    });
    (ranges, tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moment_pulse_tints_then_returns_to_normal_in_250_ms() {
        use std::time::Duration;

        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(moment_pulse(None, MOMENT_PULSE_SECS), (0.0, false));
        assert_eq!(moment_pulse(ms(0), MOMENT_PULSE_SECS), (1.0, true));
        let (mid, repaint) = moment_pulse(ms(125), MOMENT_PULSE_SECS);
        assert!((mid - 0.5).abs() < 1e-4 && repaint, "a 125 ms: {mid}");
        let (late, repaint) = moment_pulse(ms(249), MOMENT_PULSE_SECS);
        assert!(late > 0.0 && late < 0.01 && repaint, "a 249 ms: {late}");
        assert_eq!(moment_pulse(ms(250), MOMENT_PULSE_SECS), (0.0, false));
        assert_eq!(moment_pulse(ms(60_000), MOMENT_PULSE_SECS), (0.0, false));
    }

    #[test]
    fn moment_pulse_is_instant_without_motion() {
        use std::time::Duration;

        let dur = style::motion_duration(false, MOMENT_PULSE_SECS);
        for n in [0, 100, 249] {
            assert_eq!(
                moment_pulse(Some(Duration::from_millis(n)), dur),
                (0.0, false)
            );
        }
    }

    #[test]
    fn follower_ages_use_the_largest_exact_unit() {
        assert_eq!(minutes_text(10_080), "1 sem.");
        assert_eq!(minutes_text(2880), "2 días");
        assert_eq!(minutes_text(60), "1 h");
        assert_eq!(minutes_text(90), "90 min");
        assert_eq!(minutes_text(10), "10 min");
    }

    #[test]
    fn own_twitch_emotes_produce_emote_tokens() {
        let twitch_emotes = vec![crate::helix::TwitchEmote {
            id: "25".into(),
            name: "Kappa".into(),
            emote_type: "globals".into(),
            owner_id: "0".into(),
        }];
        let empty = crate::emotes::EmoteMap::new();
        let (ranges, tokens) =
            tokenize_own_message("hola Kappa jaja", &twitch_emotes, &empty, &empty);
        assert_eq!(ranges, vec![(5, 10, "25".into())]);
        assert!(
            tokens.iter().any(|t| matches!(
                t,
                Token::Emote {
                    code,
                    source: "Twitch",
                    ..
                } if code == "Kappa"
            )),
            "se esperaba Token::Emote para Kappa, obtenido: {tokens:?}"
        );
    }

    #[test]
    fn author_label_job_attaches_colon_only_for_non_action_messages() {
        use egui::text::ByteIndex;

        let color = Color32::from_rgb(99, 179, 255);
        let valign = egui::Align::Center;
        let normal = author_label_job("Ana", color, 14.0, true, valign);
        assert_eq!(normal.text, "Ana:");
        assert_eq!(normal.sections.len(), 2);
        assert_eq!(normal.sections[0].byte_range, ByteIndex(0)..ByteIndex(3));
        assert_eq!(normal.sections[0].format.font_id, style::bold_font(14.0));
        assert_eq!(normal.sections[0].format.color, color);
        assert_eq!(normal.sections[0].format.valign, valign);
        assert_eq!(normal.sections[1].byte_range, ByteIndex(3)..ByteIndex(4));
        assert_eq!(
            normal.sections[1].format.font_id,
            egui::FontId::proportional(14.0)
        );
        assert_eq!(normal.sections[1].format.color, style::TEXT);
        assert_eq!(normal.sections[1].format.valign, valign);

        let action = author_label_job("Ana", color, 14.0, false, valign);
        assert_eq!(action.text, "Ana");
        assert_eq!(action.sections.len(), 1);
        assert_eq!(action.sections[0].byte_range, ByteIndex(0)..ByteIndex(3));
        assert_eq!(action.sections[0].format.font_id, style::bold_font(14.0));
        assert_eq!(action.sections[0].format.color, color);
        assert_eq!(action.sections[0].format.valign, valign);
    }

    #[test]
    fn author_label_aligns_vertically_with_message_text_in_wrapped_row() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
                let font = 14.0;
                // Simular un emote/insignia más alto que el texto en la misma fila.
                ui.allocate_exact_size(egui::vec2(28.0, 28.0), Sense::hover());
                ui.add(
                    egui::Label::new(author_label_job(
                        "Ana",
                        style::TEXT,
                        font,
                        true,
                        ui.text_valign(),
                    ))
                    .sense(Sense::click()),
                );
                ui.label(RichText::new("hola mundo").size(font).color(style::TEXT));
            });
        });
        out.textures_delta.clear();

        let text_y = |needle: &str| -> Option<f32> {
            out.shapes.iter().find_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape
                    && ts.galley.job.text == needle
                {
                    let row = ts.galley.rows.first()?;
                    let g = row.glyphs.first()?;
                    return Some(ts.pos.y + g.pos.y);
                }
                None
            })
        };
        let name_y = text_y("Ana:").expect("galley de autor");
        let msg_y = text_y("hola mundo").expect("galley de mensaje");
        assert!(
            (name_y - msg_y).abs() <= 0.5,
            "el autor (y={name_y}) debe quedar alineado con el mensaje (y={msg_y})"
        );
    }

    #[test]
    fn notice_visual_maps_icons_and_announcement_colors() {
        use crate::chat::{ChatNotice, SubPlan};

        assert_eq!(
            notice_visual(&ChatNotice::Sub {
                plan: SubPlan::Prime
            })
            .icon,
            "👑"
        );
        assert_eq!(
            notice_visual(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 3,
                streak_months: None,
            })
            .icon,
            "👑"
        );
        assert_eq!(notice_visual(&ChatNotice::GiftPaidUpgrade).icon, "👑");
        assert_eq!(
            notice_visual(&ChatNotice::PrimePaidUpgrade {
                plan: SubPlan::Tier1
            })
            .icon,
            "👑"
        );
        assert_eq!(
            notice_visual(&ChatNotice::SubGift {
                plan: SubPlan::Tier1,
                recipient: "Pepe".into(),
                anonymous: false,
            })
            .icon,
            "🎁"
        );
        assert_eq!(
            notice_visual(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: true,
            })
            .icon,
            "🎁"
        );
        assert_eq!(notice_visual(&ChatNotice::Raid { viewers: 500 }).icon, "⚡");
        let ann_blue = notice_visual(&ChatNotice::Announcement {
            color: Some("BLUE".into()),
        });
        assert_eq!(ann_blue.icon, "📣");
        assert_eq!(ann_blue.accent, Color32::from_rgb(59, 130, 246));
        assert_eq!(
            notice_visual(&ChatNotice::Announcement {
                color: Some("GREEN".into()),
            })
            .accent,
            Color32::from_rgb(34, 197, 94)
        );
        assert_eq!(
            notice_visual(&ChatNotice::Announcement {
                color: Some("ORANGE".into()),
            })
            .accent,
            Color32::from_rgb(249, 115, 22)
        );
        assert_eq!(
            notice_visual(&ChatNotice::Announcement {
                color: Some("PURPLE".into()),
            })
            .accent,
            Color32::from_rgb(139, 92, 246)
        );
    }

    #[test]
    fn notice_icons_have_real_glyphs_in_purpura_fonts() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let icons = ["👑", "🎁", "⚡", "📣", "↩", "✕"];
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for icon in icons {
                ui.label(RichText::new(icon).size(14.0));
            }
        });
        out.textures_delta.clear();

        for icon in icons {
            let found = out.shapes.iter().find_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape
                    && ts.galley.job.text == icon
                {
                    let row = ts.galley.rows.first()?;
                    let g = row.glyphs.first()?;
                    return Some((g.chr, g.advance_width));
                }
                None
            });
            let (chr, width) = found.unwrap_or_else(|| panic!("no se encontró glifo para {icon}"));
            assert_eq!(
                chr,
                icon.chars().next().unwrap(),
                "el icono {icon} se sustituyó por {chr:?}"
            );
            assert!(
                width > 0.0,
                "el icono {icon} debe tener ancho positivo (obtenido {width})"
            );
        }
    }

    #[test]
    fn notice_card_without_message_has_no_empty_author_row() {
        use crate::chat::{ChatNotice, SubPlan};

        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Ana".into();
        line.login = "ana".into();
        line.notice = Some(ChatNotice::Sub {
            plan: SubPlan::Prime,
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let notice_ctx = NoticeRenderCtx {
            font: 14.0,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            channel_badges: None,
            global_badges: &empty_badges,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_notice_card(
                ui,
                &line,
                line.notice.as_ref().unwrap(),
                &notice_ctx,
                &mut images,
            );
        });
        out.textures_delta.clear();

        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape {
                    Some(ts.galley.job.text.clone())
                } else {
                    None
                }
            })
            .collect();
        assert!(
            texts.iter().any(|t| t == "👑"),
            "debe pintar icono 👑: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Ana"),
            "debe pintar autor en negrita sin dos puntos: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t == "Ana:"),
            "no debe aparecer una línea vacía con 'Ana:': {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "se ha suscrito con Prime."),
            "debe pintar el texto en español: {texts:?}"
        );
    }

    #[test]
    fn notice_card_with_resub_message_renders_message_inside_card() {
        use crate::chat::{ChatNotice, SubPlan};

        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Luis".into();
        line.login = "luis".into();
        line.text = "vamos equipo".into();
        line.tokens = vec![Token::Text("vamos equipo".into())];
        line.notice = Some(ChatNotice::Resub {
            plan: SubPlan::Tier1,
            cumulative_months: 4,
            streak_months: Some(2),
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let notice_ctx = NoticeRenderCtx {
            font: 14.0,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            channel_badges: None,
            global_badges: &empty_badges,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_notice_card(
                ui,
                &line,
                line.notice.as_ref().unwrap(),
                &notice_ctx,
                &mut images,
            );
        });
        out.textures_delta.clear();

        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape {
                    Some(ts.galley.job.text.clone())
                } else {
                    None
                }
            })
            .collect();
        assert!(
            texts
                .iter()
                .any(|t| t == "se ha suscrito con Nivel 1. ¡Lleva 4 meses! Racha de 2 meses."),
            "cabecera resub esperada en {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "vamos equipo"),
            "mensaje del usuario esperado dentro de la tarjeta: {texts:?}"
        );
    }

    #[test]
    fn announcement_card_renders_header_author_and_body() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.display = "Mod".into();
        line.login = "mod".into();
        line.text = "Sorteo en 5 minutos".into();
        line.tokens = vec![Token::Text("Sorteo en 5 minutos".into())];
        line.notice = Some(ChatNotice::Announcement {
            color: Some("PURPLE".into()),
        });
        line.system_text = Some(crate::chat::format_notice(line.notice.as_ref().unwrap()));

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let notice_ctx = NoticeRenderCtx {
            font: 14.0,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            channel_badges: None,
            global_badges: &empty_badges,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_notice_card(
                ui,
                &line,
                line.notice.as_ref().unwrap(),
                &notice_ctx,
                &mut images,
            );
        });
        out.textures_delta.clear();

        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape {
                    Some(ts.galley.job.text.clone())
                } else {
                    None
                }
            })
            .collect();
        assert!(texts.iter().any(|t| t == "📣"), "icono 📣: {texts:?}");
        assert!(
            texts.iter().any(|t| t == "Anuncio"),
            "etiqueta Anuncio: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Mod:"),
            "autor en cuerpo: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Sorteo en 5 minutos"),
            "texto del anuncio: {texts:?}"
        );
    }

    #[test]
    fn can_reply_to_line_excludes_notices_deleted_and_other_combined_channels() {
        let mut line = super::super::chat_store::make_system_line("mi_canal", "");
        line.id = "msg-1".into();
        line.kind = LineKind::Normal;
        line.system_text = None;

        assert!(can_reply_to_line(&line, Some("mi_canal"), None));
        assert!(can_reply_to_line(&line, Some("mi_canal"), Some("mi_canal")));
        let mut other_channel = line.clone();
        other_channel.channel = "otro".into();
        assert!(!can_reply_to_line(
            &other_channel,
            Some("mi_canal"),
            Some("otro")
        ));

        let mut deleted = line.clone();
        deleted.deleted = true;
        assert!(!can_reply_to_line(&deleted, Some("mi_canal"), None));

        let mut no_id = line.clone();
        no_id.id.clear();
        assert!(!can_reply_to_line(&no_id, Some("mi_canal"), None));

        let mut system = line.clone();
        system.kind = LineKind::System;
        assert!(!can_reply_to_line(&system, Some("mi_canal"), None));

        let mut notice_line = line.clone();
        notice_line.notice = Some(ChatNotice::Raid { viewers: 10 });
        assert!(!can_reply_to_line(&notice_line, Some("mi_canal"), None));
    }

    #[test]
    fn truncate_reply_preview_collapses_newlines_and_adds_ellipsis() {
        assert_eq!(truncate_reply_preview("hola mundo", 40), "hola mundo");
        assert_eq!(
            truncate_reply_preview("hola\nmundo\r\n  extra   espacios", 40),
            "hola mundo extra espacios"
        );
        let cut = truncate_reply_preview("este es un mensaje bastante largo para una línea", 20);
        assert!(cut.ends_with('…'), "debe terminar en …: {cut:?}");
        assert!(cut.chars().count() <= 20, "longitud excesiva: {cut:?}");
    }

    #[test]
    fn reply_hover_button_only_shows_on_hovered_eligible_row_and_triggers_reply() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let mut line_a = super::super::chat_store::make_system_line("canal", "");
        line_a.id = "id-a".into();
        line_a.display = "Ana".into();
        line_a.text = "primer mensaje".into();
        line_a.kind = LineKind::Normal;
        line_a.system_text = None;

        let mut line_b = line_a.clone();
        line_b.id = "id-b".into();
        line_b.display = "Luis".into();
        line_b.text = "segundo mensaje".into();

        // Fotograma 1: sin puntero encima, no aparece el botón ↩.
        let mut rect_a = egui::Rect::NOTHING;
        let mut rect_b = egui::Rect::NOTHING;
        let mut out_idle = ctx.run_ui(egui::RawInput::default(), |ui| {
            let r1 = ui.allocate_rect(
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(260.0, 24.0)),
                Sense::hover(),
            );
            rect_a = r1.rect;
            let _ = draw_hover_reply_button(ui, rect_a, &line_a, true);

            let r2 = ui.allocate_rect(
                egui::Rect::from_min_size(egui::pos2(0.0, 28.0), egui::vec2(260.0, 24.0)),
                Sense::hover(),
            );
            rect_b = r2.rect;
            let _ = draw_hover_reply_button(ui, rect_b, &line_b, true);
        });
        out_idle.textures_delta.clear();
        let reply_glyphs = |shapes: &[egui::epaint::ClippedShape]| -> Vec<egui::Pos2> {
            shapes
                .iter()
                .filter_map(|clipped| {
                    if let egui::Shape::Text(ts) = &clipped.shape
                        && ts.galley.job.text == "↩"
                    {
                        Some(ts.pos)
                    } else {
                        None
                    }
                })
                .collect()
        };
        assert!(
            reply_glyphs(&out_idle.shapes).is_empty(),
            "sin hover no debe pintarse ningún botón ↩"
        );

        // Fotograma 2: puntero sobre la fila A → ↩ sólo aparece dentro de la fila A.
        let mut hover_input = egui::RawInput::default();
        hover_input
            .events
            .push(egui::Event::PointerMoved(rect_a.center()));
        let mut out_hover = ctx.run_ui(hover_input, |ui| {
            let _ = draw_hover_reply_button(ui, rect_a, &line_a, true);
            let _ = draw_hover_reply_button(ui, rect_b, &line_b, true);
            // Aunque el puntero esté encima de rect_a, si can_reply es false no se dibuja.
            let _ = draw_hover_reply_button(ui, rect_a, &line_a, false);
        });
        out_hover.textures_delta.clear();
        let positions = reply_glyphs(&out_hover.shapes);
        assert_eq!(
            positions.len(),
            1,
            "sólo debe pintarse un botón ↩: {positions:?}"
        );
        assert!(
            rect_a.contains(positions[0]),
            "el botón debe quedar dentro de la fila A ({rect_a:?}), no en {:?}",
            positions[0]
        );

        // Fotograma 3: clic en el botón ↩ de la fila A → devuelve ReplyMessage con texto original.
        let btn_center = hover_reply_button_rect(rect_a).center();
        let mut click_input = egui::RawInput::default();
        click_input
            .events
            .push(egui::Event::PointerMoved(btn_center));
        click_input.events.push(egui::Event::PointerButton {
            pos: btn_center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        click_input.events.push(egui::Event::PointerButton {
            pos: btn_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut triggered = None;
        let mut out_click = ctx.run_ui(click_input, |ui| {
            triggered = draw_hover_reply_button(ui, rect_a, &line_a, true);
        });
        out_click.textures_delta.clear();
        assert_eq!(
            triggered,
            Some(crate::chat::ReplyTarget {
                id: "id-a".into(),
                author: "Ana".into(),
                text: "primer mensaje".into(),
            })
        );
    }

    #[test]
    fn reply_banner_shows_author_and_truncated_text_and_cancels_on_escape() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let target = crate::chat::ReplyTarget {
            id: "m1".into(),
            author: "Ana".into(),
            text: "Este es un mensaje original suficientemente largo como para que deba recortarse con puntos suspensivos en el aviso de respuesta".into(),
        };

        let mut cancelled = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            cancelled = draw_reply_banner(ui, &target, false);
        });
        out.textures_delta.clear();
        assert!(!cancelled);
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape {
                    Some(ts.galley.job.text.clone())
                } else {
                    None
                }
            })
            .collect();
        assert!(
            texts.iter().any(|t| t == "Respuesta a @Ana:"),
            "debe mostrar 'Respuesta a @Ana:': {texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Este es un mensaje") && t.ends_with('…')),
            "debe mostrar el mensaje original en una línea cortado con …: {texts:?}"
        );

        // Pulsar Escape cancela la respuesta.
        let mut esc_input = egui::RawInput::default();
        esc_input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out_esc = ctx.run_ui(esc_input, |ui| {
            cancelled = draw_reply_banner(ui, &target, false);
        });
        out_esc.textures_delta.clear();
        assert!(cancelled, "Escape debe cancelar la respuesta");

        // Pulsar el botón ✕ también cancela la respuesta.
        let x_pos = out
            .shapes
            .iter()
            .find_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape
                    && ts.galley.job.text == "✕"
                {
                    Some(ts.pos + ts.galley.size() * 0.5)
                } else {
                    None
                }
            })
            .expect("botón ✕ en el aviso de respuesta");
        let mut click_x = egui::RawInput::default();
        click_x.events.push(egui::Event::PointerMoved(x_pos));
        click_x.events.push(egui::Event::PointerButton {
            pos: x_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        click_x.events.push(egui::Event::PointerButton {
            pos: x_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out_x = ctx.run_ui(click_x, |ui| {
            cancelled = draw_reply_banner(ui, &target, false);
        });
        out_x.textures_delta.clear();
        assert!(cancelled, "el botón ✕ debe cancelar la respuesta");
    }

    #[test]
    fn own_reply_preserves_original_text_in_state_cmd_and_inserted_line() {
        let mut chat = super::super::chat_store::ChannelChat::new("canal", 1.0);
        let mut orig = super::super::chat_store::make_system_line("canal", "");
        orig.id = "parent-77".into();
        orig.display = "Ana".into();
        orig.text = "¿A qué hora empieza el torneo?".into();
        orig.kind = LineKind::Normal;
        orig.system_text = None;
        chat.lines.push_back(orig);

        // 1) Estado de respuesta vía ReplyMessage conserva el texto original.
        set_reply_target(
            &mut chat,
            crate::chat::ReplyTarget {
                id: "parent-77".into(),
                author: "Ana".into(),
                text: "¿A qué hora empieza el torneo?".into(),
            },
        );
        assert_eq!(
            chat.reply_to,
            Some(crate::chat::ReplyTarget {
                id: "parent-77".into(),
                author: "Ana".into(),
                text: "¿A qué hora empieza el torneo?".into(),
            })
        );

        // 2) Enviar genera ChatCmd::Say con reply_to = Some("parent-77") y línea propia con texto original.
        let empty = crate::emotes::EmoteMap::new();
        let (cmd, own_line) = prepare_outgoing_chat(
            &mut chat,
            "A las 20:00".into(),
            Some(("u-1", "mi_usuario")),
            &empty,
        );
        let own_line = own_line.expect("con sesión debe crearse la línea propia");
        assert!(chat.reply_to.is_none(), "tras enviar se limpia reply_to");
        match cmd {
            ChatCmd::Say {
                channel,
                text,
                reply_to,
            } => {
                assert_eq!(channel, "canal");
                assert_eq!(text, "A las 20:00");
                assert_eq!(reply_to.as_deref(), Some("parent-77"));
            }
            other => panic!("se esperaba ChatCmd::Say, recibido {other:?}"),
        }
        assert_eq!(
            own_line.reply_to,
            Some(("Ana".into(), "¿A qué hora empieza el torneo?".into()))
        );

        // 3) Ruta heredada (user_card) con sólo (id, author) también recupera el texto original de chat.lines.
        let resolved = resolve_reply_from_chat(&chat, "parent-77".into(), "Ana".into());
        assert_eq!(resolved.text, "¿A qué hora empieza el torneo?");
    }

    #[test]
    fn input_preview_cache_detects_twitch_7tv_bttv_and_ffz_emotes() {
        use crate::emotes::{EmoteInfo, EmoteMap, Provider};

        let twitch = vec![crate::helix::TwitchEmote {
            id: "25".into(),
            name: "Kappa".into(),
            emote_type: "globals".into(),
            owner_id: "0".into(),
        }];
        let mut channel = EmoteMap::new();
        channel.insert(
            "KEKW".into(),
            EmoteInfo {
                code: "KEKW".into(),
                url: "https://cdn.7tv.app/emote/1/1x.webp".into(),
                provider: Provider::SevenTv,
                zero_width: false,
            },
        );
        channel.insert(
            "catJAM".into(),
            EmoteInfo {
                code: "catJAM".into(),
                url: "https://cdn.betterttv.net/emote/2/1x".into(),
                provider: Provider::Bttv,
                zero_width: false,
            },
        );
        let mut global = EmoteMap::new();
        global.insert(
            "ZrehplaR".into(),
            EmoteInfo {
                code: "ZrehplaR".into(),
                url: "https://cdn.frankerfacez.com/emote/3/1".into(),
                provider: Provider::Ffz,
                zero_width: false,
            },
        );

        let catalog = InputEmoteCatalog {
            twitch: &twitch,
            twitch_ver: 0,
            channel: &channel,
            channel_ver: 0,
            global: &global,
            global_ver: 0,
        };
        let mut cache = InputPreviewCache::default();
        assert!(cache.get_or_build("", &catalog).is_none());
        assert!(
            cache
                .get_or_build("hola sin emotes aquí", &catalog)
                .is_none()
        );

        for (msg, expected_code, expected_src) in [
            ("hola Kappa", "Kappa", "Twitch"),
            ("vaya KEKW", "KEKW", "7TV"),
            ("ritmo catJAM", "catJAM", "BTTV"),
            ("mira ZrehplaR", "ZrehplaR", "FFZ"),
        ] {
            let tokens = cache
                .get_or_build(msg, &catalog)
                .unwrap_or_else(|| panic!("debe mostrar vista previa para {msg:?}"));
            assert!(
                tokens.iter().any(|t| matches!(
                    t,
                    Token::Emote { code, source, .. }
                        if code == expected_code && *source == expected_src
                )),
                "esperado emote {expected_code} ({expected_src}) en {tokens:?}"
            );
        }
    }

    #[test]
    fn input_preview_cache_reuses_result_until_text_or_catalog_version_changes() {
        use crate::emotes::{EmoteInfo, EmoteMap, Provider};

        let twitch = vec![crate::helix::TwitchEmote {
            id: "25".into(),
            name: "Kappa".into(),
            emote_type: "globals".into(),
            owner_id: "0".into(),
        }];
        let mut channel = EmoteMap::new();
        channel.insert(
            "KEKW".into(),
            EmoteInfo {
                code: "KEKW".into(),
                url: "https://cdn.7tv.app/emote/1/1x.webp".into(),
                provider: Provider::SevenTv,
                zero_width: false,
            },
        );
        let global = EmoteMap::new();
        let make_cat = |tv, cv, gv| InputEmoteCatalog {
            twitch: &twitch,
            twitch_ver: tv,
            channel: &channel,
            channel_ver: cv,
            global: &global,
            global_ver: gv,
        };

        let mut cache = InputPreviewCache::default();
        let cat = make_cat(1, 2, 3);
        let first = cache
            .get_or_build("hola Kappa", &cat)
            .expect("debe haber emote");
        let second = cache
            .get_or_build("hola Kappa", &cat)
            .expect("debe reutilizar caché");
        assert_eq!(cache.rebuilds, 1, "sin cambios no debe retokenizar");
        assert!(Arc::ptr_eq(&first, &second));

        // Sin emotes también queda en caché sin retokenizar en el siguiente fotograma.
        assert!(cache.get_or_build("solo texto", &cat).is_none());
        assert_eq!(cache.rebuilds, 2);
        assert!(cache.get_or_build("solo texto", &cat).is_none());
        assert_eq!(
            cache.rebuilds, 2,
            "texto sin emotes tampoco debe retokenizar"
        );

        // Cambiar versiones del catálogo de emotes invalida la caché.
        let _ = cache.get_or_build("hola KEKW", &make_cat(1, 2, 3));
        assert_eq!(cache.rebuilds, 3);
        let _ = cache.get_or_build("hola KEKW", &make_cat(2, 2, 3));
        assert_eq!(cache.rebuilds, 4);
        let _ = cache.get_or_build("hola KEKW", &make_cat(2, 3, 3));
        assert_eq!(cache.rebuilds, 5);
        let _ = cache.get_or_build("hola KEKW", &make_cat(2, 3, 4));
        assert_eq!(cache.rebuilds, 6);
        let _ = cache.get_or_build("hola KEKW", &make_cat(2, 3, 4));
        assert_eq!(cache.rebuilds, 6);
    }

    #[test]
    fn input_preview_renders_label_and_tokens() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let tokens = vec![
            Token::Text("hola".into()),
            Token::Emote {
                code: "Kappa".into(),
                url: crate::emotes::twitch_emote_url("25"),
                zero_width: false,
                source: "Twitch",
            },
        ];

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_input_preview(ui, &tokens, 14.0, &mut images);
        });
        out.textures_delta.clear();

        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| {
                if let egui::Shape::Text(ts) = &clipped.shape {
                    Some(ts.galley.job.text.clone())
                } else {
                    None
                }
            })
            .collect();
        assert!(
            texts.iter().any(|t| t == "Vista previa"),
            "debe mostrar etiqueta 'Vista previa': {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "hola"),
            "debe dibujar los tokens del mensaje: {texts:?}"
        );
    }
}
