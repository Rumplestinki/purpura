//! Lista de mensajes del chat y su barra de opciones: filtros (bots, palabras, usuarios
//! ignorados, sólo menciones), densidad de las líneas, chat combinado del mosaico (los
//! mensajes de todos los directos, ordenados por hora) y chat en ventana aparte.

use std::sync::Arc;

use eframe::egui;

use super::chat_store::ChannelChat;
use super::chat_view::LineAction;
use super::{App, widgets};
use crate::chat::ChatLine;

/// Mensajes que se dibujan como máximo (los demás se conservan para los momentos y el historial).
const VISIBLE_LINES: usize = 220;
/// Margen en puntos desde el fondo del chat para considerar que el usuario pausó el desplazamiento.
const PAUSED_SCROLL_MARGIN: f32 = 40.0;
/// Tope visual del contador de mensajes nuevos en el botón de chat en pausa.
const PAUSED_NEW_CAP: usize = 99;
/// Alto aproximado de una línea de chat, para saber si está a la vista antes de dibujarla.
/// Generoso a propósito: un mensaje largo que empieza por encima del borde puede tener
/// emotes a la vista.
const LINE_PROBE_H: f32 = 160.0;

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
    fn of(filter: &LineFilter<'_>, chat: &ChannelChat, others: &[ChannelChat]) -> Self {
        let stamps = std::iter::once(chat)
            .chain(others.iter())
            .map(ChatLinesStamp::of)
            .collect();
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

    fn matches(&self, filter: &LineFilter<'_>, chat: &ChannelChat, others: &[ChannelChat]) -> bool {
        self.me == filter.me
            && self.only_mentions == filter.only_mentions
            && self.hide_bots == filter.hide_bots
            && self.bots.as_slice() == filter.bots
            && self.hidden_words.as_slice() == filter.hidden_words
            && self.ignored.as_slice() == filter.ignored
            && self.stamps.len() == others.len() + 1
            && std::iter::once(chat)
                .chain(others.iter())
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
        chat: &ChannelChat,
        others: &[ChannelChat],
    ) -> Arc<[(usize, usize)]> {
        if self
            .key
            .as_ref()
            .is_some_and(|k| k.matches(filter, chat, others))
        {
            return Arc::clone(&self.entries);
        }
        let mut entries = build_filtered_indices(filter, chat, others);
        if !others.is_empty() {
            // Cada chat ya va en orden; la ordenación estable respeta el orden de llegada.
            entries.sort_by_key(|&(src, idx)| line_at(chat, others, src, idx).map(|l| l.time));
        }
        let shared: Arc<[(usize, usize)]> = entries.into();
        self.key = Some(CombinedCacheKey::of(filter, chat, others));
        self.entries = Arc::clone(&shared);
        self.rebuilds += 1;
        shared
    }
}

fn build_filtered_indices(
    filter: &LineFilter<'_>,
    chat: &ChannelChat,
    others: &[ChannelChat],
) -> Vec<(usize, usize)> {
    let mut entries = Vec::new();
    for (src, c) in std::iter::once(chat).chain(others.iter()).enumerate() {
        for (idx, line) in c.lines.iter().enumerate() {
            if filter.shows(line) {
                entries.push((src, idx));
            }
        }
    }
    entries
}

fn line_at<'a>(
    chat: &'a ChannelChat,
    others: &'a [ChannelChat],
    src: usize,
    idx: usize,
) -> Option<&'a ChatLine> {
    channel_at(chat, others, src).and_then(|c| c.lines.get(idx))
}

fn channel_at<'a>(
    chat: &'a ChannelChat,
    others: &'a [ChannelChat],
    src: usize,
) -> Option<&'a ChannelChat> {
    if src == 0 {
        Some(chat)
    } else {
        others.get(src - 1)
    }
}

fn find_channel_src<'a>(
    chat: &'a ChannelChat,
    others: &'a [ChannelChat],
    login: &str,
) -> Option<(usize, &'a ChannelChat)> {
    if chat.login == login {
        Some((0, chat))
    } else {
        others
            .iter()
            .enumerate()
            .find(|(_, c)| c.login == login)
            .map(|(i, c)| (i + 1, c))
    }
}

/// Texto del botón flotante mientras el chat está en pausa.
pub(super) fn paused_button_label(new_messages: usize) -> String {
    match new_messages {
        0 => "⏸ Chat en pausa · ir al final".to_string(),
        1 => "⏸ Chat en pausa · 1 nuevo · ir al final".to_string(),
        2..=PAUSED_NEW_CAP => format!("⏸ Chat en pausa · {new_messages} nuevos · ir al final"),
        _ => format!("⏸ Chat en pausa · {PAUSED_NEW_CAP}+ nuevos · ir al final"),
    }
}

#[derive(Debug, Clone, Copy)]
struct PausedRow {
    chan_idx: usize,
    seq: u64,
    height: f32,
}

#[derive(Debug, Clone)]
struct PausedChannel {
    login: String,
    last_counted_seq: u64,
}

/// Instantánea congelada de las filas visibles al pausar el chat: mantiene fija la vista
/// mientras llegan mensajes nuevos y compensa el desplazamiento si se excede el tope de pausa.
#[derive(Debug, Clone)]
pub(super) struct PausedView {
    pub(super) combined: bool,
    channels: Vec<PausedChannel>,
    rows: Vec<PausedRow>,
    pub(super) new_count: usize,
    evicted_any: bool,
    last_offset: f32,
}

impl PausedView {
    pub(super) fn capture(
        combined: bool,
        chat: &ChannelChat,
        others: &[ChannelChat],
        rendered: &[(usize, usize, f32)],
        last_offset: f32,
    ) -> Self {
        let channels = std::iter::once(chat)
            .chain(others.iter())
            .map(|c| PausedChannel {
                login: c.login.clone(),
                last_counted_seq: c.total_pushed(),
            })
            .collect();
        let rows = rendered
            .iter()
            .filter_map(|&(src, idx, height)| {
                let c = channel_at(chat, others, src)?;
                Some(PausedRow {
                    chan_idx: src,
                    seq: c.dropped_lines.saturating_add(idx as u64),
                    height,
                })
            })
            .collect();
        Self {
            combined,
            channels,
            rows,
            new_count: 0,
            evicted_any: false,
            last_offset,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[cfg(test)]
    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Cuenta los mensajes visibles llegados desde el último fotograma en todos los canales activos.
    pub(super) fn sync_incoming(
        &mut self,
        chat: &ChannelChat,
        others: &[ChannelChat],
        filter: &LineFilter<'_>,
    ) {
        for c in std::iter::once(chat).chain(others.iter()) {
            let total = c.total_pushed();
            let Some(ch) = self.channels.iter_mut().find(|ch| ch.login == c.login) else {
                self.channels.push(PausedChannel {
                    login: c.login.clone(),
                    last_counted_seq: total,
                });
                continue;
            };
            if total > ch.last_counted_seq {
                let start_seq = ch.last_counted_seq.max(c.dropped_lines);
                let start_idx = (start_seq - c.dropped_lines) as usize;
                for line in c.lines.iter().skip(start_idx) {
                    if filter.shows(line) {
                        self.new_count = self.new_count.saturating_add(1);
                    }
                }
                ch.last_counted_seq = total;
            }
        }
    }

    /// Quita de la instantánea las filas ya expulsadas de memoria y calcula el nuevo
    /// desplazamiento vertical compensado para que las filas visibles no salten.
    pub(super) fn prune_evicted_and_offset(
        &mut self,
        chat: &ChannelChat,
        others: &[ChannelChat],
        current_offset: f32,
    ) -> Option<f32> {
        let mut y = 0.0_f32;
        let mut removed_above = 0.0_f32;
        let mut evicted_any = false;
        let channels = &self.channels;
        self.rows.retain(|row| {
            let alive = channels
                .get(row.chan_idx)
                .and_then(|ch| find_channel_src(chat, others, &ch.login))
                .is_some_and(|(_, c)| row.seq >= c.dropped_lines && row.seq < c.total_pushed());
            let row_y = y;
            y += row.height;
            if !alive {
                evicted_any = true;
                if row_y < current_offset {
                    removed_above += row.height;
                }
            }
            alive
        });
        if evicted_any {
            self.evicted_any = true;
        }
        (removed_above > 0.0).then(|| (current_offset - removed_above).max(0.0))
    }

    /// Reancla la vista a las líneas más antiguas aún disponibles si toda la instantánea fue
    /// expulsada tras superar con creces el límite de pausa.
    fn refill_from_oldest(
        &mut self,
        chat: &ChannelChat,
        others: &[ChannelChat],
        entries: &[(usize, usize)],
    ) {
        let count = entries.len().min(VISIBLE_LINES);
        self.rows.clear();
        for &(src, idx) in &entries[..count] {
            let Some(c) = channel_at(chat, others, src) else {
                continue;
            };
            let chan_idx = match self.channels.iter().position(|ch| ch.login == c.login) {
                Some(i) => i,
                None => {
                    self.channels.push(PausedChannel {
                        login: c.login.clone(),
                        last_counted_seq: c.total_pushed(),
                    });
                    self.channels.len() - 1
                }
            };
            self.rows.push(PausedRow {
                chan_idx,
                seq: c.dropped_lines.saturating_add(idx as u64),
                height: 0.0,
            });
        }
    }

    fn resolve_rows(
        &self,
        chat: &ChannelChat,
        others: &[ChannelChat],
        filter: &LineFilter<'_>,
    ) -> Vec<(usize, usize, usize)> {
        let mut resolved = Vec::with_capacity(self.rows.len());
        for (row_idx, row) in self.rows.iter().enumerate() {
            let Some(ch) = self.channels.get(row.chan_idx) else {
                continue;
            };
            let Some((src, c)) = find_channel_src(chat, others, &ch.login) else {
                continue;
            };
            if row.seq < c.dropped_lines {
                continue;
            }
            let idx = (row.seq - c.dropped_lines) as usize;
            if let Some(line) = c.lines.get(idx)
                && filter.shows(line)
            {
                resolved.push((row_idx, src, idx));
            }
        }
        resolved
    }

    fn update_heights(&mut self, resolved: &[(usize, usize, usize)], heights: &[f32]) {
        for row in &mut self.rows {
            row.height = 0.0;
        }
        for (&(row_idx, _, _), &h) in resolved.iter().zip(heights) {
            if let Some(row) = self.rows.get_mut(row_idx) {
                row.height = h;
            }
        }
    }
}

fn clear_pause(chat: &mut ChannelChat, others: &mut [ChannelChat]) {
    chat.pause_view = None;
    chat.set_paused(false);
    for c in others {
        c.pause_view = None;
        c.set_paused(false);
    }
}

fn draw_paused_banner(
    ctx: &egui::Context,
    rect: egui::Rect,
    login: &str,
    new_count: usize,
) -> egui::Response {
    let label = paused_button_label(new_count);
    let pos = egui::pos2(rect.center().x, rect.bottom() - 8.0);
    egui::Area::new(egui::Id::unique(("chat_paused", login)))
        .order(egui::Order::Middle)
        .pivot(egui::Align2::CENTER_BOTTOM)
        .fixed_pos(pos)
        .constrain_to(rect)
        .fade_in(false)
        .show(ctx, |ui| ui.add(widgets::accent_button(&label)))
        .inner
}

/// Pide al `ScrollArea` saltar al fondo con coordenadas finitas (en egui 0.38 un desplazamiento
/// gigante como `f32::MAX / 4.0` desborda el resorte elástico en `inf`/`NaN` y acaba en `0.0`).
fn scroll_to_bottom(ui: &egui::Ui) {
    let r = ui.min_rect();
    let bottom = r.bottom();
    ui.scroll_to_rect(
        egui::Rect::from_min_max(
            egui::pos2(r.left(), bottom),
            egui::pos2(r.left(), bottom + 1000.0),
        ),
        Some(egui::Align::BOTTOM),
    );
}

struct ChatScrollPlan {
    combined: bool,
    pause_view: Option<PausedView>,
    paused_resolved: Vec<(usize, usize, usize)>,
    paused_slice: Vec<(usize, usize)>,
    live_entries: Arc<[(usize, usize)]>,
    live_skip: usize,
    compensated_offset: Option<f32>,
}

impl ChatScrollPlan {
    fn slice(&self) -> &[(usize, usize)] {
        if self.pause_view.is_some() {
            &self.paused_slice
        } else {
            &self.live_entries[self.live_skip..]
        }
    }
}

fn prepare_chat_scroll(
    chat: &mut ChannelChat,
    others: &mut [ChannelChat],
    cache: &mut CombinedLinesCache,
    filter: &LineFilter<'_>,
    jump: bool,
) -> ChatScrollPlan {
    let combined = !others.is_empty();
    if jump
        || chat
            .pause_view
            .as_ref()
            .is_some_and(|pv| pv.combined != combined)
    {
        clear_pause(chat, others);
    }

    let mut pause_view = chat.pause_view.take();
    let mut compensated_offset = None;
    let mut paused_resolved = Vec::new();
    let mut paused_slice = Vec::new();
    let mut live_entries = Arc::from([]);
    let mut live_skip = 0;

    if let Some(pv) = &mut pause_view {
        pv.sync_incoming(chat, others, filter);
        compensated_offset = pv.prune_evicted_and_offset(chat, others, pv.last_offset);
        if pv.is_empty() {
            let entries = cache.get_or_build(filter, chat, others);
            pv.refill_from_oldest(chat, others, &entries);
            compensated_offset = Some(0.0);
        }
        paused_resolved = pv.resolve_rows(chat, others, filter);
        paused_slice = paused_resolved
            .iter()
            .map(|&(_, src, idx)| (src, idx))
            .collect();
    } else {
        live_entries = cache.get_or_build(filter, chat, others);
        live_skip = live_entries.len().saturating_sub(VISIBLE_LINES);
    }

    ChatScrollPlan {
        combined,
        pause_view,
        paused_resolved,
        paused_slice,
        live_entries,
        live_skip,
        compensated_offset,
    }
}

fn run_chat_scroll_plan(
    ui: &mut egui::Ui,
    chat: &mut ChannelChat,
    others: &mut [ChannelChat],
    plan: ChatScrollPlan,
    list_h: f32,
    jump: bool,
    mut render_rows: impl FnMut(
        &mut egui::Ui,
        &ChannelChat,
        &[ChannelChat],
        &[(usize, usize)],
        &mut Vec<f32>,
    ),
) -> Option<(egui::Rect, usize)> {
    let slice = plan.slice();
    let scroll_salt = ("chat_scroll", chat.login.as_str(), plan.combined);
    let mut area = egui::ScrollArea::vertical()
        .id_salt(scroll_salt)
        .max_height(list_h);
    if jump {
        let scroll_id = ui.make_persistent_id(egui::IdSalt::new(scroll_salt));
        if let Some(prev) = egui::scroll_area::State::load(ui.ctx(), scroll_id)
            && prev.overscroll().y != 0.0
        {
            area = area.vertical_scroll_offset(prev.clamped_offset().y);
        }
        area = area.animated(false);
    } else if let Some(offset_y) = plan.compensated_offset {
        area = area.vertical_scroll_offset(offset_y);
    }
    let mut heights = Vec::with_capacity(slice.len());
    let out = area
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            render_rows(ui, chat, others, slice, &mut heights);
            if jump {
                scroll_to_bottom(ui);
            }
        });
    let current_offset = out.state.clamped_offset().y;
    let max_offset = (out.content_size.y - out.inner_rect.height()).max(0.0);
    let scrolled_up = !jump && current_offset < max_offset - PAUSED_SCROLL_MARGIN;

    if let Some(mut pv) = plan.pause_view {
        pv.update_heights(&plan.paused_resolved, &heights);
        pv.last_offset = current_offset;
        let keep_paused = scrolled_up || (max_offset <= 0.0 && pv.evicted_any && pv.new_count > 0);
        if keep_paused {
            let new_count = pv.new_count;
            chat.pause_view = Some(pv);
            chat.set_paused(true);
            for c in others.iter_mut() {
                c.set_paused(true);
            }
            Some((out.inner_rect, new_count))
        } else {
            clear_pause(chat, others);
            chat.jump_bottom = true;
            ui.ctx().request_repaint();
            None
        }
    } else if scrolled_up {
        let rendered: Vec<(usize, usize, f32)> = slice
            .iter()
            .zip(heights.iter())
            .map(|(&(src, idx), &h)| (src, idx, h))
            .collect();
        chat.pause_view = Some(PausedView::capture(
            plan.combined,
            chat,
            others,
            &rendered,
            current_offset,
        ));
        chat.set_paused(true);
        for c in others.iter_mut() {
            c.set_paused(true);
        }
        Some((out.inner_rect, 0))
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn chat_scroll_view(
    ui: &mut egui::Ui,
    chat: &mut ChannelChat,
    others: &mut [ChannelChat],
    cache: &mut CombinedLinesCache,
    filter: &LineFilter<'_>,
    list_h: f32,
    jump: bool,
    render_rows: impl FnMut(
        &mut egui::Ui,
        &ChannelChat,
        &[ChannelChat],
        &[(usize, usize)],
        &mut Vec<f32>,
    ),
) -> Option<(egui::Rect, usize)> {
    let plan = prepare_chat_scroll(chat, others, cache, filter, jump);
    run_chat_scroll_plan(ui, chat, others, plan, list_h, jump, render_rows)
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
        let me = self.session().map(|s| s.login).unwrap_or_default();
        let plan = {
            let hidden_words = self.hidden_words_cache.get(&self.cfg.hidden_words);
            let filter = LineFilter {
                me: &me,
                only_mentions: chat.only_mentions,
                hide_bots: self.cfg.hide_bots,
                bots: &self.cfg.bot_names,
                hidden_words,
                ignored: &self.cfg.ignored_users,
            };
            prepare_chat_scroll(chat, others, &mut self.combined_chat_cache, &filter, jump)
        };
        let mut actions = Vec::new();
        let paused = run_chat_scroll_plan(
            ui,
            chat,
            others,
            plan,
            list_h,
            jump,
            |ui, chat, others, slice, heights| {
                self.render_chat_rows(ui, chat, others, slice, combined, &mut actions, heights);
            },
        );
        (actions, paused)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_chat_rows(
        &mut self,
        ui: &mut egui::Ui,
        chat: &ChannelChat,
        others: &[ChannelChat],
        entries: &[(usize, usize)],
        combined: bool,
        actions: &mut Vec<LineAction>,
        heights: &mut Vec<f32>,
    ) {
        let font = self.cfg.chat_font_size;
        let (gap, margin) = density_spacing(self.cfg.chat_density);
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = gap;
        if entries.is_empty() {
            empty_list(ui, chat);
            return;
        }
        let moderation_enabled = self.moderation_enabled();
        let mut prev_historical = false;
        for &(src, idx) in entries {
            let Some(line) = line_at(chat, others, src, idx) else {
                heights.push(0.0);
                continue;
            };
            let y_before = ui.cursor().top();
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
            let own_channel = line.channel == chat.login;
            let is_mod = moderation_enabled && chat.is_mod && own_channel;
            let tag = combined.then_some(line.channel.as_str());
            let a = self.draw_line(ui, line, font, is_mod, margin, tag);
            if !matches!(a, LineAction::None) {
                actions.push(a);
            }
            heights.push((ui.cursor().top() - y_before).max(0.0));
        }
        self.images.still = false;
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
                .add(widgets::ghost_button("⊞", 14.0).selected(on))
                .on_hover_text(tip)
                .clicked()
            {
                self.cfg.mosaic_chat_combined = !on;
                chat.pause_view = None;
                chat.set_paused(false);
                for c in self.chats.values_mut() {
                    c.pause_view = None;
                    c.set_paused(false);
                }
                self.mark_dirty();
            }
        }
        let tip = if chat.only_mentions {
            "Mostrando sólo menciones: pulsa para ver todo"
        } else {
            "Mostrar sólo los mensajes que te mencionan"
        };
        if ui
            .add(widgets::ghost_button("@", 14.0).selected(chat.only_mentions))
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

fn empty_list(ui: &mut egui::Ui, chat: &ChannelChat) {
    ui.add_space(8.0);
    if chat.only_mentions {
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

        let first = cache.get_or_build(&filter, &chat_a, &others);
        let second = cache.get_or_build(&filter, &chat_a, &others);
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

        let third = cache.get_or_build(&filter, &chat_a, &others);
        assert_eq!(
            cache.rebuilds, 2,
            "al llegar una línea nueva debe reconstruir"
        );
        assert_eq!(&*third, &[(1, 0), (0, 0), (0, 1)]);
    }

    #[test]
    fn paused_button_label_formats_zero_singular_plural_and_cap() {
        assert_eq!(paused_button_label(0), "⏸ Chat en pausa · ir al final");
        assert_eq!(
            paused_button_label(1),
            "⏸ Chat en pausa · 1 nuevo · ir al final"
        );
        assert_eq!(
            paused_button_label(37),
            "⏸ Chat en pausa · 37 nuevos · ir al final"
        );
        assert_eq!(
            paused_button_label(99),
            "⏸ Chat en pausa · 99 nuevos · ir al final"
        );
        assert_eq!(
            paused_button_label(100),
            "⏸ Chat en pausa · 99+ nuevos · ir al final"
        );
        assert_eq!(
            paused_button_label(5_000),
            "⏸ Chat en pausa · 99+ nuevos · ir al final"
        );
    }

    #[test]
    fn paused_view_counts_visible_new_messages_single_and_combined() {
        let mut chat_a = ChannelChat::new("canal_a", 1.0);
        let mut chat_b = ChannelChat::new("canal_b", 1.0);
        chat_a.set_paused(true);
        chat_b.set_paused(true);

        let mut l0 = line("ana", "inicial a", false);
        l0.id = "a-0".into();
        chat_a.push_chat_line(l0);
        let mut l1 = line("luis", "inicial b", false);
        l1.id = "b-0".into();
        chat_b.push_chat_line(l1);

        let bots = vec!["nightbot".to_string()];
        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: true,
            bots: &bots,
            hidden_words: &[],
            ignored: &[],
        };

        let mut pv = PausedView::capture(
            true,
            &chat_a,
            std::slice::from_ref(&chat_b),
            &[(0, 0, 20.0), (1, 0, 20.0)],
            0.0,
        );
        assert_eq!(pv.new_count, 0);

        // Llegan 2 mensajes visibles (uno en cada canal) y 1 de bot filtrado.
        chat_a.push_chat_line(line("eva", "nuevo en a", false));
        chat_a.push_chat_line(line("nightbot", "comando de bot", false));
        chat_b.push_chat_line(line("pepe", "nuevo en b", false));

        pv.sync_incoming(&chat_a, std::slice::from_ref(&chat_b), &filter);
        assert_eq!(
            pv.new_count, 2,
            "debe contar visibles de ambos canales y omitir bots"
        );

        // Volver a sincronizar sin mensajes nuevos no duplica la cuenta.
        pv.sync_incoming(&chat_a, std::slice::from_ref(&chat_b), &filter);
        assert_eq!(pv.new_count, 2);
    }

    #[test]
    fn paused_view_compensates_offset_on_eviction_single_and_combined() {
        // Caso 1: canal único, se descartan las 2 primeras filas por encima del viewport.
        let mut chat = ChannelChat::new("canal", 1.0);
        chat.set_paused(true);
        for n in 0..5 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        let mut pv = PausedView::capture(
            false,
            &chat,
            &[],
            &[
                (0, 0, 20.0),
                (0, 1, 35.0),
                (0, 2, 24.0),
                (0, 3, 24.0),
                (0, 4, 24.0),
            ],
            100.0,
        );
        // Simulamos que se descartaron las 2 primeras líneas (heights 20 + 35 = 55).
        chat.lines.pop_front();
        chat.lines.pop_front();
        chat.dropped_lines += 2;
        let compensated = pv.prune_evicted_and_offset(&chat, &[], 100.0);
        assert_eq!(compensated, Some(45.0));
        assert_eq!(pv.row_count(), 3);

        // Si el desplazamiento era menor que lo descartado, nunca baja de 0.0.
        chat.lines.pop_front();
        chat.dropped_lines += 1;
        let clamped = pv.prune_evicted_and_offset(&chat, &[], 10.0);
        assert_eq!(clamped, Some(0.0));

        // Caso 2: chat combinado, el canal rápido descarta una fila en medio (encima vs debajo).
        let mut slow = ChannelChat::new("lento", 1.0);
        let mut fast = ChannelChat::new("rapido", 1.0);
        slow.set_paused(true);
        fast.set_paused(true);
        slow.push_chat_line(line("ana", "lento 0", false));
        fast.push_chat_line(line("luis", "rapido 0", false));
        slow.push_chat_line(line("ana", "lento 1", false));
        fast.push_chat_line(line("luis", "rapido 1", false));
        let mut pv_comb = PausedView::capture(
            true,
            &slow,
            std::slice::from_ref(&fast),
            &[
                (0, 0, 20.0), // y = 0..20
                (1, 0, 30.0), // y = 20..50 (canal rápido, encima de offset 60)
                (0, 1, 20.0), // y = 50..70
                (1, 1, 40.0), // y = 70..110 (canal rápido, debajo de offset 60)
            ],
            60.0,
        );
        // Descartar rapido 0 (encima del viewport en offset=60): compensa exactamente 30 px.
        fast.lines.pop_front();
        fast.dropped_lines += 1;
        let comp_mid = pv_comb.prune_evicted_and_offset(&slow, std::slice::from_ref(&fast), 60.0);
        assert_eq!(comp_mid, Some(30.0));
        assert_eq!(pv_comb.row_count(), 3);

        // Descartar rapido 1 (debajo del viewport en offset=30): no debe mover el viewport.
        fast.lines.pop_front();
        fast.dropped_lines += 1;
        let comp_below = pv_comb.prune_evicted_and_offset(&slow, std::slice::from_ref(&fast), 30.0);
        assert_eq!(comp_below, None);
        assert_eq!(pv_comb.row_count(), 2);
    }

    #[test]
    fn paused_chat_keeps_read_message_stationary_under_fast_chat_and_eviction() {
        let ctx = egui::Context::default();
        let mut chat = ChannelChat::new("rapido", 1.0);
        let mut cache = CombinedLinesCache::default();
        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        for n in 0..260 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }

        let run_frame = |chat: &mut ChannelChat,
                         cache: &mut CombinedLinesCache,
                         time: f64,
                         events: Vec<egui::Event>|
         -> (Option<(egui::Rect, usize)>, Option<f32>) {
            let mut paused = None;
            let mut target_y = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    paused = chat_scroll_view(
                        ui,
                        chat,
                        &mut [],
                        cache,
                        &filter,
                        200.0,
                        false,
                        |ui, chat, others, slice, heights| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &(src, idx) in slice {
                                let y0 = ui.cursor().top();
                                if let Some(l) = line_at(chat, others, src, idx) {
                                    let resp = ui.label(&l.text);
                                    if l.text == "m-220" {
                                        target_y = Some(resp.rect.top());
                                    }
                                }
                                heights.push((ui.cursor().top() - y0).max(0.0));
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
            (paused, target_y)
        };

        // Estabilizar al final.
        for i in 0..4 {
            run_frame(&mut chat, &mut cache, i as f64 * 0.05, vec![]);
        }

        // Subir con la rueda para pausar leyendo «m-220».
        let center = egui::pos2(150.0, 100.0);
        run_frame(
            &mut chat,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        run_frame(
            &mut chat,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 600.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        // Dejar terminar la inercia/suavizado de la rueda antes de tomar la referencia.
        let mut paused0 = None;
        let mut y0 = None;
        for step in 1..=12 {
            let (p, y) = run_frame(&mut chat, &mut cache, 0.30 + step as f64 * 0.05, vec![]);
            paused0 = p;
            y0 = y;
        }
        assert!(paused0.is_some(), "debe entrar en pausa tras subir");
        let y0 = y0.expect("m-220 debe seguir dibujado");

        // Llegan 500 mensajes (> VISIBLE_LINES): «m-220» no debe moverse ni desaparecer.
        for n in 260..760 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        let (paused1, y1) = run_frame(&mut chat, &mut cache, 1.00, vec![]);
        let (_, new_count) = paused1.expect("debe seguir en pausa");
        assert_eq!(new_count, 500);
        let y1 = y1.expect("m-220 no debe desaparecer con 500 mensajes nuevos");
        assert!(
            (y1 - y0).abs() <= 0.5,
            "m-220 se movió de {y0} a {y1} mientras estaba en pausa"
        );

        // Llegan 2400 mensajes más (total 3160 > PAUSED_MAX_CHAT_LINES = 3000): se descartan
        // 160 antiguos por delante (incluyendo 120 filas de la ventana pausada m-40..m-160),
        // pero la compensación de desplazamiento mantiene «m-220» en el mismo píxel.
        for n in 760..3160 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        assert_eq!(
            chat.lines.len(),
            super::super::chat_store::PAUSED_MAX_CHAT_LINES
        );
        assert_eq!(chat.dropped_lines, 160);
        let (paused2, y2) = run_frame(&mut chat, &mut cache, 1.05, vec![]);
        let (_, new_count2) = paused2.expect("debe seguir en pausa tras el descarte acotado");
        assert_eq!(new_count2, 2900);
        let y2 = y2.expect("m-220 sigue en el búfer y debe seguir dibujado");
        assert!(
            (y2 - y0).abs() <= 0.5,
            "m-220 saltó tras descartar filas antiguas: y0={y0}, y2={y2}"
        );
    }

    #[test]
    fn clicking_jump_bottom_button_resumes_at_latest_message_and_trims_buffer() {
        let ctx = egui::Context::default();
        let mut chat = ChannelChat::new("canal", 1.0);
        let mut cache = CombinedLinesCache::default();
        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        for n in 0..200 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }

        #[derive(Default)]
        struct FrameInfo {
            paused_rect: Option<egui::Rect>,
            new_count: usize,
            btn_rect: Option<egui::Rect>,
            clicked: bool,
            last_rendered: Option<String>,
            scroll_offset: f32,
            max_offset: f32,
        }

        let step = |chat: &mut ChannelChat,
                    cache: &mut CombinedLinesCache,
                    time: f64,
                    events: Vec<egui::Event>|
         -> FrameInfo {
            let mut info = FrameInfo::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(420.0, 320.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    let paused = chat_scroll_view(
                        ui,
                        chat,
                        &mut [],
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, chat, others, slice, heights| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &(src, idx) in slice {
                                let y0 = ui.cursor().top();
                                if let Some(l) = line_at(chat, others, src, idx) {
                                    ui.label(&l.text);
                                    info.last_rendered = Some(l.text.clone());
                                }
                                heights.push((ui.cursor().top() - y0).max(0.0));
                            }
                        },
                    );
                    let id = ui.make_persistent_id(egui::IdSalt::new((
                        "chat_scroll",
                        chat.login.as_str(),
                        false,
                    )));
                    if let Some(st) = egui::scroll_area::State::load(ui.ctx(), id) {
                        info.scroll_offset = st.clamped_offset().y;
                    }
                    if let Some((r, new_count)) = paused {
                        info.paused_rect = Some(r);
                        info.new_count = new_count;
                        let btn = draw_paused_banner(ui.ctx(), r, &chat.login, new_count);
                        info.btn_rect = Some(btn.rect);
                        if btn.clicked() {
                            info.clicked = true;
                            chat.jump_bottom = true;
                            ui.ctx().request_repaint();
                        }
                    }
                    info.max_offset = info.scroll_offset;
                });
            });
            out.textures_delta.clear();
            info
        };

        // Estabilizar al final.
        for i in 0..4 {
            step(&mut chat, &mut cache, i as f64 * 0.05, vec![]);
        }
        // Subir para pausar.
        let center = egui::pos2(150.0, 100.0);
        step(
            &mut chat,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 500.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let mut s = FrameInfo::default();
        for i in 1..=10 {
            s = step(&mut chat, &mut cache, 0.30 + i as f64 * 0.05, vec![]);
        }
        assert!(s.paused_rect.is_some(), "debe estar pausado tras subir");

        // Acumular 1600 mensajes nuevos (supera MAX_CHAT_LINES = 1500, dentro de 2 * MAX_CHAT_LINES).
        for n in 200..1800 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        assert_eq!(chat.lines.len(), 1800);
        // Dos fotogramas para que el área del botón conozca su tamaño final con el nuevo texto.
        step(&mut chat, &mut cache, 0.90, vec![]);
        s = step(&mut chat, &mut cache, 0.95, vec![]);
        assert_eq!(s.new_count, 1600);
        let paused_rect = s.paused_rect.expect("zona pausada");
        let btn_rect = s.btn_rect.expect("rect del botón");
        assert!(
            btn_rect.bottom() <= paused_rect.bottom() + 0.5,
            "el botón ({btn_rect:?}) no debe salirse por debajo de la lista ({paused_rect:?})"
        );

        // Pulsar «ir al final».
        let click_pos = btn_rect.center();
        step(
            &mut chat,
            &mut cache,
            1.00,
            vec![egui::Event::PointerMoved(click_pos)],
        );
        step(
            &mut chat,
            &mut cache,
            1.05,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let release = step(
            &mut chat,
            &mut cache,
            1.10,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(release.clicked, "el clic en «ir al final» debe registrarse");

        for k in 0..4 {
            s = step(&mut chat, &mut cache, 1.15 + k as f64 * 0.05, vec![]);
        }
        assert!(
            s.paused_rect.is_none(),
            "tras pulsar «ir al final» no debe seguir en pausa"
        );
        assert!(!chat.paused);
        assert_eq!(
            chat.lines.len(),
            super::super::chat_store::MAX_CHAT_LINES,
            "al reanudar debe recortar al tope normal MAX_CHAT_LINES"
        );
        assert_eq!(s.last_rendered.as_deref(), Some("m-1799"));
        assert!(
            s.scroll_offset > 100.0,
            "debe estar al final, no arriba en 0.0 (offset={})",
            s.scroll_offset
        );

        // Siguen llegando mensajes: stick_to_bottom debe seguir pegado al fondo.
        for n in 1800..1810 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        for k in 0..3 {
            s = step(&mut chat, &mut cache, 1.40 + k as f64 * 0.05, vec![]);
        }
        assert!(
            s.paused_rect.is_none(),
            "stick_to_bottom debe seguir activo tras reanudar"
        );
        assert_eq!(s.last_rendered.as_deref(), Some("m-1809"));
    }

    #[test]
    fn scrolling_manually_to_bottom_resumes_synchronizes_and_trims_buffer() {
        let ctx = egui::Context::default();
        let mut chat = ChannelChat::new("canal", 1.0);
        let mut cache = CombinedLinesCache::default();
        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        for n in 0..200 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }

        let step = |chat: &mut ChannelChat,
                    cache: &mut CombinedLinesCache,
                    time: f64,
                    events: Vec<egui::Event>|
         -> (Option<(egui::Rect, usize)>, Option<String>) {
            let mut paused = None;
            let mut last_rendered = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    paused = chat_scroll_view(
                        ui,
                        chat,
                        &mut [],
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, chat, others, slice, heights| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &(src, idx) in slice {
                                let y0 = ui.cursor().top();
                                if let Some(l) = line_at(chat, others, src, idx) {
                                    ui.label(&l.text);
                                    last_rendered = Some(l.text.clone());
                                }
                                heights.push((ui.cursor().top() - y0).max(0.0));
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
            (paused, last_rendered)
        };

        for i in 0..4 {
            step(&mut chat, &mut cache, i as f64 * 0.05, vec![]);
        }
        let center = egui::pos2(150.0, 100.0);
        step(
            &mut chat,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        // Subir para pausar.
        step(
            &mut chat,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 400.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(&mut chat, &mut cache, 0.30 + i as f64 * 0.05, vec![]);
        }

        // Acumular mensajes más largos (varias líneas) para que el contenido al sincronizar sea más alto.
        for n in 200..1800 {
            chat.push_chat_line(line(
                "ana",
                &format!("m-{n} texto largo acumulado mientras el chat estaba pausado en directo"),
                false,
            ));
        }
        assert_eq!(chat.lines.len(), 1800);
        let (paused, _) = step(&mut chat, &mut cache, 0.90, vec![]);
        assert_eq!(paused.map(|(_, c)| c), Some(1600));

        // Bajar a mano con la rueda hasta el fondo.
        step(
            &mut chat,
            &mut cache,
            0.95,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -600.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let mut paused_after = None;
        let mut last = None;
        for i in 1..=12 {
            let (p, l) = step(&mut chat, &mut cache, 0.95 + i as f64 * 0.05, vec![]);
            paused_after = p;
            last = l;
        }
        assert!(
            paused_after.is_none(),
            "bajar a mano hasta el final debe reanudar sin quedarse atascado en pausa"
        );
        assert!(!chat.paused);
        assert_eq!(chat.lines.len(), super::super::chat_store::MAX_CHAT_LINES);
        assert!(
            last.as_deref().is_some_and(|t| t.starts_with("m-1799")),
            "debe mostrar el último mensaje acumulado, obtuvo {last:?}"
        );

        // Siguen llegando mensajes: stick_to_bottom debe seguir pegado al fondo.
        for n in 1800..1810 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        for i in 0..3 {
            let (p, l) = step(&mut chat, &mut cache, 1.65 + i as f64 * 0.05, vec![]);
            paused_after = p;
            last = l;
        }
        assert!(
            paused_after.is_none(),
            "stick_to_bottom debe reactivarse al bajar a mano"
        );
        assert_eq!(last.as_deref(), Some("m-1809"));
    }

    #[test]
    fn clicking_jump_bottom_in_combined_chat_resumes_and_trims_all_channels() {
        let ctx = egui::Context::default();
        let mut chat_a = ChannelChat::new("canal_a", 1.0);
        let mut others = vec![ChannelChat::new("canal_b", 1.0)];
        let mut cache = CombinedLinesCache::default();
        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        let base = chrono::Local::now();
        for n in 0..100 {
            let mut la = line("ana", &format!("a-{n}"), false);
            la.time = base + chrono::Duration::milliseconds((n * 2) as i64);
            chat_a.push_chat_line(la);
            let mut lb = line("luis", &format!("b-{n}"), false);
            lb.time = base + chrono::Duration::milliseconds((n * 2 + 1) as i64);
            others[0].push_chat_line(lb);
        }

        let step = |chat: &mut ChannelChat,
                    others: &mut [ChannelChat],
                    cache: &mut CombinedLinesCache,
                    time: f64,
                    events: Vec<egui::Event>|
         -> (Option<(egui::Rect, usize)>, Option<egui::Rect>, bool) {
            let mut paused = None;
            let mut btn_rect = None;
            let mut clicked = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(420.0, 320.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    paused = chat_scroll_view(
                        ui,
                        chat,
                        others,
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, chat, others, slice, heights| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &(src, idx) in slice {
                                let y0 = ui.cursor().top();
                                if let Some(l) = line_at(chat, others, src, idx) {
                                    ui.label(&l.text);
                                }
                                heights.push((ui.cursor().top() - y0).max(0.0));
                            }
                        },
                    );
                    if let Some((r, new_count)) = paused {
                        let btn = draw_paused_banner(ui.ctx(), r, &chat.login, new_count);
                        btn_rect = Some(btn.rect);
                        if btn.clicked() {
                            clicked = true;
                            chat.jump_bottom = true;
                            ui.ctx().request_repaint();
                        }
                    }
                });
            });
            out.textures_delta.clear();
            (paused, btn_rect, clicked)
        };

        for i in 0..4 {
            step(
                &mut chat_a,
                &mut others,
                &mut cache,
                i as f64 * 0.05,
                vec![],
            );
        }
        let center = egui::pos2(150.0, 100.0);
        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 500.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(
                &mut chat_a,
                &mut others,
                &mut cache,
                0.30 + i as f64 * 0.05,
                vec![],
            );
        }
        assert!(chat_a.paused && others[0].paused);

        for n in 100..1700 {
            let mut la = line("ana", &format!("a-{n}"), false);
            la.time = base + chrono::Duration::milliseconds((n * 2) as i64);
            chat_a.push_chat_line(la);
            let mut lb = line("luis", &format!("b-{n}"), false);
            lb.time = base + chrono::Duration::milliseconds((n * 2 + 1) as i64);
            others[0].push_chat_line(lb);
        }
        assert_eq!(chat_a.lines.len(), 1700);
        assert_eq!(others[0].lines.len(), 1700);
        let (_, btn_rect, _) = step(&mut chat_a, &mut others, &mut cache, 0.90, vec![]);
        let (paused, btn_rect2, _) = step(&mut chat_a, &mut others, &mut cache, 0.95, vec![]);
        assert_eq!(paused.map(|(_, c)| c), Some(3200));
        let click_pos = btn_rect2.or(btn_rect).expect("rect del botón").center();

        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            1.00,
            vec![egui::Event::PointerMoved(click_pos)],
        );
        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            1.05,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let (_, _, clicked) = step(
            &mut chat_a,
            &mut others,
            &mut cache,
            1.10,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(clicked);

        let mut last_paused = None;
        for k in 0..4 {
            let (p, _, _) = step(
                &mut chat_a,
                &mut others,
                &mut cache,
                1.15 + k as f64 * 0.05,
                vec![],
            );
            last_paused = p;
        }
        assert!(last_paused.is_none());
        assert!(!chat_a.paused && !others[0].paused);
        assert_eq!(chat_a.lines.len(), super::super::chat_store::MAX_CHAT_LINES);
        assert_eq!(
            others[0].lines.len(),
            super::super::chat_store::MAX_CHAT_LINES
        );
    }
}
