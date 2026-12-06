//! Lista de mensajes del chat y su barra de opciones: filtros (bots, palabras, usuarios
//! ignorados, sólo menciones), densidad de las líneas, chat combinado del mosaico (los
//! mensajes de todos los directos, ordenados por hora) y chat en ventana aparte.

use std::sync::Arc;

use eframe::egui;

use super::chat_pause::{
    ChatScrollPlan, ChatSet, ChatSetMut, draw_paused_banner, prepare_chat_scroll,
    run_chat_scroll_plan,
};
use super::chat_store::ChannelChat;
use super::chat_view::LineAction;
use super::{App, style, widgets};
use crate::chat::ChatLine;

/// Alto aproximado de una línea de chat, para saber si está a la vista antes de dibujarla.
/// Generoso a propósito: un mensaje largo que empieza por encima del borde puede tener
/// emotes a la vista.
const LINE_PROBE_H: f32 = 160.0;

struct ChatRowContext<'a> {
    login: &'a str,
    is_mod: bool,
    only_mentions: bool,
    combined: bool,
}

/// Densidades del chat: (clave, nombre).
pub const DENSITIES: [(u8, &str); 3] = [(0, "Compacta"), (1, "Normal"), (2, "Cómoda")];

/// Separación vertical entre mensajes y margen interior de cada uno.
pub fn density_spacing(density: u8) -> (f32, i8) {
    match density {
        0 => (0.0, 0),
        2 => (5.0, 3),
        _ => (1.0, 1),
    }
}

/// Pre-normaliza a minúsculas y sin espacios las palabras ocultas del filtro.
pub fn normalize_hidden_words(words: &[String]) -> Vec<String> {
    words
        .iter()
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Comprueba si `text` contiene alguna palabra ya normalizada a minúsculas.
fn contains_any_normalized(text: &str, normalized_words: &[String]) -> bool {
    if normalized_words.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    normalized_words.iter().any(|w| lower.contains(w.as_str()))
}

/// Caché de palabras ocultas normalizadas: sólo se recalcula cuando cambia la lista original.
#[derive(Debug, Default)]
pub(super) struct NormalizedWords {
    source: Vec<String>,
    normalized: Vec<String>,
}

impl NormalizedWords {
    pub(super) fn get(&mut self, words: &[String]) -> &[String] {
        if self.source.as_slice() != words {
            self.source = words.to_vec();
            self.normalized = normalize_hidden_words(words);
        }
        &self.normalized
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChatLinesStamp {
    login: String,
    version: u64,
    len: usize,
    front_id: Option<String>,
    back_id: Option<String>,
}

impl ChatLinesStamp {
    fn of(chat: &ChannelChat) -> Self {
        Self {
            login: chat.login.clone(),
            version: chat.lines_version,
            len: chat.lines.len(),
            front_id: chat.lines.front().map(|l| l.id.clone()),
            back_id: chat.lines.back().map(|l| l.id.clone()),
        }
    }

    fn matches(&self, chat: &ChannelChat) -> bool {
        self.login == chat.login
            && self.version == chat.lines_version
            && self.len == chat.lines.len()
            && self.front_id.as_deref() == chat.lines.front().map(|l| l.id.as_str())
            && self.back_id.as_deref() == chat.lines.back().map(|l| l.id.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CombinedCacheKey {
    me: String,
    only_mentions: bool,
    hide_bots: bool,
    bots: Vec<String>,
    hidden_words: Vec<String>,
    ignored: Vec<String>,
    stamps: Vec<ChatLinesStamp>,
}

impl CombinedCacheKey {
    fn of(filter: &LineFilter<'_>, chats: ChatSet<'_>) -> Self {
        let stamps = chats.iter().map(ChatLinesStamp::of).collect();
        Self {
            me: filter.me.to_string(),
            only_mentions: filter.only_mentions,
            hide_bots: filter.hide_bots,
            bots: filter.bots.to_vec(),
            hidden_words: filter.hidden_words.to_vec(),
            ignored: filter.ignored.to_vec(),
            stamps,
        }
    }

    fn matches(&self, filter: &LineFilter<'_>, chats: ChatSet<'_>) -> bool {
        self.me == filter.me
            && self.only_mentions == filter.only_mentions
            && self.hide_bots == filter.hide_bots
            && self.bots.as_slice() == filter.bots
            && self.hidden_words.as_slice() == filter.hidden_words
            && self.ignored.as_slice() == filter.ignored
            && self.stamps.len() == chats.others.len() + 1
            && chats
                .iter()
                .zip(&self.stamps)
                .all(|(c, stamp)| stamp.matches(c))
    }
}

/// Caché de índices `(canal, línea)` ya filtrados y ordenados para evitar reordenar cada fotograma.
#[derive(Debug, Default)]
pub(super) struct CombinedLinesCache {
    key: Option<CombinedCacheKey>,
    entries: Arc<[(usize, usize)]>,
    rebuilds: usize,
}

impl CombinedLinesCache {
    pub(super) fn get_or_build(
        &mut self,
        filter: &LineFilter<'_>,
        chats: ChatSet<'_>,
    ) -> Arc<[(usize, usize)]> {
        if self.key.as_ref().is_some_and(|k| k.matches(filter, chats)) {
            return Arc::clone(&self.entries);
        }
        let mut entries = build_filtered_indices(filter, chats);
        if chats.is_combined() {
            // Cada chat ya va en orden; la ordenación estable respeta el orden de llegada.
            entries.sort_by_key(|&(src, idx)| chats.line(src, idx).map(|l| l.time));
        }
        let shared: Arc<[(usize, usize)]> = entries.into();
        self.key = Some(CombinedCacheKey::of(filter, chats));
        self.entries = Arc::clone(&shared);
        self.rebuilds += 1;
        shared
    }
}

fn build_filtered_indices(filter: &LineFilter<'_>, chats: ChatSet<'_>) -> Vec<(usize, usize)> {
    let mut entries = Vec::new();
    for (src, c) in chats.iter().enumerate() {
        for (idx, line) in c.lines.iter().enumerate() {
            if filter.shows(line) {
                entries.push((src, idx));
            }
        }
    }
    entries
}

/// Filtros que decide el usuario; se aplican al dibujar (quitar un filtro recupera los mensajes).
pub struct LineFilter<'a> {
    pub me: &'a str,
    pub only_mentions: bool,
    pub hide_bots: bool,
    pub bots: &'a [String],
    pub hidden_words: &'a [String],
    pub ignored: &'a [String],
}

impl LineFilter<'_> {
    pub fn shows(&self, line: &ChatLine) -> bool {
        let login = line.login.as_str();
        if self.ignored.iter().any(|u| u == login) {
            return false;
        }
        if self.hide_bots && self.bots.iter().any(|b| b.eq_ignore_ascii_case(login)) {
            return false;
        }
        if contains_any_normalized(&line.text, self.hidden_words) {
            return false;
        }
        // Sólo menciones: lo que me nombra, lo que escribo yo y los avisos de la app.
        !self.only_mentions || line.mention || login.is_empty() || login == self.me
    }
}

impl App {
    /// Chat combinado del mosaico activo: hay varios directos y el usuario lo ha pedido.
    pub(super) fn combined_chat_active(&self) -> bool {
        self.cfg.mosaic_chat_combined && self.mosaic_chat_logins().len() > 1
    }

    /// Canales con chat de los reproductores abiertos, sin repetir.
    pub(super) fn mosaic_chat_logins(&self) -> Vec<String> {
        let mut logins: Vec<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.chat_login().map(str::to_string))
            .collect();
        logins.dedup();
        logins
    }

    /// Dibuja los mensajes y devuelve lo que se ha pulsado en ellos.
    pub(super) fn draw_chat_list(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        list_h: f32,
    ) -> Vec<LineAction> {
        // En el chat combinado se sacan un momento los demás chats del mosaico para poder
        // leer sus mensajes mientras se dibuja (dibujar necesita `&mut self`).
        let mut others: Vec<ChannelChat> = if self.combined_chat_active() {
            self.mosaic_chat_logins()
                .into_iter()
                .filter(|l| *l != chat.login)
                .filter_map(|l| self.chats.remove(&l))
                .collect()
        } else {
            Vec::new()
        };
        // Cualquier canal que no se esté dibujando en esta lista debe salir de la pausa.
        self.clear_all_chat_pauses();
        let jump = std::mem::take(&mut chat.jump_bottom);
        let (actions, paused) = self.draw_lines(ui, chat, &mut others, list_h, jump);
        for c in others {
            self.chats.insert(c.login.clone(), c);
        }
        if let Some((r, new_count)) = paused {
            let btn = draw_paused_banner(ui.ctx(), r, &chat.login, new_count);
            if btn.clicked() {
                chat.jump_bottom = true;
                ui.ctx().request_repaint();
            }
        }
        actions
    }

    /// Devuelve las acciones y, si el usuario ha subido (chat «en pausa»), la zona visible y
    /// cuántos mensajes nuevos se acumularon.
    fn draw_lines(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        others: &mut [ChannelChat],
        list_h: f32,
        jump: bool,
    ) -> (Vec<LineAction>, Option<(egui::Rect, usize)>) {
        let combined = !others.is_empty();
        let plan = self.plan_chat_scroll(
            ChatSetMut {
                primary: chat,
                others,
            },
            jump,
        );
        let meta = ChatRowContext {
            login: &chat.login.clone(),
            is_mod: chat.is_mod,
            only_mentions: chat.only_mentions,
            combined,
        };
        let mut actions = Vec::new();
        let paused = run_chat_scroll_plan(
            ui,
            ChatSetMut {
                primary: chat,
                others,
            },
            plan,
            list_h,
            jump,
            |ui, lines| {
                actions = self.render_chat_rows(ui, &meta, lines);
            },
        );
        (actions, paused)
    }

    /// Aplica los filtros del usuario y decide si se dibuja en directo o la instantánea en pausa.
    fn plan_chat_scroll(&mut self, chats: ChatSetMut<'_>, jump: bool) -> ChatScrollPlan {
        let me = self.session().map(|s| s.login).unwrap_or_default();
        let hidden_words = self.hidden_words_cache.get(&self.cfg.hidden_words);
        let filter = LineFilter {
            me: &me,
            only_mentions: chats.primary.only_mentions,
            hide_bots: self.cfg.hide_bots,
            bots: &self.cfg.bot_names,
            hidden_words,
            ignored: &self.cfg.ignored_users,
        };
        prepare_chat_scroll(chats, &mut self.combined_chat_cache, &filter, jump)
    }

    fn render_chat_rows(
        &mut self,
        ui: &mut egui::Ui,
        meta: &ChatRowContext<'_>,
        lines: &[&ChatLine],
    ) -> Vec<LineAction> {
        let mut actions = Vec::new();
        let font = self.cfg.chat_font_size;
        let (gap, margin) = density_spacing(self.cfg.chat_density);
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = gap;
        if lines.is_empty() {
            empty_list(ui, meta.only_mentions);
            return actions;
        }
        let moderation_enabled = self.moderation_enabled();
        let mut prev_historical = false;
        for &line in lines {
            if prev_historical && !line.historical {
                super::chat_view::history_divider(ui);
            }
            prev_historical = line.historical;
            // Los emotes animados de líneas fuera de la vista no piden repintados.
            let probe = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(ui.available_width(), LINE_PROBE_H),
            );
            self.images.still = !ui.is_rect_visible(probe);
            // Las acciones de moderación sólo valen para el canal en el que se escribe.
            let own_channel = line.channel == meta.login;
            let is_mod = moderation_enabled && meta.is_mod && own_channel;
            let tag = meta.combined.then_some(line.channel.as_str());
            let a = self.draw_line(ui, line, font, is_mod, margin, tag);
            if !matches!(a, LineAction::None) {
                actions.push(a);
            }
        }
        self.images.still = false;
        actions
    }

    /// Opciones a la derecha de las pestañas del chat.
    pub(super) fn chat_tools_row(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        popped: bool,
    ) {
        ui.spacing_mut().item_spacing.x = 2.0;
        if self.moderation_enabled() && chat.is_mod {
            self.mod_menu(ui, chat);
        }
        let (icon, tip) = if popped {
            ("⇲", "Devolver el chat a la ventana principal")
        } else {
            ("⧉", "Abrir el chat en una ventana aparte")
        };
        if ui
            .add(widgets::ghost_button(icon, 14.0))
            .on_hover_text(tip)
            .clicked()
        {
            self.chat_window = !popped;
        }
        if self.mosaic_chat_logins().len() > 1 {
            let on = self.cfg.mosaic_chat_combined;
            let tip = if on {
                "Chat combinado del mosaico: pulsa para ver sólo el canal con sonido"
            } else {
                "Combinar los chats del mosaico en uno (escribes en el canal con sonido)"
            };
            if ui
                .add(widgets::toggle_button("⊞", 14.0, on))
                .on_hover_text(tip)
                .clicked()
            {
                self.cfg.mosaic_chat_combined = !on;
                self.mark_dirty();
            }
        }
        let tip = if chat.only_mentions {
            "Solo menciones: activado. Clic para ver todo el chat."
        } else {
            "Ver solo los mensajes que te mencionan"
        };
        if ui
            .add(widgets::toggle_button("@", 14.0, chat.only_mentions))
            .on_hover_text(tip)
            .clicked()
        {
            chat.only_mentions = !chat.only_mentions;
            chat.jump_bottom = true;
        }
    }

    /// Chat en una ventana aparte del sistema (se puede llevar a otro monitor). Al cerrarla,
    /// el chat vuelve a la ventana principal.
    pub(super) fn draw_chat_window(&mut self, ctx: &egui::Context) {
        if !self.chat_window {
            return;
        }
        let title = self
            .focused_chat_login()
            .map(|l| {
                let name = self
                    .stream_info
                    .get(&l)
                    .map(|s| s.user_name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(l);
                format!("Chat de {name} · Purpura")
            })
            .unwrap_or_else(|| "Chat · Purpura".into());
        let builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([400.0, 680.0])
            .with_min_inner_size([280.0, 320.0])
            .with_icon(crate::icon::egui_icon());
        let id = egui::ViewportId::from_hash_of("purpura_chat_window");
        let closed = ctx.show_viewport_immediate(id, builder, |ui, _class| {
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(super::style::panel())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show(ui, |ui| self.draw_chat_contents(ui));
            ui.input(|i| i.viewport().close_requested())
        });
        if closed {
            self.chat_window = false;
            self.chat_window_framed = false;
        } else if !self.chat_window_framed && crate::win::own_top_windows().len() > 1 {
            // La ventana ya existe: se le pone el marco del tema una vez.
            self.color_window_frame();
            self.chat_window_framed = true;
        }
    }

    /// Ignora o deja de ignorar a un usuario (sus mensajes no se muestran en ningún chat).
    pub(super) fn toggle_ignored(&mut self, login: &str) -> bool {
        let login = login.to_lowercase();
        let now_ignored = match self.cfg.ignored_users.iter().position(|u| *u == login) {
            Some(pos) => {
                self.cfg.ignored_users.remove(pos);
                false
            }
            None => {
                self.cfg.ignored_users.push(login);
                true
            }
        };
        self.mark_dirty();
        now_ignored
    }
}

/// Franja fina sobre la lista con «Solo menciones» activo: lo recuerda y deja volver a todo
/// el chat. Devuelve si se ha pulsado «Ver todo».
pub(super) fn mentions_strip(ui: &mut egui::Ui) -> bool {
    let mut show_all = false;
    egui::Frame::new()
        .fill(style::accent_dim())
        .corner_radius(style::R_TAG)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(
                    egui::RichText::new("Mostrando solo tus menciones")
                        .size(12.0)
                        .color(style::TEXT),
                );
                ui.label(widgets::dim("·").size(12.0));
                show_all = ui
                    .link(egui::RichText::new("Ver todo").size(12.0))
                    .on_hover_text("Volver a ver todo el chat")
                    .clicked();
            });
        });
    ui.add_space(2.0);
    show_all
}

fn empty_list(ui: &mut egui::Ui, only_mentions: bool) {
    ui.add_space(8.0);
    if only_mentions {
        ui.label(widgets::dim("Nadie te ha mencionado todavía.").size(13.0));
        return;
    }
    ui.horizontal(|ui| {
        widgets::loading(ui);
        ui.label(widgets::dim("Conectado. Esperando mensajes…").size(13.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(login: &str, text: &str, mention: bool) -> ChatLine {
        let mut l = super::super::chat_store::make_system_line("canal", "");
        l.login = login.to_string();
        l.text = text.to_string();
        l.kind = crate::chat::LineKind::Normal;
        l.system_text = None;
        l.mention = mention;
        l
    }

    #[test]
    fn filters_hide_ignored_bots_words_and_non_mentions() {
        let bots = vec!["nightbot".to_string()];
        let words = vec!["spoiler".to_string()];
        let ignored = vec!["pesado".to_string()];
        let mut f = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: true,
            bots: &bots,
            hidden_words: &words,
            ignored: &ignored,
        };
        assert!(f.shows(&line("ana", "hola", false)));
        assert!(!f.shows(&line("pesado", "hola", false)));
        assert!(!f.shows(&line("nightbot", "!discord", false)));
        assert!(!f.shows(&line("ana", "SPOILER del final", false)));
        f.only_mentions = true;
        assert!(!f.shows(&line("ana", "hola", false)));
        assert!(f.shows(&line("ana", "@yo hola", true)));
        assert!(f.shows(&line("yo", "lo que escribo", false)));
        assert!(f.shows(&line("", "aviso de la app", false)));
        // Un usuario ignorado no aparece ni aunque mencione.
        assert!(!f.shows(&line("pesado", "@yo", true)));
    }

    #[test]
    fn mentions_strip_shows_its_text_and_see_all_turns_it_off() {
        let ctx = egui::Context::default();
        style::apply(&ctx, &crate::config::Config::default());
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(340.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            let mut clicked = false;
            let mut out = ctx.run_ui(input, |ui| clicked = mentions_strip(ui));
            out.textures_delta.clear();
            (clicked, out.shapes)
        };
        let (clicked, shapes) = frame(Vec::new());
        assert!(!clicked);
        let text_rect = |needle: &str| {
            shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.job.text == needle => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()))
                }
                _ => None,
            })
        };
        assert!(text_rect("Mostrando solo tus menciones").is_some());
        let see_all = text_rect("Ver todo").expect("enlace «Ver todo»").center();

        let press = |pressed| egui::Event::PointerButton {
            pos: see_all,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(see_all)]);
        frame(vec![press(true)]);
        let (clicked, _) = frame(vec![press(false)]);
        assert!(clicked, "«Ver todo» debe desactivar «Solo menciones»");
    }

    #[test]
    fn density_spacing_grows_with_comfort() {
        let (g0, m0) = density_spacing(0);
        let (g1, m1) = density_spacing(1);
        let (g2, m2) = density_spacing(2);
        assert!(g0 < g1 && g1 < g2 && m0 < m1 && m1 < m2);
        assert_eq!(density_spacing(9), density_spacing(1));
    }

    #[test]
    fn normalized_hidden_words_handle_case_and_accents() {
        let raw = vec![
            "  SpOiLeR ".to_string(),
            "ÁRBOL".to_string(),
            "cañón".to_string(),
            "   ".to_string(),
        ];
        let normalized = normalize_hidden_words(&raw);
        let f = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &normalized,
            ignored: &[],
        };
        assert!(!f.shows(&line("ana", "gran SPOILER aquí", false)));
        assert!(!f.shows(&line("ana", "bajo el árbol", false)));
        assert!(!f.shows(&line("ana", "menudo CAÑÓN", false)));
        assert!(
            f.shows(&line("ana", "bajo el arbol sin tilde", false)),
            "los acentos deben conservar el comportamiento exacto actual"
        );
    }

    #[test]
    fn combined_cache_does_not_rebuild_without_changes() {
        let mut chat_a = ChannelChat::new("canal_a", 1.0);
        let mut chat_b = ChannelChat::new("canal_b", 1.0);
        let now = chrono::Local::now();
        let mut l1 = line("ana", "primero", false);
        l1.id = "id-1".into();
        l1.time = now;
        let mut l2 = line("luis", "segundo", false);
        l2.id = "id-2".into();
        l2.time = now + chrono::Duration::seconds(1);
        chat_a.lines.push_back(l2);
        chat_a.bump_lines();
        chat_b.lines.push_back(l1);
        chat_b.bump_lines();

        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        let others = [chat_b];
        let mut cache = CombinedLinesCache::default();

        let first = cache.get_or_build(
            &filter,
            ChatSet {
                primary: &chat_a,
                others: &others,
            },
        );
        let second = cache.get_or_build(
            &filter,
            ChatSet {
                primary: &chat_a,
                others: &others,
            },
        );
        assert_eq!(
            cache.rebuilds, 1,
            "sin cambios no debe reordenar ni reconstruir"
        );
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        assert_eq!(&*first, &[(1, 0), (0, 0)]);

        let mut l3 = line("eva", "tercero", false);
        l3.id = "id-3".into();
        l3.time = now + chrono::Duration::seconds(2);
        chat_a.lines.push_back(l3);
        chat_a.bump_lines();

        let third = cache.get_or_build(
            &filter,
            ChatSet {
                primary: &chat_a,
                others: &others,
            },
        );
        assert_eq!(
            cache.rebuilds, 2,
            "al llegar una línea nueva debe reconstruir"
        );
        assert_eq!(&*third, &[(1, 0), (0, 0), (0, 1)]);
    }
}
