//! Secciones adicionales de «Siguiendo»: vídeos recientes, recomendaciones y próximos directos.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, NaiveDate, Timelike, Utc};
use eframe::egui::{self, RichText};

use super::widgets::{self, CardClick, CardData};
use super::{App, Event, Loadable, Page, feeds, home, session, style};
use crate::helix;
use crate::images::ImgKind;

/// Máximo de canales seguidos consultados para vídeos recientes y horarios.
const MAX_CHOSEN_CHANNELS: usize = 12;
/// Peticiones lanzadas en paralelo por cada lote hacia Helix.
const BATCH_SIZE: usize = 4;
/// Margen mínimo de `Ratelimit-Remaining` antes de detener un lote para no agotar la cuota.
const RATE_LIMIT_FLOOR: u32 = 50;
/// Vigencia en caché de «Vídeos recientes» (15 minutos).
const VIDEOS_TTL: Duration = Duration::from_secs(15 * 60);
/// Vigencia en caché de «Próximos directos» (30 minutos).
const SCHEDULE_TTL: Duration = Duration::from_secs(30 * 60);
/// Espera mínima tras fallar un refresco automático en segundo plano.
const RETRY_COOLDOWN: Duration = Duration::from_secs(2 * 60);
/// Vídeos pedidos por cada canal elegido.
const VIDEOS_PER_CHANNEL: usize = 3;
/// Segmentos de horario pedidos por cada canal elegido.
const SCHEDULE_PER_CHANNEL: usize = 3;
/// Máximo de vídeos mostrados en «Vídeos recientes».
const MAX_RECENT_VIDEOS: usize = 16;
/// Máximo de filas mostradas en «Próximos directos».
const MAX_SCHEDULE_ROWS: usize = 10;
/// Horizonte máximo de los próximos directos mostrados (7 días).
const SCHEDULE_HORIZON_DAYS: i64 = 7;

const WEEKDAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
];

/// Canal seleccionado para consultar sus vídeos y horario.
#[derive(Debug, Clone)]
struct ChosenChannel {
    id: String,
    login: String,
    display_name: String,
}

/// Directo programado futuro listo para mostrarse en «Próximos directos».
#[derive(Debug, Clone)]
pub struct UpcomingBroadcast {
    pub broadcaster_id: String,
    pub login: String,
    pub display_name: String,
    pub title: String,
    pub category: String,
    pub start: DateTime<Utc>,
}

/// Caché de identificadores seguidos para filtrar «Directos populares en tu idioma» sin reasignar por fotograma.
#[derive(Default)]
struct FollowedIdsCache {
    followed_ver: u64,
    live_ver: u64,
    initialized: bool,
    ids: HashSet<String>,
}

impl FollowedIdsCache {
    fn ids(
        &mut self,
        followed_ver: u64,
        live_ver: u64,
        followed: &[helix::FollowedChannel],
        followed_live: &[helix::Stream],
    ) -> &HashSet<String> {
        if !self.initialized || self.followed_ver != followed_ver || self.live_ver != live_ver {
            self.ids = home::collect_followed_ids(followed, followed_live);
            self.followed_ver = followed_ver;
            self.live_ver = live_ver;
            self.initialized = true;
        }
        &self.ids
    }
}

/// Estado persistente de las secciones ampliadas de «Siguiendo».
#[derive(Default)]
pub(super) struct FollowingExtra {
    pub videos: Loadable<Vec<helix::Video>>,
    videos_at: Option<Instant>,
    videos_failed_at: Option<Instant>,
    videos_inflight: Option<u64>,
    pub videos_expanded: bool,
    pub videos_visible: bool,

    pub recommended_expanded: bool,
    pub recommended_visible: bool,

    pub schedule: Loadable<Vec<UpcomingBroadcast>>,
    schedule_at: Option<Instant>,
    schedule_failed_at: Option<Instant>,
    schedule_inflight: Option<u64>,
    pub schedule_visible: bool,

    next_req_id: u64,
    followed_ids_cache: FollowedIdsCache,
}

impl FollowingExtra {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn protect_schedule_avatars(&self, protected: &mut HashSet<String>) {
        if let Loadable::Ready(items) = &self.schedule {
            for item in items {
                protected.insert(item.broadcaster_id.clone());
                protected.insert(item.login.to_lowercase());
            }
        }
    }

    fn next_request_id(&mut self) -> u64 {
        self.next_req_id = self.next_req_id.wrapping_add(1);
        self.next_req_id
    }
}

/// Mensajes en segundo plano de las secciones ampliadas de «Siguiendo».
pub enum FollowingExtraEvent {
    Videos {
        req_id: u64,
        session_epoch: u64,
        user_id: String,
        result: Result<Vec<helix::Video>, String>,
    },
    Schedule {
        req_id: u64,
        session_epoch: u64,
        user_id: String,
        result: Result<Vec<UpcomingBroadcast>, String>,
    },
}

fn push_chosen(
    chosen: &mut Vec<ChosenChannel>,
    seen: &mut HashSet<String>,
    id: &str,
    login: &str,
    display_name: &str,
) {
    if chosen.len() < MAX_CHOSEN_CHANNELS && seen.insert(id.to_string()) {
        chosen.push(ChosenChannel {
            id: id.to_string(),
            login: login.to_string(),
            display_name: if display_name.is_empty() {
                login.to_string()
            } else {
                display_name.to_string()
            },
        });
    }
}

/// Elige hasta 12 canales seguidos sin repetir `broadcaster_id` por prioridad:
/// favoritos en seguidos, en directo, recientes en seguidos y primeros de `followed`.
fn pick_chosen_channels(
    followed: &[helix::FollowedChannel],
    followed_live: &[helix::Stream],
    favorites: &[String],
    recent: &[String],
) -> Vec<ChosenChannel> {
    let mut chosen = Vec::with_capacity(MAX_CHOSEN_CHANNELS);
    let mut seen = HashSet::with_capacity(MAX_CHOSEN_CHANNELS);

    for fav in favorites {
        if chosen.len() >= MAX_CHOSEN_CHANNELS {
            return chosen;
        }
        if let Some(c) = followed
            .iter()
            .find(|c| c.broadcaster_login.eq_ignore_ascii_case(fav))
        {
            push_chosen(
                &mut chosen,
                &mut seen,
                &c.broadcaster_id,
                &c.broadcaster_login,
                &c.broadcaster_name,
            );
        }
    }

    for s in followed_live {
        if chosen.len() >= MAX_CHOSEN_CHANNELS {
            return chosen;
        }
        push_chosen(
            &mut chosen,
            &mut seen,
            &s.user_id,
            &s.user_login,
            &s.user_name,
        );
    }

    for rec in recent {
        if chosen.len() >= MAX_CHOSEN_CHANNELS {
            return chosen;
        }
        if let Some(c) = followed
            .iter()
            .find(|c| c.broadcaster_login.eq_ignore_ascii_case(rec))
        {
            push_chosen(
                &mut chosen,
                &mut seen,
                &c.broadcaster_id,
                &c.broadcaster_login,
                &c.broadcaster_name,
            );
        }
    }

    for c in followed {
        if chosen.len() >= MAX_CHOSEN_CHANNELS {
            break;
        }
        push_chosen(
            &mut chosen,
            &mut seen,
            &c.broadcaster_id,
            &c.broadcaster_login,
            &c.broadcaster_name,
        );
    }

    chosen
}

fn rate_limit_low(helix: &helix::Helix) -> bool {
    helix
        .rate_limit_remaining()
        .is_some_and(|rem| rem < RATE_LIMIT_FLOOR)
}

/// Ejecuta `fetch_one` sobre `channels` en lotes de `BATCH_SIZE` concurrentes y detiene
/// inmediatamente el lote si aparece HTTP 429 o `Ratelimit-Remaining < 50`.
async fn fetch_in_batches<T, F, Fut>(
    helix: &helix::Helix,
    channels: &[ChosenChannel],
    what: &str,
    mut fetch_one: F,
) -> Result<Vec<(ChosenChannel, T)>, String>
where
    T: Send + 'static,
    F: FnMut(helix::Helix, ChosenChannel) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
{
    let mut results = Vec::new();
    let mut succeeded = 0usize;
    let mut first_err: Option<String> = None;
    let mut rate_limited = false;

    for chunk in channels.chunks(BATCH_SIZE) {
        if rate_limit_low(helix) {
            rate_limited = true;
            log::warn!("{what}: límite de Helix por debajo de {RATE_LIMIT_FLOOR}; lote detenido");
            break;
        }
        let mut set = tokio::task::JoinSet::new();
        for ch in chunk {
            let fut = fetch_one(helix.clone(), ch.clone());
            let ch_owned = ch.clone();
            set.spawn(async move {
                let res = fut.await;
                (ch_owned, res)
            });
        }
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((ch, Ok(val))) => {
                    succeeded += 1;
                    let low = rate_limit_low(helix);
                    if low {
                        log::warn!(
                            "{what}: límite de Helix < {RATE_LIMIT_FLOOR} tras {}; se devuelven parciales",
                            ch.login
                        );
                    }
                    results.push((ch, val));
                    if low {
                        rate_limited = true;
                        set.abort_all();
                        break;
                    }
                }
                Ok((ch, Err(e))) => {
                    let is_429 = helix::is_rate_limited(&e);
                    let msg = format!("{e:#}");
                    log::warn!("{what} ({}): {msg}", ch.login);
                    if first_err.is_none() {
                        first_err = Some(msg);
                    }
                    if is_429 || rate_limit_low(helix) {
                        log::warn!(
                            "{what}: HTTP 429 o límite bajo en {}; lote detenido",
                            ch.login
                        );
                        rate_limited = true;
                        set.abort_all();
                        break;
                    }
                }
                Err(e) => {
                    log::warn!("{what}: tarea cancelada o fallida: {e}");
                    if first_err.is_none() {
                        first_err = Some(format!("error interno al consultar {what}"));
                    }
                }
            }
        }
        if rate_limited {
            break;
        }
    }

    if succeeded == 0 {
        if let Some(err) = first_err {
            return Err(err);
        }
        if rate_limited {
            return Err(
                "Límite de peticiones de Twitch temporalmente bajo; inténtalo en unos segundos."
                    .into(),
            );
        }
    }
    Ok(results)
}

async fn fetch_recent_videos(
    helix: &helix::Helix,
    channels: &[ChosenChannel],
) -> Result<Vec<helix::Video>, String> {
    let batches = fetch_in_batches(helix, channels, "vídeos recientes", |h, ch| async move {
        h.videos_with_limit(&ch.id, VIDEOS_PER_CHANNEL).await
    })
    .await?;

    let mut videos = Vec::new();
    let mut seen_ids = HashSet::new();
    for (_, list) in batches {
        for v in list {
            if seen_ids.insert(v.id.clone()) {
                videos.push(v);
            }
        }
    }
    videos.sort_by(|a, b| {
        let ta = DateTime::parse_from_rfc3339(&a.created_at).ok();
        let tb = DateTime::parse_from_rfc3339(&b.created_at).ok();
        match (tb, ta) {
            (Some(tb), Some(ta)) => tb.cmp(&ta),
            _ => b.created_at.cmp(&a.created_at),
        }
        .then_with(|| a.id.cmp(&b.id))
    });
    videos.truncate(MAX_RECENT_VIDEOS);
    Ok(videos)
}

async fn fetch_upcoming_schedule(
    helix: &helix::Helix,
    channels: &[ChosenChannel],
) -> Result<Vec<UpcomingBroadcast>, String> {
    let batches = fetch_in_batches(helix, channels, "próximos directos", |h, ch| async move {
        h.schedule_with_limit(&ch.id, SCHEDULE_PER_CHANNEL).await
    })
    .await?;

    let now = Utc::now();
    let horizon = now + chrono::Duration::days(SCHEDULE_HORIZON_DAYS);
    let mut upcoming = Vec::new();
    for (ch, sched) in batches {
        let Some(segments) = sched.segments else {
            continue;
        };
        for seg in segments {
            if seg.canceled_until.is_some() {
                continue;
            }
            let Ok(parsed) = DateTime::parse_from_rfc3339(&seg.start_time) else {
                continue;
            };
            let start = parsed.with_timezone(&Utc);
            if start <= now || start > horizon {
                continue;
            }
            upcoming.push(UpcomingBroadcast {
                broadcaster_id: ch.id.clone(),
                login: ch.login.clone(),
                display_name: ch.display_name.clone(),
                title: seg.title,
                category: seg.category.map(|c| c.name).unwrap_or_default(),
                start,
            });
        }
    }
    upcoming.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.login.cmp(&b.login)));
    upcoming.truncate(MAX_SCHEDULE_ROWS);
    Ok(upcoming)
}

fn format_video_date(created_at: &str, now_local: NaiveDate) -> String {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(created_at) {
        let date = parsed.with_timezone(&Local).date_naive();
        let month = MONTHS[date.month0() as usize];
        if date.year() == now_local.year() {
            format!("{} {month}", date.day())
        } else {
            format!("{} {month} {}", date.day(), date.year())
        }
    } else {
        created_at.get(..10).unwrap_or("").to_string()
    }
}

fn format_schedule_when(start_utc: DateTime<Utc>, now_local: NaiveDate) -> String {
    let local = start_utc.with_timezone(&Local);
    let date = local.date_naive();
    let day = match (date - now_local).num_days() {
        0 => "hoy".to_string(),
        1 => "mañana".to_string(),
        _ => format!(
            "{} {} {}",
            WEEKDAYS[date.weekday().num_days_from_monday() as usize],
            date.day(),
            MONTHS[date.month0() as usize]
        ),
    };
    format!("{day} {:02}:{:02}", local.hour(), local.minute())
}

fn video_thumbnail_url(v: &helix::Video) -> String {
    if v.thumbnail_url.is_empty() || v.thumbnail_url.contains("404_processing") {
        String::new()
    } else {
        v.thumbnail(440, 248)
    }
}

fn should_auto_load<T>(
    state: &Loadable<T>,
    inflight: Option<u64>,
    loaded_at: Option<Instant>,
    failed_at: Option<Instant>,
    now: Instant,
    ttl: Duration,
) -> bool {
    if inflight.is_some() {
        return false;
    }
    if failed_at.is_some_and(|at| now.saturating_duration_since(at) < RETRY_COOLDOWN) {
        return false;
    }
    match state {
        Loadable::Idle => true,
        Loadable::Loading | Loadable::Failed(_) => false,
        Loadable::Ready(_) => loaded_at.is_none_or(|at| now.saturating_duration_since(at) >= ttl),
    }
}

impl App {
    fn waiting_for_followed(&self) -> bool {
        self.followed_polled.is_none()
            || (self.followed_ver == 0
                && self.followed_live_ver == 0
                && self.followed_error.is_none())
    }

    fn chosen_following_channels(&self) -> Vec<ChosenChannel> {
        pick_chosen_channels(
            &self.followed,
            &self.followed_live,
            &self.cfg.favorite_channels,
            &self.cfg.recent_channels,
        )
    }

    fn load_recent_videos(&mut self, force: bool) {
        let Some(session) = self.session() else {
            return;
        };
        if self.following_extra.videos_inflight.is_some() {
            return;
        }
        let now = Instant::now();
        if !force
            && !should_auto_load(
                &self.following_extra.videos,
                self.following_extra.videos_inflight,
                self.following_extra.videos_at,
                self.following_extra.videos_failed_at,
                now,
                VIDEOS_TTL,
            )
        {
            return;
        }
        let channels = self.chosen_following_channels();
        if channels.is_empty() {
            self.following_extra.videos = Loadable::Ready(Vec::new());
            self.following_extra.videos_at = None;
            self.following_extra.videos_failed_at = None;
            return;
        }
        if force || !matches!(self.following_extra.videos, Loadable::Ready(_)) {
            self.following_extra.videos = Loadable::Loading;
        }
        self.following_extra.videos_failed_at = None;
        let req_id = self.following_extra.next_request_id();
        self.following_extra.videos_inflight = Some(req_id);
        let session_epoch = self.session_epoch;
        let user_id = session.user_id;
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = fetch_recent_videos(&h, &channels).await;
            b.send(Event::FollowingExtra(FollowingExtraEvent::Videos {
                req_id,
                session_epoch,
                user_id,
                result,
            }));
        });
    }

    fn load_schedule(&mut self, force: bool) {
        let Some(session) = self.session() else {
            return;
        };
        if self.following_extra.schedule_inflight.is_some() {
            return;
        }
        let now = Instant::now();
        if !force
            && !should_auto_load(
                &self.following_extra.schedule,
                self.following_extra.schedule_inflight,
                self.following_extra.schedule_at,
                self.following_extra.schedule_failed_at,
                now,
                SCHEDULE_TTL,
            )
        {
            return;
        }
        let channels = self.chosen_following_channels();
        if channels.is_empty() {
            self.following_extra.schedule = Loadable::Ready(Vec::new());
            self.following_extra.schedule_at = None;
            self.following_extra.schedule_failed_at = None;
            return;
        }
        if force || !matches!(self.following_extra.schedule, Loadable::Ready(_)) {
            self.following_extra.schedule = Loadable::Loading;
        }
        self.following_extra.schedule_failed_at = None;
        let req_id = self.following_extra.next_request_id();
        self.following_extra.schedule_inflight = Some(req_id);
        let session_epoch = self.session_epoch;
        let user_id = session.user_id;
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = fetch_upcoming_schedule(&h, &channels).await;
            b.send(Event::FollowingExtra(FollowingExtraEvent::Schedule {
                req_id,
                session_epoch,
                user_id,
                result,
            }));
        });
    }

    pub(super) fn refresh_visible_following_extra(&mut self) {
        if self.following_extra.videos_visible {
            self.load_recent_videos(true);
        }
        if self.following_extra.recommended_visible {
            if home::top_followed_categories(&self.followed_live).is_empty() {
                let lang = self.cfg.explore_language.clone();
                let key = feeds::streams_cache_key(None, lang.as_deref());
                self.load_streams(key, None, lang);
            } else {
                self.reload_home_recommendations();
            }
        }
        if self.following_extra.schedule_visible {
            self.load_schedule(true);
        }
    }

    pub(super) fn handle_following_extra_event(&mut self, ev: FollowingExtraEvent) {
        let current_user = self.session().map(|s| s.user_id);
        match ev {
            FollowingExtraEvent::Videos {
                req_id,
                session_epoch,
                user_id,
                result,
            } => {
                if !session::followed_matches_session(
                    session_epoch,
                    self.session_epoch,
                    &user_id,
                    current_user.as_deref(),
                ) || self.following_extra.videos_inflight != Some(req_id)
                {
                    return;
                }
                self.following_extra.videos_inflight = None;
                match result {
                    Ok(list) => {
                        self.following_extra.videos = Loadable::Ready(list);
                        self.following_extra.videos_at = Some(Instant::now());
                        self.following_extra.videos_failed_at = None;
                    }
                    Err(e) => {
                        self.following_extra.videos_failed_at = Some(Instant::now());
                        if matches!(self.following_extra.videos, Loadable::Ready(_)) {
                            log::warn!("refresco de vídeos recientes falló: {e}");
                        } else {
                            self.following_extra.videos = Loadable::Failed(e);
                        }
                    }
                }
            }
            FollowingExtraEvent::Schedule {
                req_id,
                session_epoch,
                user_id,
                result,
            } => {
                if !session::followed_matches_session(
                    session_epoch,
                    self.session_epoch,
                    &user_id,
                    current_user.as_deref(),
                ) || self.following_extra.schedule_inflight != Some(req_id)
                {
                    return;
                }
                self.following_extra.schedule_inflight = None;
                match result {
                    Ok(list) => {
                        let ids: Vec<String> =
                            list.iter().map(|b| b.broadcaster_id.clone()).collect();
                        self.request_avatars(ids);
                        self.following_extra.schedule = Loadable::Ready(list);
                        self.following_extra.schedule_at = Some(Instant::now());
                        self.following_extra.schedule_failed_at = None;
                    }
                    Err(e) => {
                        self.following_extra.schedule_failed_at = Some(Instant::now());
                        if matches!(self.following_extra.schedule, Loadable::Ready(_)) {
                            log::warn!("refresco de próximos directos falló: {e}");
                        } else {
                            self.following_extra.schedule = Loadable::Failed(e);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn draw_following_extra(&mut self, ui: &mut egui::Ui) {
        ui.add_space(18.0);
        self.draw_following_videos_section(ui);
        ui.add_space(18.0);
        self.draw_following_recommended_section(ui);
        ui.add_space(18.0);
        self.draw_following_schedule_section(ui);
        ui.add_space(12.0);
    }

    fn draw_following_videos_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.waiting_for_followed();
        let now_local = Local::now().date_naive();
        let mut refresh_clicked = false;
        let mut open_vod: Option<helix::Video> = None;

        let resp = ui
            .vertical(|ui| {
                let (refresh, _) = home::section_header(
                    ui,
                    "Vídeos recientes",
                    (!waiting_followed).then_some("Actualizar vídeos recientes"),
                    false,
                );
                refresh_clicked = refresh;
                if waiting_followed {
                    widgets::loading(ui);
                    return;
                }
                match &self.following_extra.videos {
                    Loadable::Idle => {
                        ui.label(widgets::dim("Cargando vídeos recientes…"));
                    }
                    Loadable::Loading => {
                        widgets::loading(ui);
                    }
                    Loadable::Failed(e) => {
                        if home::retry_error(ui, e) {
                            refresh_clicked = true;
                        }
                    }
                    Loadable::Ready(list) if list.is_empty() => {
                        let msg = if self.followed.is_empty() && self.followed_live.is_empty() {
                            "Sigue algún canal para ver sus vídeos recientes."
                        } else {
                            "No hay vídeos recientes disponibles de tus canales elegidos."
                        };
                        ui.label(widgets::dim(msg));
                    }
                    Loadable::Ready(list) => {
                        widgets::expandable_grid(
                            ui,
                            260.0,
                            list.len(),
                            MAX_RECENT_VIDEOS,
                            &mut self.following_extra.videos_expanded,
                            |ui, i, w| {
                                let v = &list[i];
                                let thumb = video_thumbnail_url(v);
                                let channel = if v.user_name.is_empty() {
                                    v.user_login.as_str()
                                } else {
                                    v.user_name.as_str()
                                };
                                let date = format_video_date(&v.created_at, now_local);
                                let pos = self.cfg.vod_positions.get(&v.id).copied();
                                let line2 = match (date.is_empty(), pos) {
                                    (false, Some(p)) => {
                                        format!("{date} · Continuar en {}", widgets::clock(p))
                                    }
                                    (true, Some(p)) => {
                                        format!("Continuar en {}", widgets::clock(p))
                                    }
                                    (_, None) => date,
                                };
                                let progress = pos
                                    .zip(helix::parse_duration(&v.duration))
                                    .map(|(p, total)| (p / total).clamp(0.0, 1.0) as f32);
                                let d = CardData {
                                    thumb: &thumb,
                                    kind: ImgKind::Thumbnail,
                                    title: &v.title,
                                    line1: channel,
                                    line2: &line2,
                                    badge: None,
                                    corner: (!v.duration.is_empty()).then(|| v.duration.clone()),
                                    live: false,
                                    avatar: None,
                                    progress,
                                    favorite: false,
                                };
                                if let CardClick::Open = widgets::card(ui, &mut self.images, w, &d)
                                {
                                    open_vod = Some(v.clone());
                                }
                            },
                        );
                    }
                }
            })
            .response;

        let visible = ui.is_rect_visible(resp.rect);
        self.following_extra.videos_visible = visible;
        if let Some(v) = open_vod {
            self.open_vod(&v);
        } else if refresh_clicked {
            self.load_recent_videos(true);
        } else if visible && !waiting_followed {
            let was_idle = matches!(self.following_extra.videos, Loadable::Idle);
            self.load_recent_videos(false);
            if was_idle && matches!(self.following_extra.videos, Loadable::Loading) {
                ui.ctx().request_repaint();
            }
        }
    }

    fn draw_following_recommended_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.followed_polled.is_none()
            || (self.followed_live_ver == 0 && self.followed_error.is_none());
        let has_live_categories =
            !waiting_followed && !home::top_followed_categories(&self.followed_live).is_empty();
        let now = Instant::now();
        let mut refresh_clicked = false;
        let mut action = home::StreamSectionAction::None;

        let resp = ui
            .vertical(|ui| {
                if waiting_followed {
                    home::section_header(
                        ui,
                        "Canales en directo que podrían gustarte",
                        None,
                        false,
                    );
                    widgets::loading(ui);
                    return;
                }
                if has_live_categories {
                    let (refresh, _) = home::section_header(
                        ui,
                        "Canales en directo que podrían gustarte",
                        Some("Actualizar recomendaciones"),
                        false,
                    );
                    refresh_clicked = refresh;
                    action = home::draw_stream_section(
                        ui,
                        &mut self.images,
                        &self.avatars,
                        Some(&self.home.recommended),
                        &mut self.following_extra.recommended_expanded,
                        "No encontramos directos nuevos en tus categorías ahora mismo.",
                    );
                } else {
                    let (refresh, _) = home::section_header(
                        ui,
                        "Directos populares en tu idioma",
                        Some("Actualizar directos"),
                        false,
                    );
                    refresh_clicked = refresh;
                    let key = feeds::streams_cache_key(None, self.cfg.explore_language.as_deref());
                    let empty_msg = if self.cfg.explore_language.is_some() {
                        "No hay directos en este idioma ahora mismo."
                    } else {
                        "No hay directos populares disponibles ahora mismo."
                    };
                    action = match self.streams.get(&key) {
                        Some(Loadable::Ready(list)) => {
                            let followed_ids = self.following_extra.followed_ids_cache.ids(
                                self.followed_ver,
                                self.followed_live_ver,
                                &self.followed,
                                &self.followed_live,
                            );
                            let mut indices = [0usize; home::MAX_SECTION_CARDS];
                            let mut count = 0usize;
                            for (i, s) in list.iter().enumerate() {
                                if !followed_ids.contains(&s.user_id) {
                                    indices[count] = i;
                                    count += 1;
                                    if count == home::MAX_SECTION_CARDS {
                                        break;
                                    }
                                }
                            }
                            home::draw_stream_by_index(
                                ui,
                                &mut self.images,
                                &self.avatars,
                                count,
                                &mut self.following_extra.recommended_expanded,
                                empty_msg,
                                |i| &list[indices[i]],
                            )
                        }
                        Some(Loadable::Failed(e)) => {
                            if home::retry_error(ui, e) {
                                home::StreamSectionAction::Retry
                            } else {
                                home::StreamSectionAction::None
                            }
                        }
                        Some(Loadable::Loading | Loadable::Idle) | None => {
                            widgets::loading(ui);
                            home::StreamSectionAction::None
                        }
                    };
                }
            })
            .response;

        let visible = ui.is_rect_visible(resp.rect);
        self.following_extra.recommended_visible = visible;
        if refresh_clicked {
            if has_live_categories {
                self.reload_home_recommendations();
            } else {
                let lang = self.cfg.explore_language.clone();
                let key = feeds::streams_cache_key(None, lang.as_deref());
                self.load_streams(key, None, lang);
            }
        } else if visible && !waiting_followed {
            if has_live_categories {
                self.ensure_home_recommendations_loaded(now);
            } else {
                self.ensure_streams_loaded(None, now);
            }
        }
        self.apply_stream_section_action(action, |app| {
            if has_live_categories {
                app.reload_home_recommendations();
            } else {
                let lang = app.cfg.explore_language.clone();
                let key = feeds::streams_cache_key(None, lang.as_deref());
                app.load_streams(key, None, lang);
            }
        });
    }

    fn draw_following_schedule_section(&mut self, ui: &mut egui::Ui) {
        let waiting_followed = self.waiting_for_followed();
        let now_local = Local::now().date_naive();
        let mut refresh_clicked = false;
        let mut open_channel: Option<String> = None;

        let resp = ui
            .vertical(|ui| {
                let (refresh, _) = home::section_header(
                    ui,
                    "Próximos directos",
                    (!waiting_followed).then_some("Actualizar horarios"),
                    false,
                );
                refresh_clicked = refresh;
                if waiting_followed {
                    widgets::loading(ui);
                    return;
                }
                match &self.following_extra.schedule {
                    Loadable::Idle => {
                        ui.label(widgets::dim("Cargando próximos directos…"));
                    }
                    Loadable::Loading => {
                        widgets::loading(ui);
                    }
                    Loadable::Failed(e) => {
                        if home::retry_error(ui, e) {
                            refresh_clicked = true;
                        }
                    }
                    Loadable::Ready(items) if items.is_empty() => {
                        ui.label(widgets::dim(
                            "No hay directos programados en los próximos 7 días.",
                        ));
                    }
                    Loadable::Ready(items) => {
                        for item in items.iter().take(MAX_SCHEDULE_ROWS) {
                            let avatar_url = self
                                .avatars
                                .get(&item.broadcaster_id)
                                .or_else(|| self.avatars.get(&item.login.to_lowercase()))
                                .map(String::as_str)
                                .unwrap_or("");
                            let when = format_schedule_when(item.start, now_local);
                            let frame = egui::Frame::new()
                                .fill(style::surface())
                                .stroke(egui::Stroke::new(1.0, style::border()))
                                .corner_radius(style::R_CARD)
                                .inner_margin(egui::Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let avail = ui.available_width();
                                    let time_col_w = 128.0_f32.min((avail * 0.32).max(90.0));
                                    let middle_w = (avail - 34.0 - time_col_w - 20.0).max(80.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 10.0;
                                        if widgets::avatar(
                                            ui,
                                            &mut self.images,
                                            avatar_url,
                                            &item.display_name,
                                            34.0,
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                        {
                                            open_channel = Some(item.login.clone());
                                        }
                                        ui.vertical(|ui| {
                                            ui.set_width(middle_w);
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                let channel_btn = ui
                                                    .add(
                                                        egui::Button::new(
                                                            RichText::new(&item.display_name)
                                                                .family(style::bold())
                                                                .size(13.5)
                                                                .color(style::TEXT),
                                                        )
                                                        .frame(false),
                                                    )
                                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                    .on_hover_text("Abrir página del canal");
                                                if channel_btn.hovered() {
                                                    let rect = channel_btn.rect;
                                                    ui.painter().hline(
                                                        rect.x_range(),
                                                        rect.bottom(),
                                                        egui::Stroke::new(
                                                            1.0,
                                                            style::accent_soft(),
                                                        ),
                                                    );
                                                }
                                                if channel_btn.clicked() {
                                                    open_channel = Some(item.login.clone());
                                                }
                                                if !item.category.is_empty() {
                                                    widgets::tag(
                                                        ui,
                                                        &item.category,
                                                        style::TEXT_DIM,
                                                        style::panel_hi(),
                                                    );
                                                }
                                            });
                                            let title = if item.title.is_empty() {
                                                "Directo programado"
                                            } else {
                                                item.title.as_str()
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(title)
                                                        .size(13.0)
                                                        .color(style::TEXT_DIM),
                                                )
                                                .truncate(),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(when)
                                                        .family(style::bold())
                                                        .size(12.5)
                                                        .color(style::accent_soft()),
                                                );
                                            },
                                        );
                                    });
                                });
                            let _ = frame;
                            ui.add_space(6.0);
                        }
                    }
                }
            })
            .response;

        let visible = ui.is_rect_visible(resp.rect);
        self.following_extra.schedule_visible = visible;
        if let Some(login) = open_channel {
            self.navigate(Page::Channel(login));
        } else if refresh_clicked {
            self.load_schedule(true);
        } else if visible && !waiting_followed {
            let was_idle = matches!(self.following_extra.schedule, Loadable::Idle);
            self.load_schedule(false);
            if was_idle && matches!(self.following_extra.schedule, Loadable::Loading) {
                ui.ctx().request_repaint();
            }
        }
    }
}
