//! Vista previa de emotes sobre el cuadro de escritura y caché del catálogo de emotes
//! propios de Twitch para no reconstruir el mapa en cada pulsación.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{self, RichText};

use super::chat_store::ChannelChat;
use super::chat_view::{ChatInputHelp, chat_input_help, draw_tokens};
use super::moderation::{ChatCommand, normalize_me, parse_command};
use super::reply::{draw_reply_banner, prepare_outgoing_chat, should_cancel_reply_on_escape};
use super::{App, style, widgets};
use crate::chat::{Token, own_twitch_emotes, tokenize};
use crate::emotes::EmoteMap;
use crate::helix::TwitchEmote;
use crate::images::{ImageCache, ImgKind};

/// Caché del mapa `nombre -> id` de emotes de Twitch de la cuenta, invalidado únicamente
/// cuando cambian `twitch_ver` o `emote_sets`.
#[derive(Debug, Clone, Default)]
pub(super) struct OwnTwitchEmoteCache {
    initialized: bool,
    twitch_ver: u64,
    emote_sets: Vec<String>,
    map: HashMap<String, String>,
    rebuilds: usize,
}

impl OwnTwitchEmoteCache {
    pub(super) fn get(
        &mut self,
        twitch_emotes: &[TwitchEmote],
        twitch_ver: u64,
        emote_sets: &[String],
    ) -> &HashMap<String, String> {
        if !self.initialized
            || self.twitch_ver != twitch_ver
            || self.emote_sets.as_slice() != emote_sets
        {
            self.map = twitch_emotes
                .iter()
                .map(|e| (e.name.clone(), e.id.clone()))
                .collect();
            self.twitch_ver = twitch_ver;
            self.emote_sets = emote_sets.to_vec();
            self.initialized = true;
            self.rebuilds += 1;
        }
        &self.map
    }
}

/// Catálogo de emotes y versiones que invalidan la caché de vista previa del campo de entrada.
pub(super) struct InputEmoteCatalog<'a> {
    pub own_twitch: &'a HashMap<String, String>,
    pub twitch_ver: u64,
    pub channel: &'a EmoteMap,
    pub channel_ver: u64,
    pub global: &'a EmoteMap,
    pub global_ver: u64,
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
pub(super) struct InputPreviewCache {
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

    pub(super) fn get_or_build(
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
                tokenize_own_message(body, catalog.own_twitch, catalog.channel, catalog.global);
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

/// Alto fijo de la vista previa de una sola línea (incluyendo margen y separación inferior).
pub(super) fn input_preview_height(font: f32) -> f32 {
    (font * 2.0).round() + 16.0
}

/// Dibuja la vista previa de emotes en una sola línea (recortada con «…» si no cabe) y
/// congela los emotes animados cuando el campo de texto no tiene el foco.
pub(super) fn draw_input_preview(
    ui: &mut egui::Ui,
    tokens: &[Token],
    font: f32,
    images: &mut ImageCache,
    input_focused: bool,
) {
    let emote_h = (font * 2.0).round();
    let row_h = emote_h.max(font + 4.0);
    let prev_still = images.still;
    images.still = prev_still || !input_focused;

    let frame = egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::border()))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 4));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(widgets::faint("Vista previa").size(11.0));
                draw_preview_tokens_single_line(ui, tokens, font, emote_h, images);
            },
        );
    });
    images.still = prev_still;
    ui.add_space(3.0);
}

fn measure_text_width(ui: &egui::Ui, text: &str, font_id: egui::FontId) -> f32 {
    ui.fonts_mut(|f| {
        f.layout_no_wrap(text.to_owned(), font_id, style::TEXT)
            .size()
            .x
    })
}

fn token_width(
    ui: &egui::Ui,
    tok: &Token,
    font: f32,
    emote_h: f32,
    images: &mut ImageCache,
) -> f32 {
    match tok {
        Token::Text(t) | Token::Link(t) => {
            measure_text_width(ui, t, egui::FontId::proportional(font))
        }
        Token::Mention(m) => measure_text_width(ui, m, style::bold_font(font)),
        Token::Emote { code, url, .. } => match images.get(url, ImgKind::Emote) {
            Some((_, px)) => (px.x * (emote_h / px.y.max(1.0))).max(4.0),
            None => measure_text_width(ui, code, egui::FontId::proportional(font)),
        },
    }
}

fn draw_preview_tokens_single_line(
    ui: &mut egui::Ui,
    tokens: &[Token],
    font: f32,
    emote_h: f32,
    images: &mut ImageCache,
) {
    let spacing = ui.spacing().item_spacing.x;
    let ellipsis_w = measure_text_width(ui, "…", egui::FontId::proportional(font));
    for (idx, tok) in tokens.iter().enumerate() {
        let has_more = idx + 1 < tokens.len();
        let reserve = if has_more { ellipsis_w + spacing } else { 0.0 };
        let avail = ui.available_width();
        let w = token_width(ui, tok, font, emote_h, images);
        if w + reserve <= avail {
            draw_tokens(ui, std::slice::from_ref(tok), font, style::TEXT, images);
            continue;
        }
        draw_truncated_tail(ui, tok, font, avail, ellipsis_w);
        break;
    }
}

fn draw_truncated_tail(ui: &mut egui::Ui, tok: &Token, font: f32, avail: f32, ellipsis_w: f32) {
    match tok {
        Token::Text(t) | Token::Mention(t) | Token::Link(t) if avail > ellipsis_w + 8.0 => {
            let color = if matches!(tok, Token::Link(_)) {
                style::accent_soft()
            } else {
                style::TEXT
            };
            let mut rich = RichText::new(t).size(font).color(color);
            if matches!(tok, Token::Mention(_)) {
                rich = rich.family(style::bold());
            }
            ui.add(egui::Label::new(rich).truncate());
        }
        _ => {
            ui.label(RichText::new("…").size(font).color(style::TEXT_DIM));
        }
    }
}

struct InputRowOutput {
    row_rect: egui::Rect,
    resp: egui::Response,
    picker_button: Option<egui::Rect>,
}

/// Resuelve los emotes propios de Twitch y tokeniza el mensaje enviado localmente usando el
/// mapa preconstruido en caché.
pub(super) fn tokenize_own_message(
    body: &str,
    own_twitch: &HashMap<String, String>,
    channel_emotes: &EmoteMap,
    global_emotes: &EmoteMap,
) -> (Vec<(usize, usize, String)>, Vec<Token>) {
    let ranges = own_twitch_emotes(body, own_twitch);
    let tokens = tokenize(body, &ranges, |w| {
        channel_emotes.get(w).or_else(|| global_emotes.get(w))
    });
    (ranges, tokens)
}

impl App {
    /// Obtiene los tokens de vista previa del cuadro de entrada (sólo si contienen algún emote
    /// conocido), reutilizando la caché en memoria temporal de `egui` para no tokenizar por fotograma.
    pub(super) fn cached_input_preview(
        &self,
        ctx: &egui::Context,
        chat: &mut ChannelChat,
    ) -> Option<Arc<[Token]>> {
        if chat.input.trim().is_empty() {
            return None;
        }
        let own_twitch = chat.own_twitch_cache.get(
            &chat.twitch_emotes,
            chat.twitch_emotes_ver,
            &chat.emote_sets,
        );
        let catalog = InputEmoteCatalog {
            own_twitch,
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

    pub(super) fn draw_chat_input_area(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        preview_tokens: Option<&[Token]>,
    ) {
        ui.add_space(4.0);
        let input_id = egui::Id::unique(("chat_input", chat.login.as_str()));
        let input_focused = ui.ctx().memory(|m| m.has_focus(input_id));
        if let Some(target) = chat.reply_to.clone()
            && draw_reply_banner(ui, &target)
        {
            chat.reply_to = None;
        }
        if let Some(tokens) = preview_tokens {
            draw_input_preview(
                ui,
                tokens,
                self.cfg.chat_font_size,
                &mut self.images,
                input_focused,
            );
        }
        let logged = self.logged_in();
        let hint = self.chat_input_hint(chat, logged);
        let panel = ui.max_rect();
        let row = self.draw_chat_input_row(ui, chat, input_id, logged, hint);
        self.handle_chat_input_events(ui, chat, &row, panel, input_id);
        if !logged && ui.link("Iniciar sesión").clicked() {
            self.navigate(super::Page::Settings);
        }
    }

    fn chat_input_hint(&self, chat: &ChannelChat, logged: bool) -> ChatInputHelp {
        if !logged {
            return ChatInputHelp {
                hint: "Inicia sesión para escribir".to_string(),
                tooltip: None,
            };
        }
        let combined = self.combined_chat_active();
        let base = if combined {
            format!(
                "Enviar a {} (el canal con sonido)",
                self.display_name(&chat.login)
            )
        } else {
            "Enviar un mensaje (Tab completa emotes y nombres)".to_string()
        };
        chat_input_help(chat, &base, combined)
    }

    fn draw_chat_input_row(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        input_id: egui::Id,
        logged: bool,
        hint: ChatInputHelp,
    ) -> InputRowOutput {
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
                let field = ui.add_enabled(
                    logged,
                    egui::TextEdit::singleline(&mut chat.input)
                        .id(input_id)
                        .hint_text(hint.hint)
                        .desired_width(ui.available_width())
                        .lock_focus(true)
                        .char_limit(500),
                );
                // La descripción completa de los modos, al pasar el ratón por la caja.
                if let Some(tip) = hint.tooltip {
                    field.on_hover_text(tip)
                } else {
                    field
                }
            },
        );
        InputRowOutput {
            row_rect: row.response.rect,
            resp: row.inner,
            picker_button,
        }
    }

    fn handle_chat_input_events(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        row: &InputRowOutput,
        panel: egui::Rect,
        input_id: egui::Id,
    ) {
        if chat.reply_to.is_some()
            && should_cancel_reply_on_escape(ui.ctx(), &row.resp, chat.picker.open)
        {
            chat.reply_to = None;
        }
        if chat.picker.open {
            let ctx = ui.ctx().clone();
            self.draw_emote_picker(&ctx, chat, row.row_rect, panel, input_id, row.picker_button);
        }
        if row.resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Tab)) {
            self.autocomplete(ui.ctx(), input_id, chat);
        }
        if row.resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let text = chat.input.trim().to_string();
            if !text.is_empty() {
                self.send_chat(chat, text);
                chat.input.clear();
            }
            row.resp.request_focus();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emotes::{EmoteInfo, Provider};
    use eframe::egui::Sense;

    fn sample_twitch_emotes() -> Vec<TwitchEmote> {
        vec![TwitchEmote {
            id: "25".into(),
            name: "Kappa".into(),
            emote_type: "globals".into(),
            owner_id: "0".into(),
        }]
    }

    #[test]
    fn own_twitch_emotes_produce_emote_tokens() {
        let mut cache = OwnTwitchEmoteCache::default();
        let map = cache.get(&sample_twitch_emotes(), 0, &[]);
        let empty = EmoteMap::new();
        let (ranges, tokens) = tokenize_own_message("hola Kappa jaja", map, &empty, &empty);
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
    fn own_twitch_emote_cache_reuses_map_across_keystrokes_until_version_or_sets_change() {
        let mut cache = OwnTwitchEmoteCache::default();
        let twitch = sample_twitch_emotes();
        let sets_a = vec!["0".to_string(), "1".to_string()];
        let sets_b = vec!["0".to_string(), "2".to_string()];
        let empty = EmoteMap::new();

        for text in ["hola", "hola K", "hola Ka", "hola Kap", "hola Kappa"] {
            let map = cache.get(&twitch, 1, &sets_a);
            let _ = tokenize_own_message(text, map, &empty, &empty);
        }
        assert_eq!(
            cache.rebuilds, 1,
            "las pulsaciones sin cambios de catálogo no deben reconstruir el HashMap"
        );

        let _ = cache.get(&twitch, 2, &sets_a);
        assert_eq!(cache.rebuilds, 2, "al subir twitch_ver debe reconstruir");
        let _ = cache.get(&twitch, 2, &sets_b);
        assert_eq!(cache.rebuilds, 3, "al cambiar emote_sets debe reconstruir");
        let _ = cache.get(&twitch, 2, &sets_b);
        assert_eq!(cache.rebuilds, 3);
    }

    #[test]
    fn input_preview_cache_detects_twitch_7tv_bttv_and_ffz_emotes() {
        let mut own_cache = OwnTwitchEmoteCache::default();
        let twitch = sample_twitch_emotes();
        let own_twitch = own_cache.get(&twitch, 0, &[]);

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
            own_twitch,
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
        let mut own_cache = OwnTwitchEmoteCache::default();
        let twitch = sample_twitch_emotes();
        let own_twitch = own_cache.get(&twitch, 0, &[]).clone();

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
            own_twitch: &own_twitch,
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

        assert!(cache.get_or_build("solo texto", &cat).is_none());
        assert_eq!(cache.rebuilds, 2);
        assert!(cache.get_or_build("solo texto", &cat).is_none());
        assert_eq!(
            cache.rebuilds, 2,
            "texto sin emotes tampoco debe retokenizar"
        );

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
            draw_input_preview(ui, &tokens, 14.0, &mut images, true);
        });
        out.textures_delta.clear();

        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(ts) => Some(ts.galley.job.text.clone()),
                _ => None,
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

    #[test]
    fn input_preview_stays_single_line_and_truncates_long_emote_message_without_shifting_text_edit()
    {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());

        let short_tokens = vec![Token::Emote {
            code: "Kappa".into(),
            url: crate::emotes::twitch_emote_url("25"),
            zero_width: false,
            source: "Twitch",
        }];
        let long_tokens: Vec<Token> = (0..24)
            .flat_map(|i| {
                [
                    Token::Text(format!("msg{i}")),
                    Token::Emote {
                        code: "KappaLongEmoteName".into(),
                        url: crate::emotes::twitch_emote_url("25"),
                        zero_width: false,
                        source: "Twitch",
                    },
                ]
            })
            .collect();

        let render = |tokens: &[Token],
                      images: &mut ImageCache|
         -> (egui::Rect, egui::Rect, egui::Rect, Vec<String>) {
            let mut panel_rect = egui::Rect::NOTHING;
            let mut preview_rect = egui::Rect::NOTHING;
            let mut edit_rect = egui::Rect::NOTHING;
            let mut buf = String::new();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let panel = egui::Panel::right("test_chat_panel")
                    .exact_size(240.0)
                    .show(ui, |ui| {
                        let font: f32 = 14.0;
                        let preview_h = input_preview_height(font);
                        let list_h = (ui.available_height() - (64.0 + preview_h)).max(30.0);
                        ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), list_h),
                            Sense::hover(),
                        );
                        ui.add_space(4.0);
                        let prev_r = ui.scope(|ui| {
                            draw_input_preview(ui, tokens, font, images, true);
                        });
                        preview_rect = prev_r.response.rect;
                        edit_rect = ui.add(egui::TextEdit::singleline(&mut buf)).rect;
                    });
                panel_rect = panel.response.rect;
            });
            out.textures_delta.clear();
            let texts = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(ts) => Some(ts.galley.job.text.clone()),
                    _ => None,
                })
                .collect();
            (panel_rect, preview_rect, edit_rect, texts)
        };

        let (_, short_prev, short_edit, _) = render(&short_tokens, &mut images);
        let (panel_rect, long_prev, long_edit, long_texts) = render(&long_tokens, &mut images);

        assert!(
            (long_prev.height() - short_prev.height()).abs() <= 1.0,
            "la vista previa debe mantenerse en una sola línea (corta={}, larga={})",
            short_prev.height(),
            long_prev.height()
        );
        assert!(
            (long_edit.min.y - short_edit.min.y).abs() <= 1.0,
            "el TextEdit no debe desplazarse (corto={}, largo={})",
            short_edit.min.y,
            long_edit.min.y
        );
        assert!(
            long_edit.bottom() <= panel_rect.bottom(),
            "el TextEdit no debe salirse ni quedar tapado (edit={}, panel={})",
            long_edit.bottom(),
            panel_rect.bottom()
        );
        assert!(
            long_texts.iter().any(|t| t.contains('…')),
            "el desbordamiento debe recortarse con '…': {long_texts:?}"
        );
    }

    #[test]
    fn input_preview_animated_emotes_stop_repainting_when_input_unfocused() {
        use image::{ImageBuffer, Rgba, codecs::gif::GifEncoder};

        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        style::apply(&ctx, &cfg);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut images = ImageCache::new(crate::http_client(), rt.handle().clone(), ctx.clone());

        let url = format!(
            "https://test.invalid/anim-preview-{}.gif",
            std::process::id()
        );
        let cache_path = crate::images::disk_path(&url);
        if let Some(parent) = cache_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut gif_bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut gif_bytes);
            for rgba in [[255, 0, 0, 255], [0, 255, 0, 255]] {
                let img = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_pixel(4, 4, Rgba(rgba));
                let frame =
                    image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(50, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        std::fs::write(&cache_path, &gif_bytes).unwrap();
        let _cleanup = Cleanup(cache_path);

        let _ = images.get(&url, ImgKind::Emote);
        for _ in 0..50 {
            images.poll();
            if images.loaded_count() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(images.loaded_count(), 1, "debe cargarse el GIF animado");

        let tokens = vec![Token::Emote {
            code: "AnimEmote".into(),
            url,
            zero_width: false,
            source: "7TV",
        }];

        // Drenar repintados pendientes del arranque/carga.
        for _ in 0..3 {
            let mut warm = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.label("warmup");
            });
            warm.textures_delta.clear();
        }

        // Sin foco en el campo, no debe pedir repintado continuo.
        let mut out_unfocused = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_input_preview(ui, &tokens, 14.0, &mut images, false);
        });
        out_unfocused.textures_delta.clear();
        let delay_unfocused = out_unfocused
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport ROOT")
            .repaint_delay;
        assert_eq!(
            delay_unfocused,
            std::time::Duration::MAX,
            "sin foco no debe solicitar repintado continuo (repaint_delay={delay_unfocused:?})"
        );

        // Con foco en el campo, el emote animado sí programa el siguiente fotograma.
        let mut out_focused = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw_input_preview(ui, &tokens, 14.0, &mut images, true);
        });
        out_focused.textures_delta.clear();
        let delay_focused = out_focused
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport ROOT")
            .repaint_delay;
        assert!(
            delay_focused <= std::time::Duration::from_millis(200),
            "con foco debe animarse el emote en la vista previa (repaint_delay={delay_focused:?})"
        );
    }
}
