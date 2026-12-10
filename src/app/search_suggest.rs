//! Buscador de la barra superior con sugerencias de canales al escribir (las más populares
//! primero) para no abrir uno que no era: clic para verlo y clic derecho (o «⊞») para añadirlo
//! al mosaico sin quitar el que se ve.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui::{self, Sense};

use super::search_box::search_box;
use super::{App, Event, Page, sidebar, style, widgets};
use crate::helix::{self, Helix};
use crate::images::ImageCache;

/// Caracteres que hacen falta (ya limpio el texto) para buscar sugerencias.
const MIN_QUERY_CHARS: usize = 2;
/// Tiempo sin teclear antes de buscar.
const DEBOUNCE: Duration = Duration::from_millis(300);
/// Filas de la lista.
const MAX_SUGGESTIONS: usize = 6;
/// Búsquedas recientes que se recuerdan para no repetir llamadas al borrar y reescribir.
const CACHE_ENTRIES: usize = 20;
/// Validez de una búsqueda recordada.
const CACHE_TTL: Duration = Duration::from_secs(120);
/// Lado del avatar de cada fila.
const AVATAR: f32 = 24.0;
/// Alto de cada fila.
const ROW_H: f32 = 40.0;
/// Alto de la fila que pide iniciar sesión.
const SIGN_IN_H: f32 = 32.0;
/// Lado del «⊞» de las filas en directo.
const MOSAIC_BTN: f32 = 28.0;
/// Id del cuadro de texto del buscador.
const FIELD_ID: &str = "top_search";

/// Un canal sugerido, listo para pintar.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub login: String,
    pub name: String,
    pub avatar: String,
    /// `None` si está desconectado.
    pub live: Option<LiveInfo>,
}

/// Datos del directo de un canal sugerido.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveInfo {
    pub category: String,
    /// `None` si no se pudieron consultar los directos.
    pub viewers: Option<u64>,
}

/// Texto del campo listo para buscar: en minúsculas, sin espacios, `#` ni `@` y, si es un
/// enlace de Twitch, sólo el canal (`twitch.tv/tfue/videos` → `tfue`).
pub(super) fn clean_query(raw: &str) -> String {
    const HOST: &str = "twitch.tv/";
    let lower = raw.trim().to_lowercase();
    let text = match lower.find(HOST) {
        Some(at) => lower[at + HOST.len()..]
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default(),
        None => lower.as_str(),
    };
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '#' && *c != '@')
        .collect()
}

/// Ordena los resultados de la búsqueda: primero la coincidencia exacta, luego los que están
/// en directo de más a menos espectadores y después el resto en el orden de Twitch.
/// `streams` son los directos de los canales que la búsqueda dio en directo (`None` si no se
/// pudieron consultar: entonces se fía de la búsqueda y no hay espectadores).
pub(super) fn rank_suggestions(
    mut results: Vec<helix::ChannelResult>,
    streams: Option<&[helix::Stream]>,
    query: &str,
) -> Vec<Suggestion> {
    let stream_of = |login: &str| {
        streams.and_then(|s| s.iter().find(|s| s.user_login.eq_ignore_ascii_case(login)))
    };
    if streams.is_some() {
        // Un canal que acaba de cortar sale en directo en la búsqueda, pero ya no en /streams.
        for r in &mut results {
            r.is_live = stream_of(&r.broadcaster_login).is_some();
        }
    }
    // Orden estable: los desconectados (0) conservan el de Twitch y `rank_search` agrupa
    // después exacto, en directo y resto sin deshacer el orden por espectadores.
    results.sort_by_key(|r| Reverse(stream_of(&r.broadcaster_login).map_or(0, |s| s.viewer_count)));
    helix::rank_search(results, query)
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|r| {
            let stream = stream_of(&r.broadcaster_login);
            to_suggestion(r, stream)
        })
        .collect()
}

fn to_suggestion(r: helix::ChannelResult, stream: Option<&helix::Stream>) -> Suggestion {
    let live = r.is_live.then(|| LiveInfo {
        category: stream
            .map(|s| s.game_name.clone())
            .filter(|g| !g.is_empty())
            .unwrap_or(r.game_name),
        viewers: stream.map(|s| s.viewer_count),
    });
    Suggestion {
        avatar: small_avatar(&r.thumbnail_url),
        login: r.broadcaster_login,
        name: r.display_name,
        live,
    }
}

/// Lo que se pide desde el buscador o desde un resultado de la búsqueda.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum SearchPick {
    /// Ver el directo en lugar del que se ve.
    Watch(String),
    /// Añadirlo al mosaico como un directo más.
    Mosaic(String),
    /// Página del canal (está desconectado).
    Channel(String),
    /// Clic derecho en uno desconectado: aviso con su nombre.
    NotLive(String),
    /// Página de resultados con el texto escrito.
    Search(String),
    /// Ajustes, para iniciar sesión.
    SignIn,
}

/// Fila de la lista bajo el buscador.
#[derive(Debug, Clone, Copy)]
pub(super) enum Row<'a> {
    Channel(&'a Suggestion),
    /// Sin sesión no hay sugerencias: una sola fila que lleva a iniciarla.
    SignIn,
}

/// Clic (`secondary`: clic derecho) en un canal: en directo, verlo o añadirlo al mosaico;
/// desconectado, su página o el aviso de que no está en directo.
pub(super) fn channel_pick(login: &str, name: &str, live: bool, secondary: bool) -> SearchPick {
    match (live, secondary) {
        (true, false) => SearchPick::Watch(login.to_string()),
        (true, true) => SearchPick::Mosaic(login.to_string()),
        (false, false) => SearchPick::Channel(login.to_string()),
        (false, true) => SearchPick::NotLive(name.to_string()),
    }
}

pub(super) fn row_pick(row: Row<'_>, secondary: bool) -> SearchPick {
    match row {
        Row::Channel(s) => channel_pick(&s.login, &s.name, s.live.is_some(), secondary),
        Row::SignIn => SearchPick::SignIn,
    }
}

/// Enter: la fila marcada con las flechas o, si no hay, buscar lo escrito.
pub(super) fn enter_pick(marked: Option<&Suggestion>, typed: &str) -> SearchPick {
    match marked {
        Some(s) => row_pick(Row::Channel(s), false),
        None => SearchPick::Search(typed.to_string()),
    }
}

/// Avatar de 70×70 en lugar del de 300×300 que da la búsqueda: la fila lo pinta a 24 px.
fn small_avatar(url: &str) -> String {
    url.replace("-300x300.", "-70x70.")
}

/// Segunda línea de una fila en directo: «En directo · Fortnite · 12,3 mil».
fn live_line(info: &LiveInfo) -> String {
    let mut parts = vec!["En directo".to_string()];
    if !info.category.is_empty() {
        parts.push(info.category.clone());
    }
    if let Some(v) = info.viewers {
        parts.push(helix::compact_number(v));
    }
    parts.join(" · ")
}

/// Búsquedas recientes (texto → sugerencias) con caducidad.
#[derive(Default)]
struct SuggestCache {
    entries: VecDeque<(String, Instant, Vec<Suggestion>)>,
}

impl SuggestCache {
    fn get(&self, query: &str, now: Instant) -> Option<&[Suggestion]> {
        self.entries
            .iter()
            .find(|(q, at, _)| q == query && now.duration_since(*at) < CACHE_TTL)
            .map(|(_, _, items)| items.as_slice())
    }

    fn insert(&mut self, query: String, items: Vec<Suggestion>, now: Instant) {
        self.entries
            .retain(|(q, at, _)| *q != query && now.duration_since(*at) < CACHE_TTL);
        self.entries.push_back((query, now, items));
        while self.entries.len() > CACHE_ENTRIES {
            self.entries.pop_front();
        }
    }
}

/// Qué hacer tras mirar el texto del campo.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Idle,
    /// Volver a mirar dentro de este tiempo (retardo tras la última pulsación).
    Wait(Duration),
    Search(String),
}

/// Estado de las sugerencias del buscador.
#[derive(Default)]
pub(super) struct SearchSuggest {
    /// Texto limpio del campo la última vez que se miró.
    query: String,
    /// Cuándo buscar `query` si nadie vuelve a teclear.
    due: Option<Instant>,
    in_flight: Option<String>,
    /// Lista que se muestra.
    shown: Vec<Suggestion>,
    /// Fila marcada con el teclado.
    selected: Option<usize>,
    /// Cerrada con Esc hasta que cambie el texto.
    dismissed: bool,
    cache: SuggestCache,
}

impl SearchSuggest {
    /// Mira el texto del campo. `logged_in` sólo se consulta si hay texto suficiente.
    pub(super) fn update(
        &mut self,
        raw: &str,
        logged_in: impl FnOnce() -> bool,
        now: Instant,
    ) -> Step {
        let mut query = clean_query(raw);
        if query.chars().count() >= MIN_QUERY_CHARS && !logged_in() {
            query.clear();
        }
        if query != self.query {
            self.set_query(query, now);
        }
        match self.due {
            Some(due) if now >= due => {
                self.due = None;
                self.start_search()
            }
            Some(due) => Step::Wait(due - now),
            None => Step::Idle,
        }
    }

    fn set_query(&mut self, query: String, now: Instant) {
        self.query = query;
        self.selected = None;
        self.dismissed = false;
        self.due = None;
        if self.query.chars().count() < MIN_QUERY_CHARS {
            self.shown.clear();
        } else if let Some(items) = self.cache.get(&self.query, now) {
            self.shown = items.to_vec();
        } else {
            // Mientras tanto sigue a la vista la lista anterior, sin fila marcada.
            self.due = Some(now + DEBOUNCE);
        }
    }

    fn start_search(&mut self) -> Step {
        if self.in_flight.as_deref() == Some(self.query.as_str()) {
            return Step::Idle;
        }
        self.in_flight = Some(self.query.clone());
        Step::Search(self.query.clone())
    }

    /// Llega la respuesta de la búsqueda de `query`: se recuerda y, si el campo sigue con ese
    /// texto, se muestra. Devuelve si cambió la lista visible.
    pub(super) fn receive(
        &mut self,
        query: String,
        result: Result<Vec<Suggestion>, String>,
        now: Instant,
    ) -> bool {
        if self.in_flight.as_deref() == Some(query.as_str()) {
            self.in_flight = None;
        }
        let current = query == self.query;
        match result {
            Ok(items) => {
                if current {
                    self.shown = items.clone();
                    self.selected = None;
                }
                self.cache.insert(query, items, now);
            }
            Err(e) => {
                log::warn!("sugerencias para «{query}»: {e}");
                if current {
                    self.shown.clear();
                }
            }
        }
        current
    }

    fn is_open(&self) -> bool {
        !self.dismissed && !self.shown.is_empty()
    }

    /// ↓ baja una fila; ↑ sube y, desde la primera, vuelve al texto escrito.
    fn move_selection(&mut self, down: usize, up: usize) {
        let Some(last) = self.shown.len().checked_sub(1) else {
            return;
        };
        for _ in 0..down {
            self.selected = Some(self.selected.map_or(0, |i| (i + 1).min(last)));
        }
        for _ in 0..up {
            self.selected = self.selected.and_then(|i| i.checked_sub(1));
        }
    }

    fn picked(&self) -> Option<&Suggestion> {
        (!self.dismissed)
            .then_some(self.selected)
            .flatten()
            .and_then(|i| self.shown.get(i))
    }

    fn dismiss(&mut self) {
        self.dismissed = true;
        self.selected = None;
    }

    fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Cierra la lista (al abrir un canal); conserva las búsquedas recordadas.
    fn reset(&mut self) {
        self.query.clear();
        self.shown.clear();
        self.selected = None;
        self.due = None;
        self.dismissed = false;
    }
}

impl App {
    /// Buscador de `width` de ancho con la lista de sugerencias colgando debajo, por encima
    /// del resto (también del vídeo, que se recorta bajo ella). Devuelve lo pedido.
    pub(super) fn top_search(&mut self, ui: &mut egui::Ui, width: f32) -> Option<SearchPick> {
        let id = egui::Id::unique(FIELD_ID);
        let popup_id = id.with("suggest");
        let focused = ui.memory(|m| m.has_focus(id));
        let suggesting = focused && self.search_suggest.is_open();
        if suggesting {
            self.suggest_keys(ui);
        }
        let list = suggesting || (focused && self.sign_in_hint());
        let field = keep_focus_over(ui, popup_id, list, |ui| {
            search_box(
                ui,
                &mut self.search_input,
                "Buscar canales",
                width,
                id,
                suggesting,
            )
        });
        let enter = field.edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let mut pick = if field.button.clicked() {
            Some(SearchPick::Search(self.search_input.clone()))
        } else {
            enter.then(|| enter_pick(self.search_suggest.picked(), &self.search_input))
        };
        if field.edit.gained_focus()
            || (!field.edit.has_focus()
                && !field.edit.lost_focus()
                && !ui.input(|i| i.pointer.primary_down() || i.pointer.any_click()))
        {
            self.search_suggest.clear_selection();
        }
        self.refresh_search_suggest(ui.ctx());
        if field.edit.has_focus() {
            pick = self.draw_suggestions(ui, popup_id, field.frame).or(pick);
        }
        pick
    }

    /// Hace lo pedido desde el buscador y lo deja listo para la siguiente vez: tras abrir algo
    /// se vacía y suelta el foco; con el aviso de «no está en directo» la lista sigue abierta.
    pub(super) fn apply_top_search(&mut self, ctx: &egui::Context, pick: SearchPick) {
        match &pick {
            // Tras buscar, el texto se queda (como en Twitch) y, al volver al campo, también
            // sus sugerencias, sin volver a pedirlas.
            SearchPick::NotLive(_) | SearchPick::Search(_) => {}
            _ => {
                self.search_input.clear();
                self.search_suggest.reset();
                ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique(FIELD_ID)));
            }
        }
        self.apply_search_pick(pick);
    }

    /// Hace lo pedido desde el buscador o desde un resultado de la búsqueda.
    pub(super) fn apply_search_pick(&mut self, pick: SearchPick) {
        match pick {
            SearchPick::Watch(login) => self.open_live(None, &login),
            SearchPick::Mosaic(login) => self.add_to_mosaic(&login),
            SearchPick::Channel(login) => self.navigate(Page::Channel(login.to_lowercase())),
            SearchPick::NotLive(name) => self.notice(format!("{name} no está en directo.")),
            SearchPick::Search(text) => self.run_search(text),
            SearchPick::SignIn => self.navigate(Page::Settings),
        }
    }

    /// Sin sesión y con algo escrito: la lista sólo dice cómo tener sugerencias.
    fn sign_in_hint(&self) -> bool {
        !self.logged_in() && clean_query(&self.search_input).chars().count() >= MIN_QUERY_CHARS
    }

    pub(super) fn handle_search_suggestions(
        &mut self,
        query: String,
        result: Result<Vec<Suggestion>, String>,
    ) {
        self.search_suggest.receive(query, result, Instant::now());
    }

    /// ↓/↑ mueven la fila marcada y Esc cierra la lista; se consumen antes que el campo.
    fn suggest_keys(&mut self, ui: &mut egui::Ui) {
        let none = egui::Modifiers::NONE;
        let (down, up, escape) = ui.input_mut(|i| {
            (
                i.count_and_consume_key(none, egui::Key::ArrowDown),
                i.count_and_consume_key(none, egui::Key::ArrowUp),
                i.consume_key(none, egui::Key::Escape),
            )
        });
        self.search_suggest.move_selection(down, up);
        if escape {
            self.search_suggest.dismiss();
        }
    }

    fn refresh_search_suggest(&mut self, ctx: &egui::Context) {
        let store = &self.store;
        let step = self.search_suggest.update(
            &self.search_input,
            || store.get().is_some(),
            Instant::now(),
        );
        match step {
            Step::Idle => {}
            Step::Wait(delay) => ctx.request_repaint_after(delay),
            Step::Search(query) => {
                let (b, h) = (self.bridge.clone(), self.helix.clone());
                self.bridge.spawn(async move {
                    let result = fetch_suggestions(&h, &query)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    b.send(Event::SearchSuggestions { query, result });
                });
            }
        }
    }

    /// Lista bajo `anchor`: las sugerencias o, sin sesión, la fila para iniciarla. Devuelve lo
    /// pedido con un clic en ella.
    fn draw_suggestions(
        &mut self,
        ui: &egui::Ui,
        popup_id: egui::Id,
        anchor: egui::Rect,
    ) -> Option<SearchPick> {
        let sign_in = self.sign_in_hint();
        if !sign_in && !self.search_suggest.is_open() {
            return None;
        }
        let (items, selected) = (&self.search_suggest.shown, self.search_suggest.selected);
        let images = &mut self.images;
        let width = anchor.width() - 8.0;
        egui::Popup::new(popup_id, ui.ctx().clone(), anchor, ui.layer_id())
            .kind(egui::PopupKind::Popup)
            .close_behavior(egui::PopupCloseBehavior::IgnoreClicks)
            .gap(2.0)
            .width(anchor.width())
            .frame(
                egui::Frame::popup(ui.style())
                    .fill(style::panel())
                    .inner_margin(egui::Margin::same(4)),
            )
            .show(|ui| {
                if sign_in {
                    sign_in_row(ui, width)
                } else {
                    suggestion_rows(ui, images, items, selected, width)
                }
            })
            .and_then(|r| r.inner)
    }
}

/// Busca `query` y, en una sola llamada más, los directos de los que salen en directo.
async fn fetch_suggestions(h: &Helix, query: &str) -> anyhow::Result<Vec<Suggestion>> {
    let results = h.search_channels(query).await?;
    let live: Vec<String> = results
        .iter()
        .filter(|r| r.is_live)
        .map(|r| r.broadcaster_login.clone())
        .collect();
    let streams = if live.is_empty() {
        Some(Vec::new())
    } else {
        h.streams_by_login(&live)
            .await
            .map_err(|e| log::warn!("sugerencias: directos de «{query}»: {e:#}"))
            .ok()
    };
    Ok(rank_suggestions(results, streams.as_deref(), query))
}

/// Pinta el campo sin soltar el foco si se pulsa sobre la lista (`popup_id`): el clic en una
/// fila tiene que llegar con la lista aún abierta.
fn keep_focus_over<R>(
    ui: &mut egui::Ui,
    popup_id: egui::Id,
    open: bool,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let layer = egui::LayerId::new(egui::Order::Foreground, popup_id);
    let ctx = ui.ctx().clone();
    let over_list =
        open && ctx.pointer_interact_pos().and_then(|p| ctx.layer_id_at(p)) == Some(layer);
    if !over_list {
        return add(ui);
    }
    let before = ctx.options(|o| o.input_options.surrender_focus_on);
    ctx.options_mut(|o| o.input_options.surrender_focus_on = egui::SurrenderFocusOn::Never);
    let out = add(ui);
    ctx.options_mut(|o| o.input_options.surrender_focus_on = before);
    out
}

fn suggestion_rows(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    items: &[Suggestion],
    selected: Option<usize>,
    width: f32,
) -> Option<SearchPick> {
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut picked = None;
    for (i, s) in items.iter().enumerate() {
        picked = suggestion_row(ui, images, s, selected == Some(i), width).or(picked);
    }
    picked
}

/// Fila: avatar, nombre en negrita y debajo «● En directo · categoría · espectadores» o
/// «Desconectado». En directo y con el ratón encima (o marcada) enseña «⊞» a la derecha.
/// Devuelve lo pedido con un clic, un clic derecho o el «⊞».
fn suggestion_row(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    s: &Suggestion,
    selected: bool,
    width: f32,
) -> Option<SearchPick> {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, ROW_H), Sense::hover());
    let id = ui.scope_id().with(("sugerencia", &s.login));
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    // Con el puntero sobre el «⊞» la fila sigue marcada (el botón está por encima de ella).
    let hovered = ui.rect_contains_pointer(rect);
    paint_row_fill(ui, rect, selected, hovered);
    let live = s.live.is_some();
    let text_right = rect.right() - if live { MOSAIC_BTN + 8.0 } else { 6.0 };
    paint_suggestion(ui, images, s, rect, text_right);
    if live && (hovered || selected) {
        let button = mosaic_button(ui, rect, id.with("mosaico"));
        if button.clicked() || button.secondary_clicked() {
            return Some(SearchPick::Mosaic(s.login.clone()));
        }
    }
    let secondary = resp.secondary_clicked();
    (secondary || resp.clicked()).then(|| row_pick(Row::Channel(s), secondary))
}

fn paint_row_fill(ui: &egui::Ui, rect: egui::Rect, selected: bool, hovered: bool) {
    let fill = if selected {
        style::accent_dim().gamma_multiply(0.6)
    } else if hovered {
        style::hover()
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, style::R_CONTROL, fill);
}

/// Avatar, nombre y estado de la fila, con el texto hasta `text_right`.
fn paint_suggestion(
    ui: &egui::Ui,
    images: &mut ImageCache,
    s: &Suggestion,
    rect: egui::Rect,
    text_right: f32,
) {
    let av = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 6.0 + AVATAR / 2.0, rect.center().y),
        egui::vec2(AVATAR, AVATAR),
    );
    widgets::paint_avatar(ui, images, av, &s.avatar, &s.name);
    let x = av.right() + 8.0;
    let text_w = (text_right - x).max(10.0);
    let painter = ui.painter();
    let name = sidebar::truncated(
        painter,
        &s.name,
        style::bold_font(13.5),
        style::TEXT,
        text_w,
    );
    painter.galley(egui::pos2(x, rect.top() + 4.0), name, style::TEXT);
    let status = painter.layout_job(status_job(s.live.as_ref(), text_w));
    painter.galley(egui::pos2(x, rect.top() + 22.0), status, style::TEXT_DIM);
}

/// «⊞» a la derecha de la fila: añade el canal al mosaico, como el clic derecho.
fn mosaic_button(ui: &egui::Ui, row: egui::Rect, id: egui::Id) -> egui::Response {
    let rect = egui::Rect::from_center_size(
        egui::pos2(row.right() - 4.0 - MOSAIC_BTN / 2.0, row.center().y),
        egui::vec2(MOSAIC_BTN, MOSAIC_BTN),
    );
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let (fill, color) = if resp.hovered() {
        (style::panel_hi(), style::TEXT)
    } else {
        (egui::Color32::TRANSPARENT, style::TEXT_DIM)
    };
    ui.painter().rect_filled(rect, style::R_CONTROL, fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "⊞",
        egui::FontId::proportional(15.0),
        color,
    );
    resp.on_hover_text("Añadir al mosaico (clic derecho)")
}

/// Única fila sin sesión: lleva a Ajustes para iniciarla.
fn sign_in_row(ui: &mut egui::Ui, width: f32) -> Option<SearchPick> {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, SIGN_IN_H), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_row_fill(ui, rect, false, resp.hovered());
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "Inicia sesión para ver sugerencias",
        egui::FontId::proportional(13.0),
        style::TEXT_DIM,
    );
    let secondary = resp.secondary_clicked();
    (secondary || resp.clicked()).then(|| row_pick(Row::SignIn, secondary))
}

/// Segunda línea de la fila, con el punto en rojo si está en directo.
fn status_job(live: Option<&LiveInfo>, width: f32) -> egui::text::LayoutJob {
    let font = egui::FontId::proportional(12.0);
    let mut job = egui::text::LayoutJob::default();
    match live {
        Some(info) => {
            job.append(
                "● ",
                0.0,
                egui::TextFormat::simple(font.clone(), style::LIVE),
            );
            job.append(
                &live_line(info),
                0.0,
                egui::TextFormat::simple(font, style::TEXT_DIM),
            );
        }
        None => job.append(
            "Desconectado",
            0.0,
            egui::TextFormat::simple(font, style::TEXT_DIM),
        ),
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(login: &str, live: bool) -> helix::ChannelResult {
        helix::ChannelResult {
            id: format!("id-{login}"),
            broadcaster_login: login.into(),
            display_name: login.to_uppercase(),
            game_name: "Juego viejo".into(),
            is_live: live,
            thumbnail_url: format!("https://cdn/{login}-profile_image-300x300.png"),
            title: String::new(),
        }
    }

    fn stream(login: &str, viewers: u64) -> helix::Stream {
        helix::Stream {
            user_id: format!("id-{login}"),
            user_login: login.into(),
            user_name: login.into(),
            game_id: String::new(),
            game_name: "Fortnite".into(),
            title: String::new(),
            viewer_count: viewers,
            started_at: String::new(),
            thumbnail_url: String::new(),
            tags: Vec::new(),
        }
    }

    fn logins(items: &[Suggestion]) -> Vec<&str> {
        items.iter().map(|s| s.login.as_str()).collect()
    }

    fn suggestion(login: &str) -> Suggestion {
        Suggestion {
            login: login.into(),
            name: login.into(),
            avatar: String::new(),
            live: None,
        }
    }

    #[test]
    fn clean_query_strips_marks_spaces_and_links() {
        assert_eq!(clean_query("  #Tfue "), "tfue");
        assert_eq!(clean_query("@tfue"), "tfue");
        assert_eq!(clean_query("tf ue"), "tfue");
        assert_eq!(clean_query("https://www.twitch.tv/Tfue"), "tfue");
        assert_eq!(clean_query("twitch.tv/tfue/videos?filter=all"), "tfue");
        assert_eq!(clean_query("https://twitch.tv/@tfue/"), "tfue");
        assert_eq!(clean_query("https://www.twitch.tv/"), "");
        assert_eq!(clean_query(""), "");
    }

    #[test]
    fn exact_first_then_live_by_viewers_then_twitch_order() {
        let results = vec![
            result("tfue_fan", false),
            result("tfuel", true),
            result("tfue_clips", false),
            result("tfuego", true),
            result("tfue", true),
            result("tfue2", true),
        ];
        let streams = [
            stream("tfuel", 50),
            stream("tfuego", 900),
            stream("tfue", 10),
        ];
        let ranked = rank_suggestions(results, Some(&streams), "tfue");
        // `tfue2` salía en directo en la búsqueda, pero ya no en /streams: va con el resto.
        assert_eq!(
            logins(&ranked),
            ["tfue", "tfuego", "tfuel", "tfue_fan", "tfue_clips", "tfue2"]
        );
        let first = ranked[0].live.as_ref().expect("tfue en directo");
        assert_eq!(first.category, "Fortnite");
        assert_eq!(first.viewers, Some(10));
        assert_eq!(ranked[3].live, None);
        assert_eq!(ranked[0].avatar, "https://cdn/tfue-profile_image-70x70.png");
    }

    #[test]
    fn exact_match_by_display_name_and_at_most_six_rows() {
        let mut results: Vec<_> = (0..10)
            .map(|i| result(&format!("canal{i}"), false))
            .collect();
        results[7].display_name = "Tfue".into();
        let ranked = rank_suggestions(results, Some(&[]), "tfue");
        assert_eq!(ranked.len(), MAX_SUGGESTIONS);
        assert_eq!(ranked[0].login, "canal7");
        assert_eq!(ranked[1].login, "canal0");
    }

    #[test]
    fn without_streams_trusts_search_and_has_no_viewers() {
        let results = vec![result("b", false), result("a", true)];
        let ranked = rank_suggestions(results, None, "x");
        assert_eq!(logins(&ranked), ["a", "b"]);
        let live = ranked[0]
            .live
            .as_ref()
            .expect("en directo según la búsqueda");
        assert_eq!(live.category, "Juego viejo");
        assert_eq!(live.viewers, None);
        assert_eq!(live_line(live), "En directo · Juego viejo");
    }

    #[test]
    fn live_line_joins_category_and_viewers() {
        let info = LiveInfo {
            category: "Fortnite".into(),
            viewers: Some(12_345),
        };
        assert_eq!(live_line(&info), "En directo · Fortnite · 12,3 mil");
    }

    #[test]
    fn searches_once_300_ms_after_the_last_key() {
        let t0 = Instant::now();
        let mut s = SearchSuggest::default();
        assert_eq!(s.update("t", || true, t0), Step::Idle);
        assert_eq!(s.update("tf", || true, t0), Step::Wait(DEBOUNCE));
        let later = t0 + Duration::from_millis(200);
        assert_eq!(s.update("tfu", || true, later), Step::Wait(DEBOUNCE));
        assert_eq!(
            s.update("tfu", || true, later + Duration::from_millis(100)),
            Step::Wait(Duration::from_millis(200))
        );
        let due = later + DEBOUNCE;
        assert_eq!(s.update("tfu", || true, due), Step::Search("tfu".into()));
        assert_eq!(s.update("tfu", || true, due), Step::Idle);
    }

    #[test]
    fn logged_out_never_searches() {
        let t0 = Instant::now();
        let mut s = SearchSuggest::default();
        assert_eq!(s.update("tfue", || false, t0), Step::Idle);
        assert_eq!(s.update("tfue", || false, t0 + DEBOUNCE), Step::Idle);
    }

    #[test]
    fn stale_responses_are_kept_in_cache_but_not_shown() {
        let t0 = Instant::now();
        let mut s = SearchSuggest::default();
        s.update("tfu", || true, t0);
        assert_eq!(
            s.update("tfu", || true, t0 + DEBOUNCE),
            Step::Search("tfu".into())
        );
        s.update("tfue", || true, t0 + DEBOUNCE);
        assert!(!s.receive("tfu".into(), Ok(vec![suggestion("viejo")]), t0 + DEBOUNCE));
        assert!(s.shown.is_empty(), "la respuesta vieja no se muestra");
        assert!(s.receive("tfue".into(), Ok(vec![suggestion("tfue")]), t0 + DEBOUNCE));
        assert_eq!(logins(&s.shown), ["tfue"]);
        // Al volver a «tfu» sale lo recordado sin otra llamada.
        assert_eq!(s.update("tfu", || true, t0 + DEBOUNCE), Step::Idle);
        assert_eq!(logins(&s.shown), ["viejo"]);
    }

    #[test]
    fn cache_expires_after_two_minutes_and_keeps_twenty() {
        let t0 = Instant::now();
        let mut cache = SuggestCache::default();
        for i in 0..=CACHE_ENTRIES {
            cache.insert(format!("q{i}"), vec![suggestion("x")], t0);
        }
        assert!(cache.get("q0", t0).is_none(), "la más antigua sale");
        assert!(cache.get("q1", t0).is_some());
        assert!(cache.get("q1", t0 + CACHE_TTL).is_none(), "caducada");
    }

    #[test]
    fn errors_hide_the_list() {
        let t0 = Instant::now();
        let mut s = SearchSuggest::default();
        s.update("tfue", || true, t0);
        s.update("tfue", || true, t0 + DEBOUNCE);
        s.receive("tfue".into(), Ok(vec![suggestion("tfue")]), t0);
        s.update("tfuel", || true, t0);
        s.update("tfuel", || true, t0 + DEBOUNCE);
        s.receive("tfuel".into(), Err("500".into()), t0 + DEBOUNCE);
        assert!(!s.is_open());
    }

    #[test]
    fn arrows_move_the_marked_row_and_up_returns_to_the_text() {
        let mut s = SearchSuggest {
            shown: vec![suggestion("a"), suggestion("b")],
            ..Default::default()
        };
        assert!(s.picked().is_none());
        s.move_selection(1, 0);
        assert_eq!(s.picked().map(|p| p.login.as_str()), Some("a"));
        s.move_selection(5, 0);
        assert_eq!(s.picked().map(|p| p.login.as_str()), Some("b"));
        s.move_selection(0, 2);
        assert!(s.picked().is_none());
    }

    #[test]
    fn dismiss_hides_list_clears_selection_and_reopens_on_new_text() {
        let t0 = Instant::now();
        let mut s = SearchSuggest {
            query: "tfu".into(),
            shown: vec![suggestion("tfu"), suggestion("tfuel")],
            ..Default::default()
        };
        s.move_selection(1, 0);
        assert_eq!(s.picked().map(|p| p.login.as_str()), Some("tfu"));

        s.dismiss();
        assert!(!s.is_open());
        assert!(
            s.picked().is_none(),
            "con la lista cerrada no debe haber fila marcada"
        );

        s.update("tfue", || true, t0);
        assert!(s.is_open(), "al cambiar el texto debe reabrirse la lista");
    }

    #[test]
    fn changing_query_keeps_previous_list_without_selection_while_searching() {
        let t0 = Instant::now();
        let mut s = SearchSuggest::default();
        s.update("tfu", || true, t0);
        s.update("tfu", || true, t0 + DEBOUNCE);
        s.receive(
            "tfu".into(),
            Ok(vec![suggestion("tfu"), suggestion("tfuel")]),
            t0,
        );
        s.move_selection(1, 0);
        assert_eq!(s.picked().map(|p| p.login.as_str()), Some("tfu"));

        assert_eq!(s.update("tfue", || true, t0), Step::Wait(DEBOUNCE));
        assert!(s.is_open());
        assert_eq!(logins(&s.shown), ["tfu", "tfuel"]);
        assert!(s.picked().is_none());
    }

    #[test]
    fn exact_offline_match_ranks_before_live_partial_match() {
        let results = vec![result("tfuego", true), result("tfue", false)];
        let streams = [stream("tfuego", 5000)];
        let ranked = rank_suggestions(results, Some(&streams), "tfue");
        assert_eq!(logins(&ranked), ["tfue", "tfuego"]);
        assert!(ranked[0].live.is_none());
        assert!(ranked[1].live.is_some());
    }

    #[test]
    fn logout_and_short_query_clear_suggestions() {
        let t0 = Instant::now();
        let mut s = SearchSuggest::default();
        s.update("tfue", || true, t0);
        s.update("tfue", || true, t0 + DEBOUNCE);
        s.receive("tfue".into(), Ok(vec![suggestion("tfue")]), t0);
        assert!(s.is_open());

        assert_eq!(s.update("#a", || true, t0), Step::Idle);
        assert!(!s.is_open());

        s.update("tfue", || true, t0);
        assert!(
            s.is_open(),
            "vuelve desde la caché al recuperar 2+ caracteres"
        );
        assert_eq!(s.update("tfue", || false, t0), Step::Idle);
        assert!(!s.is_open(), "sin sesión se ocultan las sugerencias");
    }

    fn live(login: &str) -> Suggestion {
        Suggestion {
            live: Some(LiveInfo {
                category: "Fortnite".into(),
                viewers: Some(10),
            }),
            ..suggestion(login)
        }
    }

    #[test]
    fn click_watches_a_live_row_and_opens_the_page_of_an_offline_one() {
        let pick = row_pick(Row::Channel(&live("tfue")), false);
        assert_eq!(pick, SearchPick::Watch("tfue".into()));
        let pick = row_pick(Row::Channel(&suggestion("tfue")), false);
        assert_eq!(pick, SearchPick::Channel("tfue".into()));
    }

    #[test]
    fn right_click_adds_a_live_row_to_the_mosaic_and_warns_on_an_offline_one() {
        let pick = row_pick(Row::Channel(&live("tfue")), true);
        assert_eq!(pick, SearchPick::Mosaic("tfue".into()));
        let offline = Suggestion {
            name: "Tfue".into(),
            ..suggestion("tfue")
        };
        let pick = row_pick(Row::Channel(&offline), true);
        assert_eq!(
            pick,
            SearchPick::NotLive("Tfue".into()),
            "aviso con su nombre"
        );
    }

    #[test]
    fn signed_out_row_leads_to_settings_with_either_button() {
        assert_eq!(row_pick(Row::SignIn, false), SearchPick::SignIn);
        assert_eq!(row_pick(Row::SignIn, true), SearchPick::SignIn);
    }

    #[test]
    fn enter_picks_the_marked_row_or_searches_the_text() {
        let pick = enter_pick(Some(&live("tfue")), "tf");
        assert_eq!(pick, SearchPick::Watch("tfue".into()));
        let pick = enter_pick(Some(&suggestion("tfue")), "tf");
        assert_eq!(pick, SearchPick::Channel("tfue".into()));
        let pick = enter_pick(None, "twitch.tv/tfue");
        assert_eq!(pick, SearchPick::Search("twitch.tv/tfue".into()));
    }

    #[test]
    fn search_results_follow_the_same_rule() {
        assert_eq!(
            channel_pick("tfue", "Tfue", true, true),
            SearchPick::Mosaic("tfue".into())
        );
        assert_eq!(
            channel_pick("tfue", "Tfue", false, true),
            SearchPick::NotLive("Tfue".into())
        );
    }

    /// Un fotograma de la app entera a 1280×760 con `events`.
    fn frame(app: &mut App, time: f64, events: Vec<egui::Event>) {
        let ctx = app.bridge.ctx.clone();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 760.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
    }

    fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn signed_out_list_has_one_row_that_opens_settings_and_clears_the_field() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        let ctx = app.bridge.ctx.clone();
        let field = egui::Id::unique(FIELD_ID);
        let popup = field.with("suggest");
        app.search_input = "t".into();
        frame(&mut app, 0.0, Vec::new());
        ctx.memory_mut(|m| m.request_focus(field));
        frame(&mut app, 0.1, Vec::new());
        assert!(!app.sign_in_hint(), "con un carácter no hay lista");
        assert!(ctx.memory(|m| m.area_rect(popup)).is_none());

        app.search_input = "tf".into();
        frame(&mut app, 0.2, Vec::new());
        let list = ctx
            .memory(|m| m.area_rect(popup))
            .expect("lista bajo el campo");
        let edit = ctx.read_response(field).expect("campo").rect;
        assert!(
            list.top() >= edit.bottom(),
            "cuelga debajo: {list:?} {edit:?}"
        );
        assert!(list.height() < SIGN_IN_H + 20.0, "una sola fila: {list:?}");

        let row = list.center();
        frame(&mut app, 0.3, vec![egui::Event::PointerMoved(row)]);
        frame(&mut app, 0.4, vec![press(row, true)]);
        frame(&mut app, 0.5, vec![press(row, false)]);
        assert_eq!(app.page, Page::Settings);
        assert!(app.search_input.is_empty(), "el campo se vacía");
        assert!(!ctx.memory(|m| m.has_focus(field)), "y suelta el foco");
    }

    #[test]
    fn not_live_pick_warns_with_the_channel_name() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        app.apply_search_pick(SearchPick::NotLive("Tfue".into()));
        let last = app.notices.back().map(|(_, t)| t.as_str());
        assert_eq!(last, Some("Tfue no está en directo."));
        assert!(app.tiles.is_empty(), "no se abre ningún directo");
    }
}
