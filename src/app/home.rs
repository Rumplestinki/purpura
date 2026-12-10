//! Página de Inicio y recomendados compartidos.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use super::widgets::{self, CardClick};
use super::{App, Event, ExploreTab, Loadable, Page, browse, feeds, session, style};
use crate::helix;
use crate::images::ImageCache;

/// Máximo de tarjetas por sección en Inicio (tanto en directos como en categorías).
pub(super) const MAX_SECTION_CARDS: usize = 16;
/// Directos solicitados por cada categoría para construir las recomendaciones.
const RECOMMENDED_PER_CATEGORY: usize = 20;
/// Número máximo de categorías seguidas en directo que alimentan las recomendaciones.
const TOP_CATEGORY_LIMIT: usize = 3;
/// Espera mínima tras un fallo en recomendados antes de reintentarlo automáticamente.
const RECOMMENDED_RETRY_COOLDOWN: Duration = Duration::from_secs(2 * 60);

/// Clave de caché para recomendaciones, determinada por las categorías elegidas y el idioma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoKey {
    categories: Vec<String>,
    language: Option<String>,
}

impl RecoKey {
    fn new(categories: Vec<String>, language: Option<&str>) -> Self {
        let language = language
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string);
        Self {
            categories,
            language,
        }
    }
}

/// Estado persistente de la página de Inicio y de los recomendados compartidos.
#[derive(Default)]
pub(super) struct HomeState {
    pub recommended: Loadable<Vec<helix::Stream>>,
    pub recommended_key: Option<RecoKey>,
    pub recommended_at: Option<Instant>,
    pub recommended_failed_at: Option<Instant>,
    pub recommended_inflight: Option<(u64, RecoKey)>,
    next_req_id: u64,
    pub featured_expanded: bool,
    pub recommended_expanded: bool,
    pub categories_expanded: bool,
    pub top_games_at: Option<Instant>,
    pub top_games_refreshing: bool,
}

impl HomeState {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn recommended_streams(&self) -> Option<&[helix::Stream]> {
        match &self.recommended {
            Loadable::Ready(list) => Some(list.as_slice()),
            _ => None,
        }
    }

    /// Elimina de los recomendados en caché cualquier canal que ya aparezca entre los seguidos.
    pub fn purge_followed_recommendations(
        &mut self,
        followed: &[helix::FollowedChannel],
        followed_live: &[helix::Stream],
    ) {
        if let Loadable::Ready(list) = &mut self.recommended {
            let followed_ids = collect_followed_ids(followed, followed_live);
            list.retain(|s| !followed_ids.contains(&s.user_id));
        }
    }

    fn next_request_id(&mut self) -> u64 {
        self.next_req_id = self.next_req_id.wrapping_add(1);
        self.next_req_id
    }
}

/// Mensajes en segundo plano específicos de Inicio y recomendaciones.
pub enum HomeEvent {
    Recommendations {
        req_id: u64,
        session_epoch: u64,
        user_id: String,
        key: RecoKey,
        result: Result<Vec<helix::Stream>, String>,
    },
}

/// Elige las 3 categorías más repetidas entre `followed_live`, ignorando `game_id` vacío
/// y desempatando por espectadores acumulados (descendente) y `game_id` (ascendente).
pub(super) fn top_followed_categories(followed_live: &[helix::Stream]) -> Vec<String> {
    let mut stats: HashMap<&str, (usize, u64)> = HashMap::new();
    for s in followed_live {
        let gid = s.game_id.trim();
        if gid.is_empty() {
            continue;
        }
        let entry = stats.entry(gid).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(s.viewer_count);
    }
    let mut ranked: Vec<(&str, usize, u64)> = stats
        .into_iter()
        .map(|(gid, (count, viewers))| (gid, count, viewers))
        .collect();
    ranked.sort_by_key(|(gid, count, viewers)| (Reverse(*count), Reverse(*viewers), *gid));
    ranked
        .into_iter()
        .take(TOP_CATEGORY_LIMIT)
        .map(|(gid, _, _)| gid.to_string())
        .collect()
}

pub(super) fn collect_followed_ids(
    followed: &[helix::FollowedChannel],
    followed_live: &[helix::Stream],
) -> HashSet<String> {
    let mut ids = HashSet::with_capacity(followed.len() + followed_live.len());
    for c in followed {
        ids.insert(c.broadcaster_id.clone());
    }
    for s in followed_live {
        ids.insert(s.user_id.clone());
    }
    ids
}

/// Intercala por turnos (round-robin) las listas de directos, descarta canales ya seguidos,
/// deduplica por `user_id` y recorta a `max`.
fn interleave_recommendations(
    lists: Vec<Vec<helix::Stream>>,
    followed_ids: &HashSet<String>,
    max: usize,
) -> Vec<helix::Stream> {
    let max_len = lists.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = Vec::with_capacity(max);
    let mut seen = HashSet::new();
    for idx in 0..max_len {
        for list in &lists {
            let Some(stream) = list.get(idx) else {
                continue;
            };
            if followed_ids.contains(&stream.user_id) || !seen.insert(stream.user_id.clone()) {
                continue;
            }
            out.push(stream.clone());
            if out.len() >= max {
                return out;
            }
        }
    }
    out
}

async fn fetch_category_streams(
    helix: &helix::Helix,
    categories: &[String],
    lang: Option<&str>,
) -> Result<Vec<Vec<helix::Stream>>, String> {
    let results = match categories {
        [c0] => vec![
            helix
                .top_streams_with_limit(Some(c0), lang, RECOMMENDED_PER_CATEGORY)
                .await,
        ],
        [c0, c1] => {
            let (r0, r1) = tokio::join!(
                helix.top_streams_with_limit(Some(c0), lang, RECOMMENDED_PER_CATEGORY),
                helix.top_streams_with_limit(Some(c1), lang, RECOMMENDED_PER_CATEGORY),
            );
            vec![r0, r1]
        }
        [c0, c1, c2, ..] => {
            let (r0, r1, r2) = tokio::join!(
                helix.top_streams_with_limit(Some(c0), lang, RECOMMENDED_PER_CATEGORY),
                helix.top_streams_with_limit(Some(c1), lang, RECOMMENDED_PER_CATEGORY),
                helix.top_streams_with_limit(Some(c2), lang, RECOMMENDED_PER_CATEGORY),
            );
            vec![r0, r1, r2]
        }
        [] => return Ok(Vec::new()),
    };
    let mut lists = Vec::with_capacity(results.len());
    let mut first_err = None;
    for res in results {
        match res {
            Ok(list) => lists.push(list),
            Err(e) => {
                let msg = format!("{e:#}");
                log::warn!("recomendados por categoría: {msg}");
                if first_err.is_none() {
                    first_err = Some(msg);
                }
            }
        }
    }
    if lists.is_empty()
        && let Some(err) = first_err
    {
        return Err(err);
    }
    Ok(lists)
}

pub(super) fn section_header(
    ui: &mut egui::Ui,
    title: &str,
    refresh_tip: Option<&str>,
    show_explore_link: bool,
) -> (bool, bool) {
    let mut refresh = false;
    let mut explore = false;
    ui.horizontal(|ui| {
        ui.label(widgets::heading(title, 20.0));
        if let Some(tip) = refresh_tip
            && ui
                .add(widgets::ghost_button("⟳", 14.0))
                .on_hover_text(tip)
                .clicked()
        {
            refresh = true;
        }
        if show_explore_link {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Ver todo en Explorar")
                                .size(13.0)
                                .family(style::bold())
                                .color(style::accent_soft()),
                        )
                        .frame_when_inactive(false),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    explore = true;
                }
            });
        }
    });
    ui.add_space(6.0);
    (refresh, explore)
}

pub(super) fn retry_error(ui: &mut egui::Ui, message: &str) -> bool {
    ui.label(RichText::new(message).color(style::WARN));
    ui.add_space(4.0);
    ui.button("Reintentar").clicked()
}

pub(super) enum StreamSectionAction {
    None,
    Retry,
    Open(String),
    Mosaic(String),
}

fn box_art_url(game: &helix::Game) -> String {
    if game.box_art_url.is_empty() || game.box_art_url.contains("404_processing") {
        String::new()
    } else {
        game.box_art(188, 250)
    }
}

impl App {
    pub(super) fn ensure_home_recommendations_loaded(&mut self, now: Instant) {
        self.load_home_recommendations(now, false);
    }

    pub(super) fn reload_home_recommendations(&mut self) {
        self.load_home_recommendations(Instant::now(), true);
    }

    fn load_home_recommendations(&mut self, now: Instant, force: bool) {
        let Some(session) = self.session() else {
            return;
        };
        let categories = top_followed_categories(&self.followed_live);
        if categories.is_empty() {
            return;
        }
        let key = RecoKey::new(categories.clone(), self.cfg.explore_language.as_deref());
        if self
            .home
            .recommended_inflight
            .as_ref()
            .is_some_and(|(_, k)| k == &key)
        {
            return;
        }
        let same_key = self.home.recommended_key.as_ref() == Some(&key);
        if !force && same_key {
            if self
                .home
                .recommended_failed_at
                .is_some_and(|at| now.saturating_duration_since(at) < RECOMMENDED_RETRY_COOLDOWN)
            {
                return;
            }
            match &self.home.recommended {
                Loadable::Loading => return,
                Loadable::Ready(_)
                    if self.home.recommended_at.is_some_and(|at| {
                        now.saturating_duration_since(at) < feeds::PAGE_DATA_TTL
                    }) =>
                {
                    return;
                }
                Loadable::Ready(_) | Loadable::Failed(_) | Loadable::Idle => {}
            }
        }
        if !same_key || !matches!(self.home.recommended, Loadable::Ready(_)) {
            self.home.recommended = Loadable::Loading;
        }
        self.home.recommended_failed_at = None;
        let req_id = self.home.next_request_id();
        self.home.recommended_inflight = Some((req_id, key.clone()));
        self.home.recommended_key = Some(key.clone());

        let session_epoch = self.session_epoch;
        let user_id = session.user_id;
        let followed_ids = collect_followed_ids(&self.followed, &self.followed_live);
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = fetch_category_streams(&h, &categories, key.language.as_deref())
                .await
                .map(|lists| interleave_recommendations(lists, &followed_ids, MAX_SECTION_CARDS));
            b.send(Event::Home(HomeEvent::Recommendations {
                req_id,
                session_epoch,
                user_id,
                key,
                result,
            }));
        });
    }

    pub(super) fn handle_home_event(&mut self, ev: HomeEvent) {
        match ev {
            HomeEvent::Recommendations {
                req_id,
                session_epoch,
                user_id,
                key,
                result,
            } => {
                let current_user = self.session().map(|s| s.user_id);
                if !session::followed_matches_session(
                    session_epoch,
                    self.session_epoch,
                    &user_id,
                    current_user.as_deref(),
                ) {
                    log::debug!(
                        "respuesta tardía de recomendados descartada (época {session_epoch} != {})",
                        self.session_epoch
                    );
                    return;
                }
                if !self
                    .home
                    .recommended_inflight
                    .as_ref()
                    .is_some_and(|(id, _)| *id == req_id)
                {
                    return;
                }
                self.home.recommended_inflight = None;
                match result {
                    Ok(mut list) => {
                        let followed_ids =
                            collect_followed_ids(&self.followed, &self.followed_live);
                        list.retain(|s| !followed_ids.contains(&s.user_id));
                        list.truncate(MAX_SECTION_CARDS);
                        self.request_avatars(list.iter().map(|s| s.user_id.clone()).collect());
                        self.home.recommended = Loadable::Ready(list);
                        self.home.recommended_key = Some(key);
                        self.home.recommended_at = Some(Instant::now());
                        self.home.recommended_failed_at = None;
                    }
                    Err(e) => {
                        self.home.recommended_failed_at = Some(Instant::now());
                        if self.home.recommended_key.as_ref() == Some(&key)
                            && matches!(self.home.recommended, Loadable::Ready(_))
                        {
                            log::warn!("refresco de recomendados falló: {e}");
                        } else {
                            self.home.recommended = Loadable::Failed(e);
                            self.home.recommended_key = Some(key);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn page_home(&mut self, ui: &mut egui::Ui) {
        if !self.logged_in() {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                        self.guest_hero(ui);
                        self.continue_watching(ui);
                    });
                });
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    self.home_featured_section(ui);
                    self.home_recommended_section(ui);
                    self.continue_watching(ui);
                    self.home_categories_section(ui);
                });
            });
    }

    fn home_featured_section(&mut self, ui: &mut egui::Ui) {
        let (refresh, explore) = section_header(ui, "Destacados", Some("Actualizar"), true);
        let key = feeds::streams_cache_key(None, self.cfg.explore_language.as_deref());
        if refresh {
            let lang = self.cfg.explore_language.clone();
            self.load_streams(key.clone(), None, lang);
        }
        if explore {
            self.explore_tab = ExploreTab::Streams;
            self.navigate(Page::Explore);
            return;
        }
        let empty_msg = if self.cfg.explore_language.is_some() {
            "No hay directos en este idioma ahora mismo."
        } else {
            "No hay directos disponibles ahora mismo."
        };
        let action = draw_stream_section(
            ui,
            &mut self.images,
            &self.avatars,
            self.streams.get(&key),
            &mut self.home.featured_expanded,
            empty_msg,
        );
        self.apply_stream_section_action(action, |app| {
            let lang = app.cfg.explore_language.clone();
            app.load_streams(key, None, lang);
        });
        ui.add_space(18.0);
    }

    fn home_recommended_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.followed_polled.is_none()
            || (self.followed_live_ver == 0 && self.followed_error.is_none());
        if waiting_followed {
            section_header(ui, "Canales en directo que podrían gustarte", None, false);
            widgets::loading(ui);
            ui.add_space(18.0);
            return;
        }
        if top_followed_categories(&self.followed_live).is_empty() {
            return;
        }
        let (refresh, _) = section_header(
            ui,
            "Canales en directo que podrían gustarte",
            Some("Actualizar recomendaciones"),
            false,
        );
        if refresh {
            self.reload_home_recommendations();
        }
        let action = draw_stream_section(
            ui,
            &mut self.images,
            &self.avatars,
            Some(&self.home.recommended),
            &mut self.home.recommended_expanded,
            "No encontramos directos nuevos en tus categorías ahora mismo.",
        );
        self.apply_stream_section_action(action, |app| app.reload_home_recommendations());
        ui.add_space(18.0);
    }

    pub(super) fn apply_stream_section_action(
        &mut self,
        action: StreamSectionAction,
        on_retry: impl FnOnce(&mut Self),
    ) {
        match action {
            StreamSectionAction::None => {}
            StreamSectionAction::Retry => on_retry(self),
            StreamSectionAction::Open(login) => self.open_live(None, &login),
            StreamSectionAction::Mosaic(login) => {
                self.add_to_mosaic(&login);
                self.notice(format!("{login} añadido al mosaico"));
            }
        }
    }

    fn home_categories_section(&mut self, ui: &mut egui::Ui) {
        ui.add_space(14.0);
        let (refresh, explore) = section_header(
            ui,
            "Categorías populares",
            Some("Actualizar categorías"),
            true,
        );
        if refresh {
            self.load_top_games();
        }
        if explore {
            self.explore_tab = ExploreTab::Categories;
            self.navigate(Page::Explore);
            return;
        }
        let mut go = None;
        let mut reload = false;
        match &self.top_games {
            Loadable::Ready(games) if games.is_empty() => {
                ui.label(widgets::dim("No hay categorías disponibles ahora mismo."));
            }
            Loadable::Ready(games) => {
                widgets::expandable_grid(
                    ui,
                    150.0,
                    12,
                    games.len(),
                    MAX_SECTION_CARDS,
                    &mut self.home.categories_expanded,
                    |ui, i, w| {
                        let g = &games[i];
                        let url = box_art_url(g);
                        if widgets::box_art(ui, &mut self.images, &url, &g.name, w) {
                            go = Some(Page::Category {
                                id: g.id.clone(),
                                name: g.name.clone(),
                            });
                        }
                    },
                );
            }
            Loadable::Failed(e) => {
                reload = retry_error(ui, e);
            }
            Loadable::Loading | Loadable::Idle => widgets::loading(ui),
        }
        if let Some(p) = go {
            self.navigate(p);
        } else if reload {
            self.load_top_games();
        }
    }
}

pub(super) fn draw_stream_section(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    avatars: &HashMap<String, String>,
    state: Option<&Loadable<Vec<helix::Stream>>>,
    expanded: &mut bool,
    empty_msg: &str,
) -> StreamSectionAction {
    match state {
        Some(Loadable::Ready(list)) => {
            draw_stream_by_index(ui, images, avatars, list.len(), expanded, empty_msg, |i| {
                &list[i]
            })
        }
        Some(Loadable::Failed(e)) => {
            if retry_error(ui, e) {
                StreamSectionAction::Retry
            } else {
                StreamSectionAction::None
            }
        }
        Some(Loadable::Loading | Loadable::Idle) | None => {
            widgets::loading(ui);
            StreamSectionAction::None
        }
    }
}

pub(super) fn draw_stream_by_index<'a>(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    avatars: &HashMap<String, String>,
    count: usize,
    expanded: &mut bool,
    empty_msg: &str,
    get: impl Fn(usize) -> &'a helix::Stream,
) -> StreamSectionAction {
    if count == 0 {
        ui.label(widgets::dim(empty_msg));
        return StreamSectionAction::None;
    }
    let mut open = None;
    let mut mosaic = None;
    widgets::expandable_grid(
        ui,
        280.0,
        6,
        count,
        MAX_SECTION_CARDS,
        expanded,
        |ui, i, w| {
            let s = get(i);
            match browse::stream_card_click(ui, images, avatars, s, w, false) {
                CardClick::Open => open = Some(s.user_login.clone()),
                CardClick::Secondary => mosaic = Some(s.user_login.clone()),
                CardClick::None => {}
            }
        },
    );
    if let Some(c) = open {
        StreamSectionAction::Open(c)
    } else if let Some(c) = mosaic {
        StreamSectionAction::Mosaic(c)
    } else {
        StreamSectionAction::None
    }
}
