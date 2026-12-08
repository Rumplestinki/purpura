//! Secciones adicionales de «Siguiendo»: vídeos recientes, recomendaciones y próximos directos.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, NaiveDate, Timelike, Utc};

use super::following_extra_view::FollowedIdsCache;
use super::{App, Event, Loadable, Page, session};
use crate::helix;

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
pub(super) const MAX_RECENT_VIDEOS: usize = 16;
/// Máximo de filas mostradas en «Próximos directos».
pub(super) const MAX_SCHEDULE_ROWS: usize = 10;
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

/// Caché compartida para las secciones dependientes de los 12 canales elegidos.
pub(super) struct ExtraCache<T> {
    pub data: Loadable<Vec<T>>,
    at: Option<Instant>,
    failed_at: Option<Instant>,
    inflight: Option<(u64, Vec<String>)>,
    channel_ids: Option<Vec<String>>,
}

impl<T> Default for ExtraCache<T> {
    fn default() -> Self {
        Self {
            data: Loadable::Idle,
            at: None,
            failed_at: None,
            inflight: None,
            channel_ids: None,
        }
    }
}

enum FinishOutcome {
    Ignored,
    Applied,
    Stale,
}

impl<T> ExtraCache<T> {
    fn is_due(&self, now: Instant, ttl: Duration) -> bool {
        if self
            .failed_at
            .is_some_and(|at| now.saturating_duration_since(at) < RETRY_COOLDOWN)
        {
            return false;
        }
        match &self.data {
            Loadable::Idle => true,
            Loadable::Loading | Loadable::Failed(_) => false,
            Loadable::Ready(_) => self
                .at
                .is_none_or(|at| now.saturating_duration_since(at) >= ttl),
        }
    }

    fn try_start(
        &mut self,
        force: bool,
        refresh_pending: bool,
        ttl: Duration,
        next_req_id: &mut u64,
        pick_channels: impl FnOnce() -> Vec<ChosenChannel>,
    ) -> Option<(u64, Vec<ChosenChannel>, Vec<String>)> {
        let now = Instant::now();
        if self.inflight.is_some() || (!force && (refresh_pending || !self.is_due(now, ttl))) {
            return None;
        }
        let channels = pick_channels();
        let ids = sorted_channel_ids(&channels);
        if channels.is_empty() {
            self.data = Loadable::Ready(Vec::new());
            self.at = Some(now);
            self.failed_at = None;
            self.channel_ids = Some(ids);
            return None;
        }
        if !matches!(self.data, Loadable::Ready(_)) {
            self.data = Loadable::Loading;
        }
        self.failed_at = None;
        self.channel_ids = Some(ids.clone());
        *next_req_id = next_req_id.wrapping_add(1);
        let req_id = *next_req_id;
        self.inflight = Some((req_id, ids.clone()));
        Some((req_id, channels, ids))
    }

    /// Marca la caché como caducada conservando cualquier `Ready` previo sin parpadeo.
    fn expire(&mut self, current_ids: &[String]) {
        self.at = None;
        self.failed_at = None;
        if self
            .inflight
            .as_ref()
            .is_some_and(|(_, ids)| ids.as_slice() != current_ids)
        {
            self.inflight = None;
        }
        if self.inflight.is_none() && matches!(self.data, Loadable::Loading | Loadable::Failed(_)) {
            self.data = Loadable::Idle;
        }
    }

    /// Caduca la caché si la selección de 12 canales cambió respecto a la última conocida o en curso.
    fn expire_if_selection_changed(&mut self, current_ids: &[String]) -> bool {
        let changed = match &self.inflight {
            Some((_, ids)) => ids.as_slice() != current_ids,
            None => self
                .channel_ids
                .as_deref()
                .is_some_and(|ids| ids != current_ids),
        };
        if changed {
            self.expire(current_ids);
        }
        changed
    }

    fn finish_load(
        &mut self,
        req_id: u64,
        channel_ids: Vec<String>,
        current_ids: &[String],
        result: Result<Vec<T>, String>,
        what: &str,
    ) -> FinishOutcome {
        if !self.inflight.as_ref().is_some_and(|(id, _)| *id == req_id) {
            return FinishOutcome::Ignored;
        }
        self.inflight = None;
        if channel_ids.as_slice() != current_ids {
            self.expire(current_ids);
            return FinishOutcome::Stale;
        }
        match result {
            Ok(list) => {
                self.data = Loadable::Ready(list);
                self.at = Some(Instant::now());
                self.failed_at = None;
            }
            Err(e) => {
                self.failed_at = Some(Instant::now());
                if matches!(self.data, Loadable::Ready(_)) {
                    log::warn!("refresco de {what} falló: {e}");
                } else {
                    self.data = Loadable::Failed(e);
                }
            }
        }
        self.channel_ids = Some(channel_ids);
        FinishOutcome::Applied
    }
}

/// Estado persistente de las secciones ampliadas de «Siguiendo».
#[derive(Default)]
pub(super) struct FollowingExtra {
    pub videos: ExtraCache<helix::Video>,
    pub videos_expanded: bool,
    pub videos_visible: bool,

    pub recommended_expanded: bool,
    pub recommended_visible: bool,

    pub schedule: ExtraCache<UpcomingBroadcast>,
    pub schedule_visible: bool,

    refresh_after_followed_poll: bool,
    next_req_id: u64,
    pub followed_ids_cache: FollowedIdsCache,
}

impl FollowingExtra {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn protect_schedule_avatars(&self, protected: &mut HashSet<String>) {
        if let Loadable::Ready(items) = &self.schedule.data {
            for item in items {
                protected.insert(item.broadcaster_id.clone());
                protected.insert(item.login.to_lowercase());
            }
        }
    }
}

enum FollowingExtraPayload {
    Videos(Result<Vec<helix::Video>, String>),
    Schedule(Result<Vec<UpcomingBroadcast>, String>),
}

/// Mensaje en segundo plano de las secciones ampliadas de «Siguiendo».
pub struct FollowingExtraEvent {
    req_id: u64,
    session_epoch: u64,
    user_id: String,
    channel_ids: Vec<String>,
    payload: FollowingExtraPayload,
}

struct ChannelPicker {
    out: Vec<ChosenChannel>,
    seen: HashSet<String>,
}

impl ChannelPicker {
    fn push(&mut self, id: &str, login: &str, name: &str) {
        if self.out.len() < MAX_CHOSEN_CHANNELS && self.seen.insert(id.to_string()) {
            let display_name = if name.is_empty() { login } else { name }.to_string();
            self.out.push(ChosenChannel {
                id: id.to_string(),
                login: login.to_string(),
                display_name,
            });
        }
    }

    fn push_logins(&mut self, followed: &[helix::FollowedChannel], logins: &[String]) {
        for login in logins {
            if self.out.len() >= MAX_CHOSEN_CHANNELS {
                break;
            }
            if let Some(c) = followed
                .iter()
                .find(|c| c.broadcaster_login.eq_ignore_ascii_case(login))
            {
                self.push(&c.broadcaster_id, &c.broadcaster_login, &c.broadcaster_name);
            }
        }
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
    let mut picker = ChannelPicker {
        out: Vec::with_capacity(MAX_CHOSEN_CHANNELS),
        seen: HashSet::with_capacity(MAX_CHOSEN_CHANNELS),
    };
    picker.push_logins(followed, favorites);
    for s in followed_live {
        if picker.out.len() >= MAX_CHOSEN_CHANNELS {
            return picker.out;
        }
        picker.push(&s.user_id, &s.user_login, &s.user_name);
    }
    picker.push_logins(followed, recent);
    for c in followed {
        if picker.out.len() >= MAX_CHOSEN_CHANNELS {
            break;
        }
        picker.push(&c.broadcaster_id, &c.broadcaster_login, &c.broadcaster_name);
    }
    picker.out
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
            let (fut, ch_owned) = (fetch_one(helix.clone(), ch.clone()), ch.clone());
            set.spawn(async move { (ch_owned, fut.await) });
        }
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((ch, Ok(val))) => {
                    succeeded += 1;
                    let low = rate_limit_low(helix);
                    results.push((ch, val));
                    if low {
                        log::warn!(
                            "{what}: límite de Helix < {RATE_LIMIT_FLOOR}; se devuelven parciales"
                        );
                        rate_limited = true;
                        set.abort_all();
                        break;
                    }
                }
                Ok((ch, Err(e))) => {
                    let is_429 = helix::is_rate_limited(&e);
                    let msg = format!("{e:#}");
                    log::warn!("{what} ({}): {msg}", ch.login);
                    first_err.get_or_insert(msg);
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
                    first_err.get_or_insert_with(|| format!("error interno al consultar {what}"));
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

pub(super) fn format_video_date(created_at: &str, now_local: NaiveDate) -> String {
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

pub(super) fn format_schedule_when(start_utc: DateTime<Utc>, now_local: NaiveDate) -> String {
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

fn sorted_channel_ids(channels: &[ChosenChannel]) -> Vec<String> {
    let mut ids: Vec<String> = channels.iter().map(|c| c.id.clone()).collect();
    ids.sort();
    ids
}

impl App {
    fn chosen_following_channel_ids(&self) -> Vec<String> {
        sorted_channel_ids(&pick_chosen_channels(
            &self.followed,
            &self.followed_live,
            &self.cfg.favorite_channels,
            &self.cfg.recent_channels,
        ))
    }

    fn spawn_extra_load<T, F, Fut, P>(
        &mut self,
        force: bool,
        ttl: Duration,
        cache: impl FnOnce(&mut FollowingExtra) -> (&mut ExtraCache<T>, &mut u64),
        fetch: F,
        wrap: P,
    ) where
        F: FnOnce(helix::Helix, Vec<ChosenChannel>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Vec<T>, String>> + Send + 'static,
        P: FnOnce(Result<Vec<T>, String>) -> FollowingExtraPayload + Send + 'static,
    {
        let Some(session) = self.session() else {
            return;
        };
        let pending = self.following_extra.refresh_after_followed_poll;
        let (target, next_id) = cache(&mut self.following_extra);
        let Some((req_id, channels, channel_ids)) =
            target.try_start(force, pending, ttl, next_id, || {
                pick_chosen_channels(
                    &self.followed,
                    &self.followed_live,
                    &self.cfg.favorite_channels,
                    &self.cfg.recent_channels,
                )
            })
        else {
            return;
        };
        let (session_epoch, user_id) = (self.session_epoch, session.user_id);
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = fetch(h, channels).await;
            b.send(Event::FollowingExtra(FollowingExtraEvent {
                req_id,
                session_epoch,
                user_id,
                channel_ids,
                payload: wrap(result),
            }));
        });
    }

    pub(super) fn load_recent_videos(&mut self, force: bool) {
        self.spawn_extra_load(
            force,
            VIDEOS_TTL,
            |fe| (&mut fe.videos, &mut fe.next_req_id),
            |h, ch| async move { fetch_recent_videos(&h, &ch).await },
            FollowingExtraPayload::Videos,
        );
    }

    pub(super) fn load_schedule(&mut self, force: bool) {
        self.spawn_extra_load(
            force,
            SCHEDULE_TTL,
            |fe| (&mut fe.schedule, &mut fe.next_req_id),
            |h, ch| async move { fetch_upcoming_schedule(&h, &ch).await },
            FollowingExtraPayload::Schedule,
        );
    }

    pub(super) fn refresh_visible_following_extra(&mut self) {
        if self.logged_in() {
            self.following_extra.refresh_after_followed_poll = true;
        }
    }

    /// Actualiza las cachés de «Siguiendo» al llegar `Event::Followed`.
    /// Devuelve `true` si ya forzó la recarga de recomendados para esta respuesta.
    pub(super) fn handle_following_extra_followed(&mut self, live_ok: bool) -> bool {
        let force_refresh = std::mem::take(&mut self.following_extra.refresh_after_followed_poll);
        let current_ids = self.chosen_following_channel_ids();
        let force = force_refresh && live_ok;

        let (videos_changed, schedule_changed) = if force {
            self.following_extra.videos.expire(&current_ids);
            self.following_extra.schedule.expire(&current_ids);
            self.home.recommended_at = None;
            (true, true)
        } else {
            (
                self.following_extra
                    .videos
                    .expire_if_selection_changed(&current_ids),
                self.following_extra
                    .schedule
                    .expire_if_selection_changed(&current_ids),
            )
        };

        if self.page != Page::Following || self.waiting_for_followed() {
            return false;
        }
        if videos_changed && self.following_extra.videos_visible {
            self.load_recent_videos(force);
        }
        if schedule_changed && self.following_extra.schedule_visible {
            self.load_schedule(force);
        }
        if force && self.following_extra.recommended_visible {
            self.refresh_following_recommended();
            return true;
        }
        false
    }

    pub(super) fn handle_following_extra_event(&mut self, ev: FollowingExtraEvent) {
        let current_user = self.session().map(|s| s.user_id);
        if !session::followed_matches_session(
            ev.session_epoch,
            self.session_epoch,
            &ev.user_id,
            current_user.as_deref(),
        ) {
            return;
        }
        let current_ids = self.chosen_following_channel_ids();
        let can_reload = self.page == Page::Following && !self.waiting_for_followed();
        match ev.payload {
            FollowingExtraPayload::Videos(result) => {
                let outcome = self.following_extra.videos.finish_load(
                    ev.req_id,
                    ev.channel_ids,
                    &current_ids,
                    result,
                    "vídeos recientes",
                );
                if matches!(outcome, FinishOutcome::Stale)
                    && can_reload
                    && self.following_extra.videos_visible
                {
                    self.load_recent_videos(false);
                }
            }
            FollowingExtraPayload::Schedule(result) => {
                let is_ok = result.is_ok();
                let outcome = self.following_extra.schedule.finish_load(
                    ev.req_id,
                    ev.channel_ids,
                    &current_ids,
                    result,
                    "próximos directos",
                );
                match outcome {
                    FinishOutcome::Applied if is_ok => {
                        if let Loadable::Ready(list) = &self.following_extra.schedule.data {
                            let ids = list.iter().map(|b| b.broadcaster_id.clone()).collect();
                            self.request_avatars(ids);
                        }
                    }
                    FinishOutcome::Stale if can_reload && self.following_extra.schedule_visible => {
                        self.load_schedule(false);
                    }
                    _ => {}
                }
            }
        }
    }
}
