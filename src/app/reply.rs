//! Respuestas a mensajes del chat: botón flotante al pasar el ratón, aviso sobre el
//! cuadro de texto y preparación del mensaje saliente con `reply-parent-msg-id`.

use eframe::egui::{self, RichText};

use super::chat_store::ChannelChat;
use super::moderation::PendingKind;
use super::{App, UserCard, style, widgets};
use crate::chat::{ChatCmd, ChatLine, LineKind, ReplyRef, ReplyTarget};

/// Límite de caracteres del fragmento citado junto a una línea que responde a otra.
pub(super) const INLINE_REPLY_PREVIEW_CHARS: usize = 40;
/// Límite de caracteres en el aviso de respuesta sobre el campo de entrada.
const REPLY_BANNER_PREVIEW_CHARS: usize = 90;
/// Alto reservado para el aviso de respuesta sobre el campo de entrada.
pub(super) const REPLY_BANNER_H: f32 = 44.0;
/// Tamaño del botón flotante «↩» que aparece al pasar el ratón por un mensaje.
const HOVER_REPLY_BTN_SIZE: egui::Vec2 = egui::vec2(24.0, 20.0);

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

/// Regla única que decide si se puede responder a `line` (menú contextual y botón al pasar
/// el ratón): excluye tarjetas de aviso/sistema, mensajes locales (`own-…` / `local-…`),
/// mensajes borrados, mensajes sin id y, en el chat combinado, los de otros canales.
pub(super) fn can_reply_to_line(
    line: &ChatLine,
    focused_channel: Option<&str>,
    tag: Option<&str>,
) -> bool {
    if line.kind == LineKind::System
        || line.notice.is_some()
        || line.deleted
        || line.id.is_empty()
        || line.id.starts_with("own-")
        || line.id.starts_with("local-")
    {
        return false;
    }
    tag.is_none() || focused_channel == Some(line.channel.as_str())
}

/// Colapsa saltos de línea/espacios repetidos en una sola línea y recorta con «…» si supera
/// `max_chars` caracteres.
pub(super) fn truncate_reply_preview(text: &str, max_chars: usize) -> String {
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

pub(super) fn hover_reply_button_rect(row_rect: egui::Rect) -> egui::Rect {
    let x = (row_rect.right() - HOVER_REPLY_BTN_SIZE.x - 3.0).max(row_rect.left());
    let y = row_rect.top() + ((row_rect.height() - HOVER_REPLY_BTN_SIZE.y).max(0.0) * 0.5).min(4.0);
    egui::Rect::from_min_size(egui::pos2(x, y), HOVER_REPLY_BTN_SIZE)
}

/// Muestra el botón «↩» a la derecha únicamente en la fila bajo el ratón, sin alterar el
/// cursor ni el espaciado del layout padre. Devuelve el objetivo de respuesta si se pulsa.
pub(super) fn draw_hover_reply_button(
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
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("hover_reply", line.id.as_str()))
            .max_rect(btn_rect),
    );
    let clicked = child
        .put(btn_rect, button)
        .on_hover_text("Responder")
        .clicked();
    clicked.then(|| ReplyTarget::from_line(line))
}

/// Aviso de respuesta encima del campo de entrada: «Respuesta a @nombre:», una línea con el
/// texto original recortado con «…» y cancelación con ✕. Devuelve `true` si se pulsa ✕.
pub(super) fn draw_reply_banner(ui: &mut egui::Ui, target: &ReplyTarget) -> bool {
    let mut cancelled = false;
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
        draw_reply_banner_header(ui, &target.author, &mut cancelled);
        let preview = truncate_reply_preview(&target.text, REPLY_BANNER_PREVIEW_CHARS);
        if !preview.is_empty() {
            ui.add(egui::Label::new(widgets::dim(preview).size(11.5)).truncate());
        }
    });
    paint_reply_accent_bar(ui, resp.response.rect);
    cancelled
}

/// Cancela la respuesta con `Esc` únicamente cuando el campo de texto del chat tiene el foco
/// (o acaba de perderlo en este mismo fotograma al pulsar `Esc`), evitando que `Esc` fuera del
/// campo (p. ej. saliendo de pantalla completa o modo cine) cancele la respuesta.
pub(super) fn should_cancel_reply_on_escape(
    ctx: &egui::Context,
    input_resp: &egui::Response,
    picker_open: bool,
) -> bool {
    !picker_open
        && (input_resp.has_focus() || input_resp.lost_focus())
        && ctx.input(|i| i.key_pressed(egui::Key::Escape))
}

fn draw_reply_banner_header(ui: &mut egui::Ui, author: &str, cancelled: &mut bool) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Respuesta a @{author}:"))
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
                *cancelled = true;
            }
        });
    });
}

fn paint_reply_accent_bar(ui: &egui::Ui, rect: egui::Rect) {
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
}

pub(super) fn set_reply_target(chat: &mut ChannelChat, target: ReplyTarget) {
    chat.reply_to = Some(target);
}

pub(super) fn resolve_reply_from_chat(
    chat: &ChannelChat,
    id: String,
    author: String,
) -> ReplyTarget {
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
pub(super) fn prepare_outgoing_chat(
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
    let own_line = session
        .map(|(uid, login)| build_own_chat_line(chat, &text, uid, login, reply, global_emotes));
    (cmd, own_line)
}

fn build_own_chat_line(
    chat: &mut ChannelChat,
    text: &str,
    user_id: &str,
    login: &str,
    reply: Option<ReplyTarget>,
    global_emotes: &crate::emotes::EmoteMap,
) -> ChatLine {
    let (is_action, body) = match text.strip_prefix("/me ") {
        Some(b) => (true, b.to_string()),
        None => (false, text.to_string()),
    };
    let own_twitch = chat.own_twitch_cache.get(
        &chat.twitch_emotes,
        chat.twitch_emotes_ver,
        &chat.emote_sets,
    );
    let (twitch_emotes, tokens) =
        super::input_preview::tokenize_own_message(&body, own_twitch, &chat.emotes, global_emotes);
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
        reply_to: reply.map(|r| ReplyRef {
            author: r.author,
            text: r.text,
        }),
        bits: None,
        tokens,
        deleted: false,
        mention: false,
        highlight: false,
        historical: false,
    }
}

pub(super) fn draw_inline_reply(ui: &mut egui::Ui, reply: &ReplyRef, font: f32) {
    let snippet = truncate_reply_preview(&reply.text, INLINE_REPLY_PREVIEW_CHARS);
    let label = if snippet.is_empty() {
        format!("↩ @{}", reply.author)
    } else {
        format!("↩ @{}: {snippet}", reply.author)
    };
    ui.label(widgets::dim(label).size(font - 3.0));
    ui.end_row();
}

pub(super) fn draw_line_context_menu(
    ui: &mut egui::Ui,
    line: &ChatLine,
    is_mod: bool,
    can_reply: bool,
    action: &mut LineAction,
) {
    if can_reply && ui.button("↩ Responder").clicked() {
        *action = LineAction::ReplyMessage(ReplyTarget::from_line(line));
        ui.close();
    }
    if ui.button("@ Mencionar").clicked() {
        *action = LineAction::Mention(line.display.clone());
        ui.close();
    }
    if ui.button("📋 Copiar mensaje").clicked() {
        ui.ctx().copy_text(line.text.clone());
        ui.close();
    }
    if ui.button("🚫 Ignorar a este usuario").clicked() {
        *action = LineAction::Ignore(line.login.clone());
        ui.close();
    }
    if !is_mod {
        return;
    }
    ui.separator();
    if ui.button("🗑 Borrar mensaje").clicked() {
        *action = LineAction::Delete(line.id.clone());
        ui.close();
    }
    if ui.button("⏱ Expulsar 10 min").clicked() {
        *action = LineAction::Timeout(line.login.clone(), line.user_id.clone(), 600);
        ui.close();
    }
    if ui.button("⛔ Banear…").clicked() {
        *action = LineAction::Ban(line.login.clone(), line.user_id.clone());
        ui.close();
    }
}

impl App {
    pub(super) fn apply_line_action(&mut self, chat: &mut ChannelChat, action: LineAction) {
        match action {
            LineAction::None => {}
            LineAction::Card(card) => self.open_user_card(chat, *card),
            LineAction::OpenChannel(login) => self.navigate(super::Page::Channel(login)),
            LineAction::Unban(login) => {
                self.moderate(chat, super::moderation::Moderation::Unban(login))
            }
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
            LineAction::Delete(id) => {
                self.moderate(chat, super::moderation::Moderation::Delete(id))
            }
            LineAction::Timeout(login, uid, secs) => self.moderate(
                chat,
                super::moderation::Moderation::Timeout(login, uid, secs, String::new()),
            ),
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::BadgeMap;
    use crate::app::chat_view::{LineRenderCtx, draw_line_with_ctx};
    use crate::chat::{ChatNotice, Token};
    use crate::images::ImageCache;
    use eframe::egui::Sense;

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
    fn can_reply_to_line_excludes_own_local_messages() {
        let mut own = super::super::chat_store::make_system_line("mi_canal", "");
        own.id = "own-1700000000".into();
        own.kind = LineKind::Normal;
        own.system_text = None;
        assert!(
            !can_reply_to_line(&own, Some("mi_canal"), None),
            "los mensajes locales own-* no tienen id de Twitch válido para responder"
        );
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

        // Fotograma 3: clic en el botón ↩ de la fila A → devuelve ReplyTarget con texto original.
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
            Some(ReplyTarget {
                id: "id-a".into(),
                author: "Ana".into(),
                text: "primer mensaje".into(),
            })
        );
    }

    #[test]
    fn hover_reply_button_does_not_shift_next_row_on_tall_rows() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());
        let empty_badges = BadgeMap::new();

        let mut tall = super::super::chat_store::make_system_line("canal", "");
        tall.id = "id-tall".into();
        tall.display = "Ana".into();
        tall.text = "este es un mensaje suficientemente largo como para ocupar varias líneas en un panel estrecho de chat".into();
        tall.tokens = vec![Token::Text(tall.text.clone())];
        tall.kind = LineKind::Normal;
        tall.system_text = None;

        let mut next = tall.clone();
        next.id = "id-next".into();
        next.display = "Luis".into();
        next.text = "fila siguiente".into();
        next.tokens = vec![Token::Text("fila siguiente".into())];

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

        let mut render_pair = |input: egui::RawInput| -> (egui::Rect, f32) {
            let mut tall_rect = egui::Rect::NOTHING;
            let mut next_y = 0.0;
            let mut out = ctx.run_ui(input, |ui| {
                ui.set_width(180.0);
                let r1 = ui.scope(|ui| {
                    let _ = draw_line_with_ctx(ui, &tall, &lctx, &mut images);
                });
                tall_rect = r1.response.rect;
                let r2 = ui.scope(|ui| {
                    let _ = draw_line_with_ctx(ui, &next, &lctx, &mut images);
                });
                next_y = r2.response.rect.min.y;
            });
            out.textures_delta.clear();
            (tall_rect, next_y)
        };

        let (tall_rect, next_y_idle) = render_pair(egui::RawInput::default());
        assert!(
            tall_rect.height() > 28.0,
            "la fila debe superar 28 px (obtenido {})",
            tall_rect.height()
        );

        let mut hover_input = egui::RawInput::default();
        hover_input
            .events
            .push(egui::Event::PointerMoved(tall_rect.center()));
        let (_, next_y_hover) = render_pair(hover_input);
        assert_eq!(
            next_y_hover, next_y_idle,
            "el botón ↩ no debe mover la fila siguiente (idle={next_y_idle}, hover={next_y_hover})"
        );
    }

    #[test]
    fn reply_banner_shows_author_and_truncated_text_and_cancels_on_escape_when_focused() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let target = ReplyTarget {
            id: "m1".into(),
            author: "Ana".into(),
            text: "Este es un mensaje original suficientemente largo como para que deba recortarse con puntos suspensivos en el aviso de respuesta".into(),
        };

        let mut cancelled = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            cancelled = draw_reply_banner(ui, &target);
        });
        out.textures_delta.clear();
        assert!(!cancelled);
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(ts) => Some(ts.galley.job.text.clone()),
                _ => None,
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

        // Con foco en el campo, pulsar Escape cancela la respuesta.
        let mut buf = String::new();
        let input_id = egui::Id::unique(("chat_input", "canal"));
        let mut out_focus = ctx.run_ui(egui::RawInput::default(), |ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut buf).id(input_id));
            r.request_focus();
        });
        out_focus.textures_delta.clear();
        let mut out_warmup = ctx.run_ui(egui::RawInput::default(), |ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut buf).id(input_id));
            assert!(
                r.has_focus(),
                "el TextEdit debe tener foco antes de pulsar Esc"
            );
        });
        out_warmup.textures_delta.clear();

        let mut esc_input = egui::RawInput::default();
        esc_input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out_esc = ctx.run_ui(esc_input, |ui| {
            let banner_x = draw_reply_banner(ui, &target);
            let input_resp = ui.add(egui::TextEdit::singleline(&mut buf).id(input_id));
            cancelled = banner_x || should_cancel_reply_on_escape(ui.ctx(), &input_resp, false);
        });
        out_esc.textures_delta.clear();
        assert!(
            cancelled,
            "Escape con foco en el campo debe cancelar la respuesta"
        );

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
            cancelled = draw_reply_banner(ui, &target);
        });
        out_x.textures_delta.clear();
        assert!(cancelled, "el botón ✕ debe cancelar la respuesta");
    }

    #[test]
    fn reply_banner_does_not_cancel_on_escape_without_input_focus() {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let target = ReplyTarget {
            id: "m1".into(),
            author: "Ana".into(),
            text: "hola".into(),
        };
        let mut buf = String::new();
        let input_id = egui::Id::unique(("chat_input", "canal"));

        let mut esc_input = egui::RawInput::default();
        esc_input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut cancelled = false;
        let mut out = ctx.run_ui(esc_input, |ui| {
            let banner_x = draw_reply_banner(ui, &target);
            let input_resp = ui.add(egui::TextEdit::singleline(&mut buf).id(input_id));
            cancelled = banner_x || should_cancel_reply_on_escape(ui.ctx(), &input_resp, false);
        });
        out.textures_delta.clear();
        assert!(
            !cancelled,
            "Esc fuera del campo de texto no debe cancelar la respuesta"
        );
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

        set_reply_target(
            &mut chat,
            ReplyTarget {
                id: "parent-77".into(),
                author: "Ana".into(),
                text: "¿A qué hora empieza el torneo?".into(),
            },
        );
        assert_eq!(
            chat.reply_to,
            Some(ReplyTarget {
                id: "parent-77".into(),
                author: "Ana".into(),
                text: "¿A qué hora empieza el torneo?".into(),
            })
        );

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
            Some(ReplyRef {
                author: "Ana".into(),
                text: "¿A qué hora empieza el torneo?".into(),
            })
        );

        let resolved = resolve_reply_from_chat(&chat, "parent-77".into(), "Ana".into());
        assert_eq!(resolved.text, "¿A qué hora empieza el torneo?");
    }
}
