//! Panel de chat: mensajes, entrada y momentos (la tarjeta de usuario está en `user_card`).

use eframe::egui::{self, Color32, RichText, Sense};

use super::chat_list::mentions_strip;
use super::chat_store::ChannelChat;
use super::input_preview::input_preview_height;
use super::notice_card::{NoticeRenderCtx, draw_notice_card};
pub(super) use super::reply::LineAction;
use super::reply::{
    REPLY_BANNER_H, can_reply_to_line, draw_hover_reply_button, draw_inline_reply,
    draw_line_context_menu,
};
use super::{App, BadgeMap, ChatTab, UserCard, layout, style, widgets};
use crate::chat::{ChatLine, LineKind, Token};
use crate::config::REWIND_OFF_HINT;
use crate::images::{ImageCache, ImgKind};

/// Alto base reservado para la fila de entrada (campo de texto + espaciado).
const INPUT_ROW_BASE_H: f32 = 64.0;

/// Pulso de la pestaña «Momentos (n)» al registrarse uno.
const MOMENT_PULSE_SECS: f32 = 0.25;

/// Título de la cabecera del chat sin la pestaña «Momentos» (como Twitch).
const CHAT_TITLE: &str = "Chat del stream";
/// Icono del botón de contraer el chat (flecha hacia la barra: «→|» de Twitch).
pub(super) const COLLAPSE_ICON: &str = "⇥";

/// Botón de contraer el chat, el primero de su cabecera. Devuelve si se ha pulsado.
fn collapse_button(ui: &mut egui::Ui) -> bool {
    ui.add(widgets::ghost_button(COLLAPSE_ICON, 15.0))
        .on_hover_text("Contraer chat (H)")
        .clicked()
}

/// Pestañas «Chat» y «Momentos (n)»; la segunda se tiñe un momento al registrarse uno.
fn draw_chat_tabs(ui: &mut egui::Ui, tabs: &mut widgets::TabGroup, chat: &mut ChannelChat) {
    if widgets::nav_tab(ui, tabs, "Chat", chat.tab == ChatTab::Chat, 13.0).clicked() {
        chat.tab = ChatTab::Chat;
    }
    let moments_label = if chat.unread_moments > 0 {
        format!("🔥\u{FE0E} Momentos ({})", chat.unread_moments)
    } else {
        format!("Momentos ({})", chat.moments.len())
    };
    let since_moment = chat.last_moment_at.map(|at| at.elapsed());
    let (pulse, pulsing) = moment_pulse(since_moment, style::motion(MOMENT_PULSE_SECS));
    if pulsing {
        ui.ctx().request_repaint();
    }
    let selected = chat.tab == ChatTab::Moments;
    if widgets::nav_tab_tinted(ui, tabs, &moments_label, selected, 13.0, pulse).clicked() {
        chat.tab = ChatTab::Moments;
        chat.unread_moments = 0;
    }
}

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
                "💬\u{FE0E}",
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
        // Sin la pestaña «Momentos» sólo queda el chat.
        if !self.cfg.moments_tab {
            chat.tab = ChatTab::Chat;
        }
        self.draw_chat_header(ui, &mut chat);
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

    /// Cabecera del chat en una sola fila: contraer (arriba a la izquierda, como Twitch), el
    /// título o las pestañas y, a la derecha, herramientas y modos (el canal ya se ve bajo el
    /// vídeo: no hace falta repetirlo aquí).
    fn draw_chat_header(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        let popped = self.chat_window;
        let mut tabs =
            widgets::TabGroup::new(ui.scope_id().with(("chat_tabs", chat.login.as_str())));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            // En la ventana aparte no se contrae: se cierra la ventana.
            if !popped && collapse_button(ui) {
                self.toggle_chat();
                ui.ctx().request_repaint();
            }
            if self.cfg.moments_tab {
                draw_chat_tabs(ui, &mut tabs, chat);
            } else {
                ui.add_space(4.0);
                ui.label(widgets::heading(CHAT_TITLE, 13.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.chat_tools_row(ui, chat, popped);
            });
        });
        let line = ui.cursor().top() - 1.0;
        ui.painter().hline(
            ui.max_rect().x_range(),
            line,
            egui::Stroke::new(1.0, style::border()),
        );
        tabs.finish(ui);
    }

    /// Nombre visible del canal (el de la API si ya se conoce).
    pub(super) fn display_name(&self, login: &str) -> String {
        self.stream_info
            .get(login)
            .map(|s| s.user_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| login.to_string())
    }

    fn draw_chat_tab(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        // La confirmación de moderación va arriba: así se reserva su sitio antes de medir la lista.
        self.draw_pending(ui, chat);
        if chat.only_mentions && chat.user_card.is_none() && mentions_strip(ui) {
            chat.only_mentions = false;
            chat.jump_bottom = true;
        }

        let preview_tokens = self.cached_input_preview(ui.ctx(), chat);
        let preview_h = if preview_tokens.is_some() {
            input_preview_height(self.cfg.chat_font_size)
        } else {
            0.0
        };

        // Mensajes, o la tarjeta del usuario elegido en su lugar.
        let input_h = INPUT_ROW_BASE_H
            + if chat.reply_to.is_some() {
                REPLY_BANNER_H
            } else {
                0.0
            }
            + preview_h;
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

        self.draw_chat_input_area(ui, chat, preview_tokens.as_deref());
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
        let focused_channel = self.tiles.get(self.focused).and_then(|t| t.chat_login());
        let ctx = LineRenderCtx {
            font,
            is_mod,
            margin,
            show_timestamps: self.cfg.show_timestamps,
            show_badges: self.cfg.show_badges,
            tag,
            focused_channel,
            channel_badges: self.channel_badges.get(&line.channel),
            global_badges: &self.global_badges,
        };
        draw_line_with_ctx(ui, line, &ctx, &mut self.images)
    }

    fn draw_moments_tab(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        chat.unread_moments = 0;
        let rewind = self.cfg.rewind_window();
        let intro = match rewind {
            Some(minutes) => format!(
                "Picos de actividad del chat. Puedes volver a ellos mientras sigan en el búfer de retroceso ({minutes} min)."
            ),
            None => "Picos de actividad del chat. Para volver a ellos o guardarlos, activa el retroceso en Ajustes.".into(),
        };
        ui.label(widgets::dim(intro).size(12.0));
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
                        "Aún no hay momentos. Aparecerán cuando el chat explote. 🔥\u{FE0E}",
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
                                    RichText::new(format!(
                                        "🔥\u{FE0E} {}",
                                        m.at.format("%H:%M:%S")
                                    ))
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
                            let available = rewind.is_some()
                                && match (tile_idx, target, cache) {
                                    (Some(_), Some(t), Some((s, e))) => t >= s && t <= e,
                                    _ => false,
                                };
                            ui.horizontal(|ui| {
                                let mut ver = ui.add_enabled(available, egui::Button::new("▶ Ver"));
                                if rewind.is_none() {
                                    ver = ver.on_disabled_hover_text(REWIND_OFF_HINT);
                                }
                                if ver.clicked()
                                    && let (Some(i), Some(t)) = (tile_idx, target)
                                {
                                    seek = Some((i, t));
                                }
                                let mut c = ui.add_enabled(
                                    available,
                                    egui::Button::new("🎬\u{FE0E} Guardar clip"),
                                );
                                if rewind.is_none() {
                                    c = c.on_disabled_hover_text(REWIND_OFF_HINT);
                                }
                                if c.clicked()
                                    && let (Some(i), Some(t)) = (tile_idx, target)
                                {
                                    clip = Some((i, t + 8.0));
                                }
                                if !available && rewind.is_some() {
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

pub(super) struct LineRenderCtx<'a> {
    pub font: f32,
    pub is_mod: bool,
    pub margin: i8,
    pub show_timestamps: bool,
    pub show_badges: bool,
    pub tag: Option<&'a str>,
    pub focused_channel: Option<&'a str>,
    pub channel_badges: Option<&'a BadgeMap>,
    pub global_badges: &'a BadgeMap,
}

pub(super) fn draw_line_with_ctx(
    ui: &mut egui::Ui,
    line: &ChatLine,
    ctx: &LineRenderCtx<'_>,
    images: &mut ImageCache,
) -> LineAction {
    if let Some(notice) = &line.notice
        && notice.has_card()
    {
        let nctx = NoticeRenderCtx {
            font: ctx.font,
            show_timestamps: ctx.show_timestamps,
            show_badges: ctx.show_badges,
            tag: ctx.tag,
            channel_badges: ctx.channel_badges,
            global_badges: ctx.global_badges,
        };
        return draw_notice_card(ui, line, notice, &nctx, images);
    }
    let mut action = LineAction::None;
    let bg = line_background(line);
    let can_reply = can_reply_to_line(line, ctx.focused_channel, ctx.tag);
    let frame = egui::Frame::new()
        .fill(bg.unwrap_or(Color32::TRANSPARENT))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(4, ctx.margin));
    let row_resp = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        if let Some(sys) = &line.system_text {
            let color = if line.kind == LineKind::Moderation {
                style::TEXT_DIM
            } else {
                style::accent()
            };
            ui.label(
                RichText::new(sys)
                    .italics()
                    .size(ctx.font - 1.0)
                    .color(color),
            );
        }
        if line.text.is_empty() && line.display.is_empty() {
            return;
        }
        draw_line_wrapped_content(ui, line, ctx, can_reply, images, &mut action);
    });
    if matches!(action, LineAction::None)
        && let Some(target) = draw_hover_reply_button(ui, row_resp.response.rect, line, can_reply)
    {
        action = LineAction::Reply(target);
    }
    action
}

fn line_background(line: &ChatLine) -> Option<Color32> {
    if line.mention {
        Some(style::MENTION_BG)
    } else if line.highlight {
        Some(style::highlight_bg())
    } else if matches!(line.kind, LineKind::System | LineKind::Moderation) {
        Some(Color32::from_rgb(30, 26, 44))
    } else {
        None
    }
}

fn draw_line_wrapped_content(
    ui: &mut egui::Ui,
    line: &ChatLine,
    ctx: &LineRenderCtx<'_>,
    can_reply: bool,
    images: &mut ImageCache,
    action: &mut LineAction,
) {
    let font = ctx.font;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
        if ctx.show_timestamps {
            ui.label(widgets::dim(line.time.format("%H:%M").to_string()).size(font - 3.0));
        }
        if let Some(channel) = ctx.tag {
            widgets::tag(ui, channel, style::name_color(channel), style::panel_hi());
        }
        if let Some(reply) = &line.reply_to {
            draw_inline_reply(ui, reply, font);
        }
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
        let color = draw_line_author(ui, line, font, ctx.is_mod, can_reply, action);
        if line.deleted {
            ui.label(widgets::dim("‹mensaje eliminado›").italics().size(font));
            return;
        }
        let text_color = if line.kind == LineKind::Action {
            color
        } else {
            style::TEXT
        };
        draw_tokens(ui, &line.tokens, font, text_color, images);
        if let Some(bits) = line.bits {
            ui.label(
                RichText::new(format!("💎\u{FE0E} {bits}"))
                    .size(font - 1.0)
                    .color(style::accent()),
            );
        }
    });
}

fn draw_line_author(
    ui: &mut egui::Ui,
    line: &ChatLine,
    font: f32,
    is_mod: bool,
    can_reply: bool,
    action: &mut LineAction,
) -> Color32 {
    let color = line
        .color
        .map(style::readable)
        .unwrap_or_else(|| style::name_color(&line.login));
    let with_colon = line.kind != LineKind::Action;
    let name = draw_clickable_author(ui, line, color, font, with_colon, action);
    name.context_menu(|ui| draw_line_context_menu(ui, line, is_mod, can_reply, action));
    color
}

pub(super) fn draw_badges(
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
pub(super) fn draw_tokens(
    ui: &mut egui::Ui,
    tokens: &[Token],
    font: f32,
    text_color: Color32,
    images: &mut ImageCache,
) {
    for tok in tokens {
        match tok {
            Token::Text(t) => {
                ui.label(RichText::new(t).size(font).color(text_color));
            }
            Token::Emote {
                code, url, source, ..
            } => draw_emote_token(ui, images, code, url, source, font),
            Token::Link(url) => draw_link_token(ui, url, font),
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

/// Emote del doble del tamaño de letra; si la imagen aún no está, su código en gris.
fn draw_emote_token(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    code: &str,
    url: &str,
    source: &str,
    font: f32,
) {
    let emote_h = (font * 2.0).round();
    match widgets::inline_image(ui, images, url, ImgKind::Emote, emote_h) {
        Some(r) => {
            r.on_hover_text(format!("{code} ({source})"));
        }
        None => {
            ui.label(RichText::new(code).size(font).color(style::TEXT_DIM));
        }
    }
}

/// Enlace que se abre en el navegador; el tooltip enseña adónde lleva.
///
/// Se dibuja como un `Label` (no con `ui.link`) porque dentro de `horizontal_wrapped` un
/// `Label` empieza en la línea en curso y se parte por dentro, mientras que el widget `Link`
/// tiende a saltar entero a la línea siguiente. `break_anywhere` hace que una URL larga se
/// corte por donde toque en vez de desbordar la columna y dejar un hueco a la derecha.
fn draw_link_token(ui: &mut egui::Ui, url: &str, font: f32) {
    let target = crate::chat::link_target(url);
    let tip = target.as_deref().unwrap_or("Abrir en el navegador");
    let (pos, galley, response) = egui::Label::new(link_job(url, font, ui.text_valign()))
        .sense(Sense::click())
        .layout_in_ui(ui);
    if ui.is_rect_visible(response.rect) {
        let underline = if response.hovered() || response.has_focus() {
            egui::Stroke::new(1.0, style::LINK)
        } else {
            egui::Stroke::NONE
        };
        ui.painter()
            .add(egui::epaint::TextShape::new(pos, galley, style::LINK).with_underline(underline));
        if response.hovered() {
            ui.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
    let response = response.on_hover_text(tip);
    if response.clicked()
        && let Some(target) = target
    {
        let _ = open::that(target);
    }
}

/// Texto de un enlace: color de enlace de Twitch, fuente del chat y corte por cualquier
/// carácter para que fluya como en el chat de la web.
fn link_job(url: &str, font: f32, valign: egui::Align) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.break_anywhere = true;
    job.append(
        url,
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::proportional(font),
            color: style::LINK,
            valign,
            ..Default::default()
        },
    );
    job
}

/// Nombre del autor con su color; al pulsarlo abre su ficha.
pub(super) fn draw_clickable_author(
    ui: &mut egui::Ui,
    line: &ChatLine,
    color: Color32,
    font: f32,
    with_colon: bool,
    action: &mut LineAction,
) -> egui::Response {
    let job = author_label_job(&line.display, color, font, with_colon, ui.text_valign());
    let name = ui.add(egui::Label::new(job).sense(Sense::click()));
    if name.clicked() {
        *action = LineAction::Card(Box::new(UserCard::from_line(line)));
    }
    name
}

/// Construye el `LayoutJob` del nombre de usuario en el chat, pegando `:` en fuente normal
/// para mensajes normales (las acciones `/me` van sin dos puntos).
pub(super) fn author_label_job(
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

/// Un modo del chat que limita quién o cómo se escribe.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ChatMode {
    /// Texto corto para el aviso de la caja de escribir («Solo seguidores (1 sem.)»).
    pub short: String,
    /// Descripción completa para el tooltip de la caja.
    pub long: String,
}

/// Ayuda de la caja de escribir: el aviso visible y, si hay algo que contar, el tooltip.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ChatInputHelp {
    pub hint: String,
    pub tooltip: Option<String>,
}

/// Modos activos del chat, en el orden en que se cuentan en la ayuda de la caja.
pub(super) fn chat_modes(chat: &ChannelChat) -> Vec<ChatMode> {
    let mut modes = Vec::new();
    if let Some(m) = chat.followers_mins {
        if m <= 0 {
            modes.push(ChatMode {
                short: "Solo seguidores".into(),
                long: "Solo pueden escribir los seguidores del canal".into(),
            });
        } else {
            let span = minutes_text(m);
            modes.push(ChatMode {
                short: format!("Solo seguidores ({span})"),
                long: format!(
                    "Solo pueden escribir los seguidores con al menos {span} siguiendo el canal"
                ),
            });
        }
    }
    if let Some(s) = chat.slow_secs {
        modes.push(ChatMode {
            short: format!("Modo lento {s} s"),
            long: format!("Modo lento: un mensaje cada {s} segundos"),
        });
    }
    if chat.subs_only {
        modes.push(ChatMode {
            short: "Solo suscriptores".into(),
            long: "Solo pueden escribir los suscriptores".into(),
        });
    }
    if chat.emote_only {
        modes.push(ChatMode {
            short: "Solo emotes".into(),
            long: "Solo se pueden enviar emotes".into(),
        });
    }
    if chat.unique_chat {
        modes.push(ChatMode {
            short: "Mensajes únicos".into(),
            long: "Mensajes únicos: no se puede repetir un mensaje reciente".into(),
        });
    }
    modes
}

/// Texto de ayuda de la caja de escribir: los modos activos en lugar del texto de siempre.
///
/// Sin modos se mantiene `base`; si además eres moderador, se muestra «🛡 Mod» (cabe de
/// sobra). Con varios modos el indicador de moderador no cabe en la línea y queda en el
/// tooltip, junto con la descripción completa de cada modo.
pub(super) fn chat_input_help(chat: &ChannelChat, base: &str, combined: bool) -> ChatInputHelp {
    let modes = chat_modes(chat);
    let mut lines: Vec<String> = modes
        .iter()
        .map(|m| format!("{} — {}", m.short, m.long))
        .collect();
    if chat.is_mod {
        lines.push("🛡 Eres moderador en este canal".into());
    }
    let tooltip = (!lines.is_empty()).then(|| lines.join("\n"));
    let hint = if modes.is_empty() {
        if chat.is_mod {
            "🛡 Mod".to_string()
        } else {
            base.to_string()
        }
    } else {
        let list = modes
            .iter()
            .map(|m| m.short.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        if combined {
            format!("{base} · {list}")
        } else {
            list
        }
    };
    ChatInputHelp { hint, tooltip }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ChatNotice;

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

    /// Textos de la cabecera y la lista del chat de `canal` con la configuración de `app`.
    fn chat_texts(app: &mut App) -> Vec<String> {
        let ctx = egui::Context::default();
        style::apply(&ctx, &app.cfg);
        if !app.chats.contains_key("canal") {
            app.chats
                .insert("canal".into(), ChannelChat::new("canal", 1.0));
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_focused_chat(ui, "canal");
        });
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn header_without_moments_has_collapse_button_and_twitch_title() {
        let mut app = super::super::chat_pause::test_support::test_app();
        app.chats.insert("canal".into(), {
            let mut chat = ChannelChat::new("canal", 1.0);
            chat.tab = ChatTab::Moments;
            chat
        });
        let texts = chat_texts(&mut app);
        assert_eq!(texts.first().map(String::as_str), Some(COLLAPSE_ICON));
        assert!(texts.iter().any(|t| t == CHAT_TITLE), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("Momentos")), "{texts:?}");
        assert_eq!(app.chats["canal"].tab, ChatTab::Chat, "vuelve al chat");

        app.cfg.moments_tab = true;
        let texts = chat_texts(&mut app);
        assert_eq!(texts.first().map(String::as_str), Some(COLLAPSE_ICON));
        assert!(texts.iter().any(|t| t == "Chat"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Momentos (0)"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == CHAT_TITLE), "{texts:?}");
    }

    #[test]
    fn popped_chat_window_has_no_collapse_button() {
        let mut app = super::super::chat_pause::test_support::test_app();
        app.chat_window = true;
        let texts = chat_texts(&mut app);
        assert!(!texts.iter().any(|t| t == COLLAPSE_ICON), "{texts:?}");
        assert!(texts.iter().any(|t| t == CHAT_TITLE), "{texts:?}");
    }

    #[test]
    fn mentions_strip_appears_only_with_only_mentions() {
        let mut app = super::super::chat_pause::test_support::test_app();
        let strip = "Mostrando solo tus menciones";
        assert!(!chat_texts(&mut app).iter().any(|t| t == strip));
        app.chats.get_mut("canal").expect("canal").only_mentions = true;
        assert!(chat_texts(&mut app).iter().any(|t| t == strip));
    }

    #[test]
    fn collapse_and_expand_icons_have_real_glyphs() {
        let ctx = egui::Context::default();
        style::apply(&ctx, &crate::config::Config::default());
        let icons = [COLLAPSE_ICON, super::super::modes::EXPAND_ICON];
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for icon in icons {
                ui.label(RichText::new(icon).size(15.0));
            }
        });
        out.textures_delta.clear();
        for icon in icons {
            let glyph = out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.job.text == icon => {
                    t.galley.rows.first()?.glyphs.first().map(|g| g.chr)
                }
                _ => None,
            });
            assert_eq!(glyph, icon.chars().next(), "glifo de {icon}");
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
    fn chat_input_help_shows_active_modes_and_keeps_moderator_in_the_tooltip() {
        let base = "Enviar un mensaje (Tab completa emotes y nombres)";
        let mut chat = ChannelChat::new("canal", 1.0);

        // Sin modos: el texto de siempre y ninguna descripción.
        let none = chat_input_help(&chat, base, false);
        assert_eq!(none.hint, base);
        assert_eq!(none.tooltip, None);

        // Sólo moderador: el indicador cabe en el aviso y se explica al pasar el ratón.
        chat.is_mod = true;
        let moderation = chat_input_help(&chat, base, false);
        assert_eq!(moderation.hint, "🛡 Mod");
        assert!(
            moderation
                .tooltip
                .as_deref()
                .is_some_and(|t| t.contains("moderador")),
            "{moderation:?}"
        );
        chat.is_mod = false;

        // Un modo: el aviso lo cuenta y el tooltip lo describe entero.
        chat.followers_mins = Some(10_080);
        let one = chat_input_help(&chat, base, false);
        assert_eq!(one.hint, "Solo seguidores (1 sem.)");
        assert!(
            one.tooltip
                .as_deref()
                .is_some_and(|t| t.contains("al menos 1 sem.")),
            "{one:?}"
        );

        // Varios modos: se unen con « · » y el de moderador baja al tooltip.
        chat.slow_secs = Some(30);
        let several = chat_input_help(&chat, base, false);
        assert_eq!(several.hint, "Solo seguidores (1 sem.) · Modo lento 30 s");
        assert!(
            several
                .tooltip
                .as_deref()
                .is_some_and(|t| t.contains("un mensaje cada 30 segundos")),
            "{several:?}"
        );
        chat.is_mod = true;
        let with_mod = chat_input_help(&chat, base, false);
        assert!(!with_mod.hint.contains("🛡"), "{with_mod:?}");
        assert!(
            with_mod
                .tooltip
                .as_deref()
                .is_some_and(|t| t.contains("moderador")),
            "{with_mod:?}"
        );

        // Chat combinado: no se pierde a qué canal se envía.
        let combined = chat_input_help(&chat, "Enviar a Canal (el canal con sonido)", true);
        assert_eq!(
            combined.hint,
            "Enviar a Canal (el canal con sonido) · Solo seguidores (1 sem.) · Modo lento 30 s"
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
    fn link_job_breaks_anywhere_and_uses_the_twitch_link_color() {
        let job = link_job(
            "https://ejemplo.com/ruta/muy/larga",
            14.0,
            egui::Align::Center,
        );
        assert!(job.wrap.break_anywhere, "la URL debe partirse por dentro");
        assert_eq!(job.text, "https://ejemplo.com/ruta/muy/larga");
        assert_eq!(job.sections.len(), 1);
        assert_eq!(job.sections[0].format.color, style::LINK);
        assert_eq!(
            job.sections[0].format.font_id,
            egui::FontId::proportional(14.0)
        );
        assert_eq!(job.sections[0].format.valign, egui::Align::Center);
    }

    /// Un enlace dibujado con `draw_link_token` empieza en la línea en curso y se parte por
    /// dentro, sin desbordar el ancho de la columna (nada de saltos ni huecos a la derecha).
    #[test]
    fn link_starts_on_the_current_line_and_wraps_inside_the_row() {
        let ctx = egui::Context::default();
        style::apply(&ctx, &crate::config::Config::default());
        let url = "https://ejemplo.com/una/ruta/bastante/larga/para/partir/dentro";
        let mut borde = 0.0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(240.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
                borde = ui.max_rect().right();
                ui.label(RichText::new("Sígueme:").size(14.0).color(style::TEXT));
                draw_link_token(ui, url, 14.0);
            });
        });
        out.textures_delta.clear();

        let texto = |needle: &str| {
            out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.job.text == needle => Some(t),
                _ => None,
            })
        };
        let prefijo = texto("Sígueme:").expect("texto previo al enlace");
        let enlace = texto(url).expect("texto del enlace");
        assert_eq!(enlace.galley.job.sections[0].format.color, style::LINK);
        assert!(
            enlace.galley.rows.len() > 1,
            "la URL larga debe partirse por dentro, no saltar entera"
        );
        assert!(
            (enlace.pos.y - prefijo.pos.y).abs() <= 1.0,
            "el enlace debe empezar en la misma línea ({} vs {})",
            enlace.pos.y,
            prefijo.pos.y
        );
        for (i, fila) in enlace.galley.rows.iter().enumerate() {
            let r = fila.rect().translate(enlace.pos.to_vec2());
            assert!(
                r.max.x <= borde + 1.0,
                "la fila {i} del enlace se sale de la columna: {r:?} > {borde}"
            );
        }
    }

    #[test]
    fn action_tokens_keep_the_readable_user_color_and_links_use_the_link_color() {
        let ctx = egui::Context::default();
        style::apply(&ctx, &crate::config::Config::default());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let autor = style::readable([20, 30, 80]);
        let url = "https://twitter.com/ejemplo";
        let tokens = [Token::Text("sígueme en".into()), Token::Link(url.into())];
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(320.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(3.0, 1.0);
                draw_tokens(ui, &tokens, 14.0, autor, &mut images);
            });
        });
        out.textures_delta.clear();

        let color = |needle: &str| {
            out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.job.text == needle => {
                    t.galley.job.sections.first().map(|s| s.format.color)
                }
                _ => None,
            })
        };
        assert_eq!(color("sígueme en"), Some(autor));
        assert_eq!(color(url), Some(style::LINK));
        let lum = 0.299 * f32::from(autor.r())
            + 0.587 * f32::from(autor.g())
            + 0.114 * f32::from(autor.b());
        assert!(lum >= 90.0, "el color de /me debe ser legible (lum={lum})");
    }

    #[test]
    fn make_system_line_uses_original_background_and_accent_color() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let line = super::super::chat_store::make_system_line("canal", "Conectado al chat");
        let lctx = LineRenderCtx {
            font: 14.0,
            is_mod: false,
            margin: 1,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            focused_channel: Some("canal"),
            channel_badges: None,
            global_badges: &empty_badges,
        };

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = draw_line_with_ctx(ui, &line, &lctx, &mut images);
        });
        out.textures_delta.clear();

        let has_orig_bg = out.shapes.iter().any(|c| {
            matches!(
                &c.shape,
                egui::Shape::Rect(r) if r.fill == Color32::from_rgb(30, 26, 44)
            )
        });
        assert!(
            has_orig_bg,
            "make_system_line debe usar el fondo original Color32(30, 26, 44)"
        );

        let text_color = out.shapes.iter().find_map(|c| {
            if let egui::Shape::Text(ts) = &c.shape
                && ts.galley.job.text == "Conectado al chat"
            {
                ts.galley.job.sections.first().map(|s| s.format.color)
            } else {
                None
            }
        });
        assert_eq!(
            text_color,
            Some(style::accent()),
            "make_system_line debe usar style::accent() como color original"
        );
    }

    #[test]
    fn unknown_notice_renders_only_the_user_message_highlighted() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let mut line = super::super::chat_store::make_system_line("canal", "");
        line.system_text = None;
        line.display = "Alguien".into();
        line.login = "alguien".into();
        line.text = "buen directo".into();
        line.tokens = vec![Token::Text("buen directo".into())];
        line.notice = Some(ChatNotice::Unknown {
            msg_id: "inventado".into(),
        });
        let lctx = LineRenderCtx {
            font: 14.0,
            is_mod: false,
            margin: 1,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            focused_channel: Some("canal"),
            channel_badges: None,
            global_badges: &empty_badges,
        };

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = draw_line_with_ctx(ui, &line, &lctx, &mut images);
        });
        out.textures_delta.clear();

        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(ts) => Some(ts.galley.job.text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec!["Alguien:".to_string(), "buen directo".to_string()],
            "sólo el nombre y el mensaje, sin texto de aviso"
        );
        let has_orig_bg = out.shapes.iter().any(|c| {
            matches!(
                &c.shape,
                egui::Shape::Rect(r) if r.fill == Color32::from_rgb(30, 26, 44)
            )
        });
        assert!(
            has_orig_bg,
            "el aviso desconocido debe ir resaltado con el fondo de sistema"
        );
    }

    #[test]
    fn moderation_notices_render_in_secondary_gray_italics_not_accent() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let mut app = super::super::chat_pause::test_support::test_app();
        app.chats
            .insert("canal".into(), ChannelChat::new("canal", 1.0));
        app.handle_chat(crate::chat::ChatEvent::ClearAll {
            channel: "canal".into(),
        });
        app.handle_chat(crate::chat::ChatEvent::ClearUser {
            channel: "canal".into(),
            login: "k4l3si".into(),
            seconds: Some(14_400),
        });
        app.handle_chat(crate::chat::ChatEvent::ClearUser {
            channel: "canal".into(),
            login: "mohcursedragon".into(),
            seconds: None,
        });

        let lines: Vec<ChatLine> = app.chats["canal"].lines.iter().cloned().collect();
        assert_eq!(lines.len(), 3);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();
        let lctx = LineRenderCtx {
            font: 14.0,
            is_mod: false,
            margin: 1,
            show_timestamps: false,
            show_badges: false,
            tag: None,
            focused_channel: Some("canal"),
            channel_badges: None,
            global_badges: &empty_badges,
        };

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for line in &lines {
                let _ = draw_line_with_ctx(ui, line, &lctx, &mut images);
            }
        });
        out.textures_delta.clear();

        for expected in [
            "Un moderador limpió el chat.",
            "k4l3si ha sido expulsado temporalmente durante 4 horas.",
            "mohcursedragon ha sido baneado permanentemente.",
        ] {
            let fmt = out.shapes.iter().find_map(|c| {
                if let egui::Shape::Text(ts) = &c.shape
                    && ts.galley.job.text == expected
                {
                    ts.galley.job.sections.first().map(|s| s.format.clone())
                } else {
                    None
                }
            });
            let fmt = fmt.unwrap_or_else(|| panic!("no se pintó «{expected}»"));
            assert_eq!(
                fmt.color,
                style::TEXT_DIM,
                "«{expected}» debe ir en gris secundario (TEXT_DIM), no en morado"
            );
            assert!(fmt.italics, "«{expected}» debe ir en cursiva");
        }
    }
}
