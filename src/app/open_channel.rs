//! Campo «Abrir canal» de la barra lateral y del globo de la barra reducida, con sugerencias
//! de canales al escribir (las más populares primero) para no abrir uno que no era.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui::{self, Sense};

use super::{App, Event, sidebar, style, widgets};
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

/// Estado de las sugerencias del campo «Abrir canal».
#[derive(Default)]
pub(super) struct OpenSuggest {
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

impl OpenSuggest {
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

/// Lo que devuelve el campo en cada fotograma.
pub(super) struct OpenField {
    pub response: egui::Response,
    /// Canal elegido con Enter o con un clic en una fila.
    pub chosen: Option<String>,
}

impl App {
    /// Campo «Abrir canal» de `width` de ancho con la lista de sugerencias (de `list_width`)
    /// colgando debajo, por encima del resto.
    pub(super) fn open_channel_field(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        list_width: f32,
    ) -> OpenField {
        let id = ui.make_persistent_id("open_channel");
        let popup_id = id.with("suggest");
        let open = self.open_suggest.is_open() && ui.memory(|m| m.has_focus(id));
        if open {
            self.suggest_keys(ui);
        }
        let (response, frame) = keep_focus_over(ui, popup_id, open, |ui| {
            widgets::search_field_with(
                ui,
                &mut self.open_input,
                "#",
                "nombre o enlace",
                width,
                id,
                open,
            )
        });
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let mut chosen = enter.then(|| self.open_channel_target());
        if response.gained_focus()
            || (!response.has_focus()
                && !response.lost_focus()
                && !ui.input(|i| i.pointer.primary_down() || i.pointer.any_click()))
        {
            self.open_suggest.clear_selection();
        }
        self.refresh_open_suggest(ui.ctx());
        if self.open_suggest.is_open() && response.has_focus() {
            let anchor =
                egui::Rect::from_min_size(frame.min, egui::vec2(list_width, frame.height()));
            chosen = self.draw_suggestions(ui, popup_id, anchor).or(chosen);
        }
        OpenField { response, chosen }
    }

    /// Canal al que van ▶, ⊞ y Enter: la fila marcada o, si no hay, el texto escrito.
    pub(super) fn open_channel_target(&self) -> String {
        self.open_suggest
            .picked()
            .map_or_else(|| self.open_input.clone(), |s| s.login.clone())
    }

    /// Vacía el campo y cierra la lista (tras abrir un canal).
    pub(super) fn clear_open_input(&mut self) {
        self.open_input.clear();
        self.open_suggest.reset();
    }

    /// Bajo el campo, sin sesión y con algo escrito: por qué no salen sugerencias.
    pub(super) fn open_channel_hint(&self, ui: &mut egui::Ui) {
        let typed = clean_query(&self.open_input).chars().count() >= MIN_QUERY_CHARS;
        if typed && !self.logged_in() {
            ui.label(widgets::dim("Inicia sesión para ver sugerencias").size(11.5));
        }
    }

    pub(super) fn handle_open_suggestions(
        &mut self,
        query: String,
        result: Result<Vec<Suggestion>, String>,
    ) {
        self.open_suggest.receive(query, result, Instant::now());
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
        self.open_suggest.move_selection(down, up);
        if escape {
            self.open_suggest.dismiss();
        }
    }

    fn refresh_open_suggest(&mut self, ctx: &egui::Context) {
        let store = &self.store;
        let step =
            self.open_suggest
                .update(&self.open_input, || store.get().is_some(), Instant::now());
        match step {
            Step::Idle => {}
            Step::Wait(delay) => ctx.request_repaint_after(delay),
            Step::Search(query) => {
                let (b, h) = (self.bridge.clone(), self.helix.clone());
                self.bridge.spawn(async move {
                    let result = fetch_suggestions(&h, &query)
                        .await
                        .map_err(|e| format!("{e:#}"));
                    b.send(Event::OpenSuggestions { query, result });
                });
            }
        }
    }

    /// Lista de sugerencias bajo `anchor`. Devuelve el canal de la fila pulsada.
    fn draw_suggestions(
        &mut self,
        ui: &egui::Ui,
        popup_id: egui::Id,
        anchor: egui::Rect,
    ) -> Option<String> {
        let layer = egui::LayerId::new(egui::Order::Foreground, popup_id);
        if ui.layer_id().order == layer.order {
            // Dentro del globo (otro menú): siempre por encima de él.
            ui.ctx().set_sublayer(ui.layer_id(), layer);
        }
        let (items, selected) = (&self.open_suggest.shown, self.open_suggest.selected);
        let images = &mut self.images;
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
            .show(|ui| suggestion_rows(ui, images, items, selected, anchor.width() - 8.0))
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
) -> Option<String> {
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut picked = None;
    for (i, s) in items.iter().enumerate() {
        if suggestion_row(ui, images, s, selected == Some(i), width).clicked() {
            picked = Some(s.login.clone());
        }
    }
    picked
}

/// Fila: avatar, nombre en negrita y debajo «● En directo · categoría · espectadores» o
/// «Desconectado».
fn suggestion_row(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    s: &Suggestion,
    selected: bool,
    width: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, ROW_H), Sense::click());
    let fill = if selected {
        style::accent_dim().gamma_multiply(0.6)
    } else if resp.hovered() {
        style::hover()
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, style::R_CONTROL, fill);
    let av = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 6.0 + AVATAR / 2.0, rect.center().y),
        egui::vec2(AVATAR, AVATAR),
    );
    widgets::paint_avatar(ui, images, av, &s.avatar, &s.name);
    let x = av.right() + 8.0;
    let text_w = (rect.right() - 6.0 - x).max(10.0);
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
    resp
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
        let mut s = OpenSuggest::default();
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
        let mut s = OpenSuggest::default();
        assert_eq!(s.update("tfue", || false, t0), Step::Idle);
        assert_eq!(s.update("tfue", || false, t0 + DEBOUNCE), Step::Idle);
    }

    #[test]
    fn stale_responses_are_kept_in_cache_but_not_shown() {
        let t0 = Instant::now();
        let mut s = OpenSuggest::default();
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
        let mut s = OpenSuggest::default();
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
        let mut s = OpenSuggest {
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
        let mut s = OpenSuggest {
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
        let mut s = OpenSuggest::default();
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
        let mut s = OpenSuggest::default();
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
}
