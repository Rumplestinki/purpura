//! Cuadrícula de categorías con buscador, y las listas que piden más al bajar (categorías y
//! directos de una categoría).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use super::paging::{self, Pager};
use super::widgets::{self, CardClick, CardData};
use super::{App, Event, Loadable, Page, browse, style, virtual_grid};
use crate::helix::{self, Paged};
use crate::images::{ImageCache, ImgKind};

/// Tiempo sin teclear antes de buscar.
const DEBOUNCE: Duration = Duration::from_millis(300);
/// Ancho del buscador de categorías.
const SEARCH_WIDTH: f32 = 320.0;

/// Qué hacer tras mirar el texto del buscador.
#[derive(Debug, PartialEq)]
enum Step {
    Idle,
    /// Volver a mirar dentro de este tiempo (retardo tras la última pulsación).
    Wait(Duration),
    Search {
        query: String,
        serial: u64,
    },
}

/// Estado del buscador de categorías.
#[derive(Default)]
struct CategorySearch {
    input: String,
    /// Texto del campo (sin espacios alrededor) la última vez que se miró.
    query: String,
    /// Cuándo buscar `query` si nadie vuelve a teclear.
    due: Option<Instant>,
    /// Falta la respuesta de `query` (aún sin pedir o en camino).
    waiting: bool,
    serial: u64,
    /// Lo último que llegó; sigue a la vista mientras se escribe otra cosa.
    results: Loadable<Vec<helix::Game>>,
    /// Número de la búsqueda que dio `results`: cada una empieza arriba del todo.
    results_serial: u64,
    pager: Pager,
}

impl CategorySearch {
    /// Si hay texto: se ven los resultados en lugar de las más vistas.
    fn active(&self) -> bool {
        !self.query.is_empty()
    }

    fn update(&mut self, now: Instant) -> Step {
        let query = self.input.trim();
        if query != self.query {
            self.query = query.to_string();
            self.serial = paging::next_serial();
            self.pager = Pager::default();
            self.waiting = self.active();
            self.due = self.waiting.then(|| now + DEBOUNCE);
            if !self.waiting {
                self.results = Loadable::Idle;
            }
        }
        match self.due {
            Some(due) if now >= due => {
                self.due = None;
                Step::Search {
                    query: self.query.clone(),
                    serial: self.serial,
                }
            }
            Some(due) => Step::Wait(due - now),
            None => Step::Idle,
        }
    }

    /// Llega la primera página de la búsqueda número `serial`.
    fn receive(&mut self, serial: u64, result: Result<Paged<helix::Game>, String>) {
        if serial != self.serial {
            return;
        }
        self.waiting = false;
        self.results_serial = serial;
        self.results = match result {
            Ok(page) => {
                self.pager = Pager::first(page.next);
                Loadable::Ready(page.items)
            }
            Err(e) => Loadable::Failed(e),
        };
    }

    /// Repite la búsqueda actual sin esperar.
    fn retry(&mut self, now: Instant) {
        if self.active() {
            self.serial = paging::next_serial();
            self.pager = Pager::default();
            self.waiting = true;
            self.due = Some(now);
        }
    }

    fn view(&self) -> View<'_> {
        match &self.results {
            Loadable::Ready(games) if !games.is_empty() => View::Games(games),
            _ if self.waiting => View::Loading,
            Loadable::Ready(_) => View::Empty(format!(
                "No hay categorías que coincidan con «{}».",
                self.query
            )),
            Loadable::Failed(e) => View::Failed(e),
            Loadable::Loading | Loadable::Idle => View::Loading,
        }
    }
}

/// Lo que enseña la cuadrícula.
#[derive(Debug)]
enum View<'a> {
    Loading,
    Games(&'a [helix::Game]),
    Empty(String),
    Failed(&'a str),
}

fn top_view(top: &Loadable<Vec<helix::Game>>) -> View<'_> {
    match top {
        Loadable::Ready(games) if games.is_empty() => {
            View::Empty("No hay categorías disponibles ahora mismo.".into())
        }
        Loadable::Ready(games) => View::Games(games),
        Loadable::Failed(e) => View::Failed(e),
        Loadable::Loading | Loadable::Idle => View::Loading,
    }
}

/// Buscador y paginación de las categorías y de sus directos.
#[derive(Default)]
pub(super) struct Categories {
    search: CategorySearch,
    /// Las más vistas; la lista en sí es `App::top_games`.
    top: Pager,
    /// Por clave de `App::streams`.
    streams: HashMap<String, Pager>,
}

impl Categories {
    /// Llegó (o se recargó) la primera página de las más vistas.
    pub(super) fn top_loaded(&mut self, cursor: Option<String>) {
        self.top = Pager::first(cursor);
    }

    /// Llegó (o se recargó) la primera página de los directos de `key`.
    pub(super) fn streams_loaded(&mut self, key: &str, cursor: Option<String>) {
        self.streams.insert(key.to_string(), Pager::first(cursor));
    }

    /// Olvida la paginación de las listas que ya no están en la caché.
    pub(super) fn retain_streams<V>(&mut self, cached: &HashMap<String, V>) {
        self.streams.retain(|key, _| cached.contains_key(key));
    }

    /// Repite la búsqueda escrita (botón «⟳»).
    pub(super) fn reload_search(&mut self) {
        self.search.retry(Instant::now());
    }
}

/// Respuestas de la API para las categorías.
pub enum CategoriesEvent {
    /// Primera página de una búsqueda.
    Search {
        serial: u64,
        result: Result<Paged<helix::Game>, String>,
    },
    MoreSearch {
        serial: u64,
        result: Result<Paged<helix::Game>, String>,
    },
    MoreTop {
        serial: u64,
        result: Result<Paged<helix::Game>, String>,
    },
    MoreStreams {
        key: String,
        serial: u64,
        result: Result<Paged<helix::Stream>, String>,
    },
}

/// Dibuja la cuadrícula; devuelve la categoría pulsada y el alto de fila.
fn game_grid(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    games: &[helix::Game],
) -> (Option<Page>, f32) {
    let mut go = None;
    let row_h = virtual_grid::grid(ui, 150.0, 12, games.len(), |ui, index, w| {
        let Some(i) = index else {
            widgets::box_art(ui, images, "", "Muestra", w);
            return;
        };
        let g = &games[i];
        let url = g.box_art(188, 250);
        if widgets::box_art(ui, images, &url, &g.name, w) {
            go = Some(Page::Category {
                id: g.id.clone(),
                name: g.name.clone(),
            });
        }
    });
    (go, row_h)
}

/// Rejilla de los directos de una categoría; devuelve el canal pulsado para verlo, el pedido
/// para el mosaico y el alto de fila.
fn category_cards(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    avatars: &HashMap<String, String>,
    streams: &[helix::Stream],
) -> (Option<String>, Option<String>, f32) {
    let mut open = None;
    let mut mosaic = None;
    let row_h = virtual_grid::grid(ui, 280.0, 6, streams.len(), |ui, index, w| {
        let Some(i) = index else {
            widgets::card(ui, images, w, &sample_card());
            return;
        };
        let s = &streams[i];
        match browse::stream_card_click(ui, images, avatars, s, w, false) {
            CardClick::Open => open = Some(s.user_login.clone()),
            CardClick::Secondary => mosaic = Some(s.user_login.clone()),
            CardClick::None => {}
        }
    });
    (open, mosaic, row_h)
}

/// Un directo con todos sus renglones: su alto es el de las filas de la rejilla.
fn sample_card() -> CardData<'static> {
    static TAGS: std::sync::LazyLock<[String; 1]> =
        std::sync::LazyLock::new(|| ["Muestra".to_string()]);
    CardData {
        thumb: "",
        kind: ImgKind::Thumbnail,
        title: "Muestra",
        line1: "Muestra",
        line2: "Muestra",
        badge: None,
        corner: None,
        live: false,
        avatar: Some(("", "M")),
        progress: None,
        favorite: false,
        tags: TAGS.as_slice(),
    }
}

impl App {
    /// Pestaña «Categorías» de Explorar: buscador y, debajo, la cuadrícula.
    pub(super) fn categories_tab(&mut self, ui: &mut egui::Ui) {
        widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
            widgets::search_field(
                ui,
                &mut self.categories.search.input,
                "🔍\u{FE0E}",
                "Buscar categorías",
                SEARCH_WIDTH,
            );
        });
        ui.add_space(10.0);
        match self.categories.search.update(Instant::now()) {
            Step::Idle => {}
            Step::Wait(wait) => ui.ctx().request_repaint_after(wait),
            Step::Search { query, serial } => self.load_category_search(query, serial),
        }

        let searching = self.categories.search.active();
        let salt = if searching {
            self.categories.search.results_serial
        } else {
            0
        };
        let mut row_h = 0.0;
        let mut go = None;
        let mut retry = false;
        let mut listed = false;
        let out = egui::ScrollArea::vertical()
            .id_salt(("categorias", salt))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    let categories = &self.categories;
                    let (view, pager) = if searching {
                        (categories.search.view(), &categories.search.pager)
                    } else {
                        (top_view(&self.top_games), &categories.top)
                    };
                    match view {
                        View::Games(games) => {
                            listed = true;
                            (go, row_h) = game_grid(ui, &mut self.images, games);
                            retry = paging::footer(ui, pager);
                        }
                        View::Empty(message) => {
                            ui.label(widgets::dim(message));
                        }
                        View::Failed(e) => {
                            ui.label(RichText::new(e).color(style::WARN));
                        }
                        View::Loading => widgets::loading(ui),
                    }
                });
            });
        if retry {
            let c = &mut self.categories;
            if searching {
                c.search.pager.retry();
            } else {
                c.top.retry();
            }
        }
        let near = paging::near_end(
            out.state.clamped_offset().y,
            out.inner_rect.height(),
            out.content_size.y,
            row_h,
        );
        if listed && near {
            if searching {
                self.load_more_search();
            } else {
                self.load_more_top_games();
            }
        }
        if let Some(page) = go {
            self.navigate(page);
        }
    }

    /// Directos de la categoría guardados en `key`, pidiendo más al llegar al final.
    pub(super) fn category_stream_list(
        &mut self,
        ui: &mut egui::Ui,
        game_id: &str,
        key: &str,
        empty_msg: Option<&str>,
    ) {
        let mut row_h = 0.0;
        let mut clicks = (None, None);
        let mut retry = false;
        let mut listed = false;
        // Cada categoría con su posición: la de otra lista, más abajo, pediría páginas sola.
        let out = egui::ScrollArea::vertical()
            .id_salt(("directos_categoria", game_id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| match self.streams.get(key) {
                    Some(Loadable::Ready(list)) => {
                        if list.is_empty()
                            && let Some(msg) = empty_msg
                        {
                            ui.label(widgets::dim(msg));
                        }
                        listed = !list.is_empty();
                        let (open, mosaic, height) =
                            category_cards(ui, &mut self.images, &self.avatars, list);
                        clicks = (open, mosaic);
                        row_h = height;
                        if let Some(pager) = self.categories.streams.get(key) {
                            retry = paging::footer(ui, pager);
                        }
                    }
                    Some(Loadable::Failed(e)) => {
                        ui.label(RichText::new(e).color(style::WARN));
                    }
                    _ => widgets::loading(ui),
                });
            });
        if retry && let Some(pager) = self.categories.streams.get_mut(key) {
            pager.retry();
        }
        let near = paging::near_end(
            out.state.clamped_offset().y,
            out.inner_rect.height(),
            out.content_size.y,
            row_h,
        );
        if listed && near {
            self.load_more_streams(game_id, key);
        }
        self.handle_stream_card_actions(clicks.0, clicks.1);
    }

    fn load_category_search(&mut self, query: String, serial: u64) {
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = h
                .search_categories(&query, None)
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Categories(CategoriesEvent::Search {
                serial,
                result,
            }));
        });
    }

    fn load_more_search(&mut self) {
        let Some((cursor, serial)) = self.categories.search.pager.request() else {
            return;
        };
        let query = self.categories.search.query.clone();
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = h
                .search_categories(&query, Some(&cursor))
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Categories(CategoriesEvent::MoreSearch {
                serial,
                result,
            }));
        });
        // Para que se vea ya el «Cargando más…».
        self.bridge.ctx.request_repaint();
    }

    fn load_more_top_games(&mut self) {
        let Some((cursor, serial)) = self.categories.top.request() else {
            return;
        };
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = h
                .top_games(Some(&cursor))
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Categories(CategoriesEvent::MoreTop {
                serial,
                result,
            }));
        });
        self.bridge.ctx.request_repaint();
    }

    fn load_more_streams(&mut self, game_id: &str, key: &str) {
        let Some((cursor, serial)) = self
            .categories
            .streams
            .get_mut(key)
            .and_then(Pager::request)
        else {
            return;
        };
        let language = self.cfg.explore_language.clone();
        let (game_id, key) = (game_id.to_string(), key.to_string());
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = h
                .category_streams(&game_id, language.as_deref(), Some(&cursor))
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Categories(CategoriesEvent::MoreStreams {
                key,
                serial,
                result,
            }));
        });
        self.bridge.ctx.request_repaint();
    }

    pub(super) fn handle_categories_event(&mut self, ev: CategoriesEvent) {
        match ev {
            CategoriesEvent::Search { serial, result } => {
                self.categories.search.receive(serial, result);
            }
            CategoriesEvent::MoreSearch { serial, result } => {
                let search = &mut self.categories.search;
                if let Loadable::Ready(list) = &mut search.results {
                    search.pager.receive(serial, result, list, |g| &g.id);
                }
            }
            CategoriesEvent::MoreTop { serial, result } => {
                if let Loadable::Ready(list) = &mut self.top_games {
                    self.categories.top.receive(serial, result, list, |g| &g.id);
                }
            }
            CategoriesEvent::MoreStreams {
                key,
                serial,
                result,
            } => {
                let (Some(Loadable::Ready(list)), Some(pager)) = (
                    self.streams.get_mut(&key),
                    self.categories.streams.get_mut(&key),
                ) else {
                    return;
                };
                if let Some(from) = pager.receive(serial, result, list, |s| &s.user_id) {
                    let ids = list[from..].iter().map(|s| s.user_id.clone()).collect();
                    self.request_avatars(ids);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: &str) -> helix::Game {
        helix::Game {
            id: id.into(),
            name: id.into(),
            box_art_url: String::new(),
        }
    }

    fn typed(search: &mut CategorySearch, text: &str, now: Instant) -> Step {
        search.input = text.into();
        search.update(now)
    }

    fn ready(games: Vec<helix::Game>) -> Result<Paged<helix::Game>, String> {
        Ok(Paged::last(games))
    }

    #[test]
    fn searches_once_300_ms_after_the_last_key() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut s = CategorySearch::default();
        assert_eq!(typed(&mut s, "ch", t0), Step::Wait(ms(300)));
        assert_eq!(typed(&mut s, "che", t0 + ms(200)), Step::Wait(ms(300)));
        assert_eq!(s.update(t0 + ms(400)), Step::Wait(ms(100)));
        assert!(matches!(
            s.update(t0 + ms(500)),
            Step::Search { query, .. } if query == "che"
        ));
        assert_eq!(s.update(t0 + ms(900)), Step::Idle);
    }

    #[test]
    fn an_empty_field_goes_back_to_the_top_categories() {
        let t0 = Instant::now();
        let mut s = CategorySearch::default();
        typed(&mut s, "che", t0);
        assert!(s.active());
        assert_eq!(typed(&mut s, "   ", t0), Step::Idle);
        assert!(!s.active());
    }

    #[test]
    fn late_results_are_ignored_and_the_previous_ones_stay_while_typing() {
        let t0 = Instant::now();
        let mut s = CategorySearch::default();
        typed(&mut s, "ch", t0);
        let old = s.serial;
        typed(&mut s, "che", t0);
        s.receive(old, ready(vec![game("viejo")]));
        assert!(matches!(s.view(), View::Loading));

        s.receive(s.serial, ready(vec![game("chess")]));
        assert!(matches!(s.view(), View::Games(g) if g[0].id == "chess"));
        typed(&mut s, "ches", t0);
        assert!(matches!(s.view(), View::Games(_)), "sin parpadeo");
    }

    #[test]
    fn a_stream_card_fits_in_its_row() {
        let ctx = egui::Context::default();
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mut images = ImageCache::new(reqwest::Client::new(), rt.handle().clone(), ctx.clone());
        let stream = helix::Stream {
            user_id: "1".into(),
            user_login: "canal".into(),
            user_name: "Canal 日本語 🎮".into(),
            game_id: "2".into(),
            game_name: "Just Chatting".into(),
            title: "Un título muy largo 🔴 配信中 que no cabe en una sola línea de la tarjeta"
                .into(),
            viewer_count: 1234,
            started_at: String::new(),
            thumbnail_url: String::new(),
            tags: vec!["Español".into(), "日本語".into(), "DropsEnabled".into()],
        };
        let avatars = HashMap::new();
        let list = [stream];
        let mut heights = (0.0, 0.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let card = ui.scope(|ui| {
                let (_, width) = widgets::grid_geometry(ui.available_width(), 280.0, 6);
                browse::stream_card_click(ui, &mut images, &avatars, &list[0], width, false);
            });
            let (_, _, row) = category_cards(ui, &mut images, &avatars, &list);
            heights = (card.response.rect.height(), row);
        });
        out.textures_delta.clear();
        let (card, row) = heights;
        assert!(card <= row, "tarjeta {card}, fila {row}");
        assert!(
            row - card < 40.0,
            "demasiado hueco: tarjeta {card}, fila {row}"
        );
    }

    #[test]
    fn no_results_says_so_with_the_text_searched() {
        let t0 = Instant::now();
        let mut s = CategorySearch::default();
        typed(&mut s, "zzz", t0);
        s.receive(s.serial, ready(Vec::new()));
        assert!(matches!(s.view(), View::Empty(m) if m.contains("«zzz»")));
        // Escribiendo otra cosa ya no vale el «sin resultados» de antes.
        typed(&mut s, "zzzz", t0);
        assert!(matches!(s.view(), View::Loading));
    }
}
