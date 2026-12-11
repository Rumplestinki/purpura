//! Cargas en segundo plano de la API de Twitch y cachés en memoria con caducidad y expulsión.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::{App, BadgeMap, ChannelPageData, Event, Loadable, Page};
use crate::helix;

/// Vigencia de los datos de páginas (`streams`, `channel_pages`, `about`, `top_games` y recomendados)
/// antes de refrescarlos.
pub(super) const PAGE_DATA_TTL: Duration = Duration::from_secs(3 * 60);
/// Tope de entradas por caché de páginas e insignias en memoria de `App`.
pub(super) const MAX_APP_CACHE_ENTRIES: usize = 300;
/// Número de claves que ocupa cada usuario en `avatars` (identificador numérico y login).
const AVATAR_KEYS_PER_USER: usize = 2;
/// Margen extra en `avatars` para páginas de exploración, categorías, búsquedas y canales.
const AVATAR_CACHE_EXTRA_MARGIN: usize = 500;
/// Tope de URLs de avatares en memoria: cubre todos los canales seguidos (id + login) y margen.
const MAX_AVATAR_CACHE_ENTRIES: usize =
    crate::helix::MAX_FOLLOWED_CHANNELS * AVATAR_KEYS_PER_USER + AVATAR_CACHE_EXTRA_MARGIN;

/// Registra el instante y orden de inserción de las entradas de una caché `HashMap`
/// para comprobar su caducidad (`PAGE_DATA_TTL`) y expulsar las más antiguas al superar el tope.
#[derive(Debug, Default)]
pub(super) struct CacheTracker {
    entries: HashMap<String, (Instant, u64)>,
    refreshing: HashSet<String>,
    seq: u64,
}

impl CacheTracker {
    pub(super) fn record(&mut self, key: impl Into<String>, now: Instant) {
        let key = key.into();
        self.refreshing.remove(&key);
        self.seq = self.seq.wrapping_add(1);
        self.entries.insert(key, (now, self.seq));
    }

    fn mark_refreshing(&mut self, key: impl Into<String>) {
        self.refreshing.insert(key.into());
    }

    pub(super) fn clear_refreshing(&mut self, key: &str) {
        self.refreshing.remove(key);
    }

    fn is_refreshing(&self, key: &str) -> bool {
        self.refreshing.contains(key)
    }

    fn is_stale(&self, key: &str, now: Instant, ttl: Duration) -> bool {
        self.entries
            .get(key)
            .is_none_or(|&(at, _)| now.saturating_duration_since(at) >= ttl)
    }

    pub(super) fn evict_excess<V>(
        &mut self,
        map: &mut HashMap<String, V>,
        max: usize,
        protected: &HashSet<String>,
    ) -> usize {
        self.entries.retain(|k, _| map.contains_key(k));
        let excess = map.len().saturating_sub(max);
        if excess == 0 {
            return 0;
        }
        let mut candidates: Vec<(Option<(Instant, u64)>, String)> = map
            .keys()
            .filter(|k| !protected.contains(k.as_str()))
            .map(|k| (self.entries.get(k.as_str()).copied(), k.clone()))
            .collect();
        candidates.sort_by_key(|(stamp, _)| *stamp);
        let mut evicted = 0;
        for (_, key) in candidates.into_iter().take(excess) {
            map.remove(&key);
            self.entries.remove(&key);
            evicted += 1;
        }
        evicted
    }
}

/// Clave de caché en `App::streams` para directos globales o de categoría con filtro de idioma.
pub(super) fn streams_cache_key(game_id: Option<&str>, language: Option<&str>) -> String {
    let base = game_id.unwrap_or("top");
    match language.map(str::trim).filter(|l| !l.is_empty()) {
        Some(lang) => format!("{base}:{lang}"),
        None => base.to_string(),
    }
}

/// Decide si una entrada de página necesita cargarse o refrescarse por TTL,
/// evitando duplicar peticiones mientras ya hay un refresco en curso.
fn should_reload_entry<T>(
    entry: Option<&Loadable<T>>,
    tracker: &CacheTracker,
    key: &str,
    now: Instant,
    ttl: Duration,
) -> bool {
    if tracker.is_refreshing(key) {
        return false;
    }
    match entry {
        Some(Loadable::Loading) => false,
        Some(Loadable::Ready(_)) => tracker.is_stale(key, now, ttl),
        Some(Loadable::Failed(_)) | Some(Loadable::Idle) | None => true,
    }
}

/// Marca una entrada como en carga conservando `Loadable::Ready` previo durante refrescos en segundo plano.
fn begin_load_entry<T>(
    map: &mut HashMap<String, Loadable<T>>,
    tracker: &mut CacheTracker,
    key: &str,
) {
    if !matches!(map.get(key), Some(Loadable::Ready(_))) {
        map.insert(key.to_string(), Loadable::Loading);
    }
    tracker.mark_refreshing(key.to_string());
}

/// Protege las claves (id y login) de todos los canales seguidos para que sus avatares no desaparezcan.
fn protect_followed_avatars(followed: &[helix::FollowedChannel], out: &mut HashSet<String>) {
    for c in followed {
        out.insert(c.broadcaster_id.clone());
        out.insert(c.broadcaster_login.to_lowercase());
    }
}

/// Protege las claves (id y login) de una lista de directos visibles en pantalla.
fn protect_stream_avatars(streams: &[helix::Stream], out: &mut HashSet<String>) {
    for s in streams {
        out.insert(s.user_id.clone());
        out.insert(s.user_login.to_lowercase());
    }
}

/// Recoge sin duplicados los identificadores de usuarios cuyo avatar aún no está cacheado.
fn missing_avatar_ids(
    live: Option<&[helix::Stream]>,
    channels: Option<&[helix::FollowedChannel]>,
    known: &HashSet<String>,
) -> Vec<String> {
    let mut missing = HashSet::new();
    if let Some(streams) = live {
        for s in streams {
            if !known.contains(&s.user_id) {
                missing.insert(s.user_id.clone());
            }
        }
    }
    if let Some(followed) = channels {
        for ch in followed {
            if !known.contains(&ch.broadcaster_id) {
                missing.insert(ch.broadcaster_id.clone());
            }
        }
    }
    missing.into_iter().collect()
}

impl App {
    /// Carga los datos que necesita la página al entrar en ella, refrescándolos si superaron `PAGE_DATA_TTL`.
    pub(super) fn on_page_enter(&mut self) {
        let now = Instant::now();
        match self.page.clone() {
            Page::Home => {
                if self.logged_in() {
                    if self
                        .followed_polled
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(20))
                    {
                        self.poll_followed(false);
                    }
                    self.ensure_streams_loaded(None, now);
                    self.ensure_top_games_loaded(now);
                    self.ensure_home_recommendations_loaded(now);
                }
            }
            Page::Following => {
                if self.logged_in()
                    && self
                        .followed_polled
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(20))
                {
                    self.poll_followed(true);
                }
            }
            Page::Explore => {
                if self.logged_in() {
                    self.ensure_top_games_loaded(now);
                    self.ensure_streams_loaded(None, now);
                }
            }
            Page::Category { id, .. } => {
                if self.logged_in() {
                    self.ensure_streams_loaded(Some(&id), now);
                }
            }
            Page::Channel(login) => {
                if self.logged_in() {
                    self.refresh_stale_about(&login, now);
                    if self.channel_page_needs_reload(&login, now) {
                        self.load_channel_page(login);
                    }
                }
            }
            Page::Watch => {
                self.images.evict_thumbnails_and_box_art();
                if self.logged_in()
                    && let Some(login) = self.focused_chat_login()
                {
                    self.refresh_stale_about(&login, now);
                }
            }
            Page::Search(_) | Page::Settings => {}
        }
    }

    /// Garantiza que la clave de directos actual esté cargada (o refrescándose si venció su TTL)
    /// y solicita cualquier avatar que faltase al reutilizar una entrada en caché.
    pub(super) fn ensure_streams_loaded(&mut self, game_id: Option<&str>, now: Instant) {
        let lang = self.cfg.explore_language.clone();
        let key = streams_cache_key(game_id, lang.as_deref());
        if let Some(Loadable::Ready(list)) = self.streams.get(&key) {
            let ids: Vec<String> = list.iter().map(|s| s.user_id.clone()).collect();
            self.request_avatars(ids);
        }
        if self.streams_need_reload(&key, now) {
            self.load_streams(key, game_id.map(str::to_string), lang);
        }
    }

    pub(super) fn ensure_top_games_loaded(&mut self, now: Instant) {
        if self.home.top_games_refreshing || matches!(self.top_games, Loadable::Loading) {
            return;
        }
        let needs_reload =
            if self.top_games.is_idle() || matches!(self.top_games, Loadable::Failed(_)) {
                true
            } else if matches!(self.top_games, Loadable::Ready(_)) {
                self.home
                    .top_games_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= PAGE_DATA_TTL)
            } else {
                false
            };
        if needs_reload {
            self.load_top_games();
        }
    }

    fn streams_need_reload(&self, key: &str, now: Instant) -> bool {
        should_reload_entry(
            self.streams.get(key),
            &self.streams_cache,
            key,
            now,
            PAGE_DATA_TTL,
        )
    }

    fn channel_page_needs_reload(&self, login: &str, now: Instant) -> bool {
        should_reload_entry(
            self.channel_pages.get(login),
            &self.channel_pages_cache,
            login,
            now,
            PAGE_DATA_TTL,
        )
    }

    /// Refresca «Acerca de» en segundo plano cuando caducó el TTL, conservando los datos previos.
    fn refresh_stale_about(&mut self, login: &str, now: Instant) {
        if !matches!(self.about.get(login), Some(Loadable::Ready(_)))
            || !should_reload_entry(
                self.about.get(login),
                &self.about_cache,
                login,
                now,
                PAGE_DATA_TTL,
            )
        {
            return;
        }
        self.about_cache.mark_refreshing(login.to_string());
        let (b, h, login) = (self.bridge.clone(), self.helix.clone(), login.to_string());
        self.bridge.spawn(async move {
            let result = crate::channel_about::fetch(&h, &login)
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::About(login, result));
        });
    }

    fn protected_avatars(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        if let Some(s) = self.session() {
            protected.insert(s.user_id);
            protected.insert(s.login.to_lowercase());
        }
        protect_stream_avatars(&self.followed_live, &mut protected);
        protect_followed_avatars(&self.followed, &mut protected);
        for t in &self.tiles {
            if let Some(src) = &t.source {
                protected.insert(src.login().to_lowercase());
            }
        }
        self.protect_page_avatars(&mut protected);
        protected
    }

    fn protect_page_avatars(&self, protected: &mut HashSet<String>) {
        match &self.page {
            Page::Home => {
                let key = streams_cache_key(None, self.cfg.explore_language.as_deref());
                if let Some(Loadable::Ready(list)) = self.streams.get(&key) {
                    protect_stream_avatars(list, protected);
                }
                if let Some(list) = self.home.recommended_streams() {
                    protect_stream_avatars(list, protected);
                }
            }
            Page::Following => {
                let key = streams_cache_key(None, self.cfg.explore_language.as_deref());
                if let Some(Loadable::Ready(list)) = self.streams.get(&key) {
                    protect_stream_avatars(list, protected);
                }
                if let Some(list) = self.home.recommended_streams() {
                    protect_stream_avatars(list, protected);
                }
                self.following_extra.protect_schedule_avatars(protected);
            }
            Page::Watch | Page::Settings => {}
            Page::Explore => {
                let key = streams_cache_key(None, self.cfg.explore_language.as_deref());
                if let Some(Loadable::Ready(list)) = self.streams.get(&key) {
                    protect_stream_avatars(list, protected);
                }
            }
            Page::Category { id, .. } => {
                let key = streams_cache_key(Some(id), self.cfg.explore_language.as_deref());
                if let Some(Loadable::Ready(list)) = self.streams.get(&key) {
                    protect_stream_avatars(list, protected);
                }
            }
            Page::Search(_) => {
                if let Loadable::Ready(list) = &self.search.1 {
                    for r in list {
                        protected.insert(r.id.clone());
                        protected.insert(r.broadcaster_login.to_lowercase());
                    }
                }
            }
            Page::Channel(login) => {
                protected.insert(login.to_lowercase());
                if let Some(Loadable::Ready(data)) = self.channel_pages.get(login) {
                    protected.insert(data.user.id.clone());
                    protected.insert(data.user.login.to_lowercase());
                }
            }
        }
    }

    pub(super) fn protected_streams(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        let lang = self.cfg.explore_language.as_deref();
        match &self.page {
            Page::Home | Page::Following | Page::Explore => {
                protected.insert(streams_cache_key(None, lang));
            }
            Page::Category { id, .. } => {
                protected.insert(streams_cache_key(Some(id), lang));
            }
            _ => {}
        }
        protected
    }

    pub(super) fn protected_channel_pages(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        if let Page::Channel(login) = &self.page {
            protected.insert(login.clone());
        }
        protected
    }

    pub(super) fn protected_about(&self) -> HashSet<String> {
        let mut protected = self.protected_channel_pages();
        for t in &self.tiles {
            if let Some(src) = &t.source {
                protected.insert(src.login().to_lowercase());
            }
        }
        protected
    }

    pub(super) fn protected_channel_badges(&self) -> HashSet<String> {
        let mut protected: HashSet<String> = self.chats.keys().cloned().collect();
        for t in &self.tiles {
            if let Some(login) = t.live_login() {
                protected.insert(login.to_lowercase());
            }
        }
        protected
    }

    pub(super) fn insert_avatar(&mut self, key: String, url: String) {
        let now = Instant::now();
        self.avatars.insert(key.clone(), url);
        self.avatars_cache.record(key, now);
    }

    pub(super) fn prune_avatars(&mut self) {
        if self.avatars.len() <= MAX_AVATAR_CACHE_ENTRIES {
            return;
        }
        let protected = self.protected_avatars();
        self.avatars_cache
            .evict_excess(&mut self.avatars, MAX_AVATAR_CACHE_ENTRIES, &protected);
        // El tipo de canal vive lo mismo que su avatar: así la caché no crece sin tope.
        let avatars = &self.avatars;
        self.broadcaster_types
            .retain(|login, _| avatars.contains_key(login));
    }

    // ------------------------------------------------------------ cargas en segundo plano

    pub fn poll_followed(&mut self, with_channels: bool) {
        let Some(session) = self.session() else {
            return;
        };
        let session_epoch = self.session_epoch;
        let user_id = session.user_id;
        self.followed_polled = Some(Instant::now());
        let need_channels = with_channels
            || self
                .followed_channels_polled
                .is_none_or(|t| t.elapsed() > Duration::from_secs(15 * 60));
        if need_channels {
            self.followed_channels_polled = Some(Instant::now());
        }
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        let known: HashSet<String> = self.avatars.keys().cloned().collect();
        self.bridge.spawn(async move {
            let live = h.followed_streams().await.map_err(|e| format!("{e:#}"));
            let channels = if need_channels {
                match h.followed_channels().await {
                    Ok(c) => Some(c),
                    Err(e) => {
                        log::warn!("canales seguidos: {e:#}");
                        None
                    }
                }
            } else {
                None
            };
            let ids = missing_avatar_ids(live.as_deref().ok(), channels.as_deref(), &known);
            b.send(Event::Followed {
                session_epoch,
                user_id,
                live,
                channels,
            });
            if !ids.is_empty()
                && let Ok(users) = h.users_by_id(&ids).await
            {
                b.send(Event::Users(users));
            }
        });
    }

    /// Pide los avatares de los canales que aún no tienen (una llamada por cada 100).
    pub(super) fn request_avatars(&mut self, ids: Vec<String>) {
        let mut ids: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.avatars.contains_key(id))
            .collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return;
        }
        // Marcador vacío para no repetir la petición mientras llega la respuesta.
        for id in &ids {
            self.insert_avatar(id.clone(), String::new());
        }
        self.prune_avatars();
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            match h.users_by_id(&ids).await {
                Ok(users) => b.send(Event::Users(users)),
                Err(e) => log::warn!("avatares: {e:#}"),
            }
        });
    }

    pub fn load_top_games(&mut self) {
        if self.home.top_games_refreshing {
            return;
        }
        if !matches!(self.top_games, Loadable::Ready(_)) {
            self.top_games = Loadable::Loading;
        }
        self.home.top_games_refreshing = true;
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let r = h.top_games(None).await.map_err(|e| format!("{e:#}"));
            b.send(Event::TopGames(r));
        });
    }

    pub fn load_streams(&mut self, key: String, game_id: Option<String>, language: Option<String>) {
        begin_load_entry(&mut self.streams, &mut self.streams_cache, &key);
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            // Los de una categoría traen cursor para pedir más al bajar.
            let result = match game_id.as_deref() {
                Some(id) => h.category_streams(id, language.as_deref(), None).await,
                None => h
                    .top_streams(None, language.as_deref())
                    .await
                    .map(helix::Paged::last),
            }
            .map_err(|e| format!("{e:#}"));
            b.send(Event::Streams { key, result });
        });
    }

    pub fn run_search(&mut self, query: String) {
        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.navigate(Page::Search(query.clone()));
        if !self.logged_in() {
            return;
        }
        self.search = (query.clone(), Loadable::Loading);
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = h
                .search_channels(&query)
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Search { query, result });
        });
    }

    pub fn load_channel_page(&mut self, login: String) {
        begin_load_entry(
            &mut self.channel_pages,
            &mut self.channel_pages_cache,
            &login,
        );
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = async {
                let user = h
                    .users_by_login(std::slice::from_ref(&login))
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("el canal «{login}» no existe"))?;
                let (stream, videos, clips) = tokio::join!(
                    h.streams_by_login(std::slice::from_ref(&login)),
                    h.videos(&user.id),
                    h.clips(&user.id)
                );
                Ok::<_, anyhow::Error>(ChannelPageData {
                    stream: stream.ok().and_then(|s| s.into_iter().next()),
                    videos: videos.unwrap_or_default(),
                    clips: clips.unwrap_or_default(),
                    user,
                })
            }
            .await
            .map_err(|e| format!("{e:#}"));
            b.send(Event::ChannelPage { login, result });
        });
    }

    /// Título, juego y espectadores de los canales que se están viendo (cada minuto).
    pub(super) fn poll_stream_info(&mut self) {
        if !self.logged_in() {
            return;
        }
        let logins: Vec<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.live_login().map(str::to_string))
            .collect();
        if logins.is_empty() {
            return;
        }
        self.stream_info_polled = Some(Instant::now());
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            if let Ok(streams) = h.streams_by_login(&logins).await {
                for login in logins {
                    let stream = streams
                        .iter()
                        .find(|s| s.user_login.eq_ignore_ascii_case(&login))
                        .cloned();
                    b.send(Event::StreamInfo { login, stream });
                }
            }
        });
    }

    pub(super) fn load_badges(&mut self, channel: Option<(String, String)>) {
        if !self.logged_in() {
            return;
        }
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let (sets, name) = match &channel {
                Some((login, id)) => (h.channel_badges(id).await, Some(login.clone())),
                None => (h.global_badges().await, None),
            };
            match sets {
                Ok(sets) => {
                    let mut map = BadgeMap::new();
                    for set in sets {
                        for v in set.versions {
                            map.insert((set.set_id.clone(), v.id), (v.image_url_1x, v.title));
                        }
                    }
                    b.send(Event::Badges { channel: name, map });
                }
                Err(e) => log::warn!("insignias: {e:#}"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn page_cache_ttl_expires_after_three_minutes() {
        /// Margen de un segundo antes y después del vencimiento para probar la frontera.
        const ONE_SECOND: std::time::Duration = std::time::Duration::from_secs(1);

        let t0 = std::time::Instant::now();
        let mut tracker = super::CacheTracker::default();
        assert!(tracker.is_stale("top", t0, super::PAGE_DATA_TTL));

        tracker.record("top", t0);
        assert!(
            !tracker.is_stale(
                "top",
                t0 + super::PAGE_DATA_TTL - ONE_SECOND,
                super::PAGE_DATA_TTL
            ),
            "antes de PAGE_DATA_TTL los datos siguen vigentes"
        );
        assert!(
            tracker.is_stale("top", t0 + super::PAGE_DATA_TTL, super::PAGE_DATA_TTL),
            "al alcanzar PAGE_DATA_TTL los datos deben caducar"
        );
        assert!(
            tracker.is_stale(
                "top",
                t0 + super::PAGE_DATA_TTL + ONE_SECOND,
                super::PAGE_DATA_TTL
            ),
            "pasado PAGE_DATA_TTL los datos siguen caducados"
        );
    }

    #[test]
    fn cache_eviction_removes_oldest_and_protects_active_keys() {
        /// Entradas adicionales por encima del tope para forzar expulsión.
        const EXTRA_ENTRIES: usize = 5;
        /// Separación temporal artificial entre entradas consecutivas.
        const STEP: std::time::Duration = std::time::Duration::from_secs(1);

        let t0 = std::time::Instant::now();
        let mut map = std::collections::HashMap::new();
        let mut tracker = super::CacheTracker::default();
        let total = super::MAX_APP_CACHE_ENTRIES + EXTRA_ENTRIES;
        for i in 0..total {
            let key = format!("clave_{i}");
            let at = t0 + STEP * (i as u32);
            map.insert(key.clone(), i);
            tracker.record(key, at);
        }

        let protected =
            std::collections::HashSet::from(["clave_0".to_string(), "clave_1".to_string()]);
        let evicted = tracker.evict_excess(&mut map, super::MAX_APP_CACHE_ENTRIES, &protected);

        assert_eq!(evicted, EXTRA_ENTRIES);
        assert_eq!(map.len(), super::MAX_APP_CACHE_ENTRIES);
        assert!(
            map.contains_key("clave_0") && map.contains_key("clave_1"),
            "las claves protegidas deben conservarse aunque sean las más antiguas"
        );
        for i in 2..(2 + EXTRA_ENTRIES) {
            let key = format!("clave_{i}");
            assert!(
                !map.contains_key(&key),
                "la entrada más antigua no protegida ({key}) debía expulsarse"
            );
        }
        assert!(
            map.contains_key(&format!("clave_{}", total - 1)),
            "la entrada más reciente debe conservarse"
        );
    }

    fn record_avatar_pair(
        avatars: &mut std::collections::HashMap<String, String>,
        tracker: &mut super::CacheTracker,
        t0: std::time::Instant,
        tick: &mut u32,
        id: &str,
        login: &str,
    ) {
        /// Separación temporal artificial entre inserciones de prueba.
        const STEP: std::time::Duration = std::time::Duration::from_secs(1);
        let url = format!("https://img/{id}.png");
        avatars.insert(id.to_string(), url.clone());
        tracker.record(id.to_string(), t0 + STEP * *tick);
        *tick += 1;
        avatars.insert(login.to_string(), url);
        tracker.record(login.to_string(), t0 + STEP * *tick);
        *tick += 1;
    }

    fn sample_followed_and_visible(
        avatars: &mut std::collections::HashMap<String, String>,
        tracker: &mut super::CacheTracker,
        t0: std::time::Instant,
        followed_n: usize,
        visible_n: usize,
    ) -> (
        Vec<crate::helix::FollowedChannel>,
        Vec<crate::helix::Stream>,
        u32,
    ) {
        let mut tick = 0u32;
        let followed = (0..followed_n)
            .map(|i| {
                let (id, login) = (format!("f_id_{i}"), format!("seguido_{i}"));
                record_avatar_pair(avatars, tracker, t0, &mut tick, &id, &login);
                crate::helix::FollowedChannel {
                    broadcaster_id: id,
                    broadcaster_login: login.clone(),
                    broadcaster_name: login,
                }
            })
            .collect();
        let visible = (0..visible_n)
            .map(|i| {
                let (id, login) = (format!("v_id_{i}"), format!("visible_{i}"));
                record_avatar_pair(avatars, tracker, t0, &mut tick, &id, &login);
                crate::helix::Stream {
                    user_id: id,
                    user_login: login.clone(),
                    user_name: login,
                    game_id: String::new(),
                    game_name: String::new(),
                    title: String::new(),
                    viewer_count: 0,
                    started_at: String::new(),
                    thumbnail_url: String::new(),
                    tags: Vec::new(),
                }
            })
            .collect();
        (followed, visible, tick)
    }

    #[test]
    fn avatar_cache_protects_thousand_followed_and_visible_grid() {
        /// Número de canales seguidos (2 claves cada uno: identificador y login).
        const FOLLOWED_COUNT: usize = 1000;
        /// Rejilla de directos visibles en la página actual.
        const VISIBLE_STREAMS: usize = 100;
        /// Entradas sobrantes que deben expulsarse al superar el tope.
        const EXTRA_UNPROTECTED: usize = 500;
        /// Separación temporal artificial entre inserciones.
        const STEP: std::time::Duration = std::time::Duration::from_secs(1);

        let t0 = std::time::Instant::now();
        let mut avatars = std::collections::HashMap::new();
        let mut tracker = super::CacheTracker::default();
        let (followed, visible, mut tick) = sample_followed_and_visible(
            &mut avatars,
            &mut tracker,
            t0,
            FOLLOWED_COUNT,
            VISIBLE_STREAMS,
        );
        for i in 0..EXTRA_UNPROTECTED {
            let key = format!("viejo_{i}");
            avatars.insert(key.clone(), format!("https://img/{key}.png"));
            tracker.record(key, t0 + STEP * tick);
            tick += 1;
        }
        let mut protected = std::collections::HashSet::new();
        super::protect_followed_avatars(&followed, &mut protected);
        super::protect_stream_avatars(&visible, &mut protected);

        let evicted =
            tracker.evict_excess(&mut avatars, super::MAX_AVATAR_CACHE_ENTRIES, &protected);
        assert!(evicted > 0, "debe expulsar el exceso no protegido");
        assert_eq!(avatars.len(), super::MAX_AVATAR_CACHE_ENTRIES);
        assert!(
            followed
                .iter()
                .all(|c| avatars.contains_key(&c.broadcaster_id)
                    && avatars.contains_key(&c.broadcaster_login)),
            "no debe expulsar ningún avatar de un canal seguido"
        );
        assert!(
            visible
                .iter()
                .all(|s| avatars.contains_key(&s.user_id) && avatars.contains_key(&s.user_login)),
            "no debe expulsar ningún avatar visible en pantalla"
        );
    }

    #[test]
    fn background_ttl_refresh_preserves_previous_ready_data() {
        /// Margen de un segundo pasado `PAGE_DATA_TTL`.
        const ONE_SECOND: std::time::Duration = std::time::Duration::from_secs(1);

        let t0 = std::time::Instant::now();
        let mut map: std::collections::HashMap<String, super::Loadable<Vec<&str>>> =
            std::collections::HashMap::new();
        let mut tracker = super::CacheTracker::default();

        map.insert("top".into(), super::Loadable::Ready(vec!["anterior"]));
        tracker.record("top", t0);

        let expired_at = t0 + super::PAGE_DATA_TTL + ONE_SECOND;
        assert!(super::should_reload_entry(
            map.get("top"),
            &tracker,
            "top",
            expired_at,
            super::PAGE_DATA_TTL
        ));

        super::begin_load_entry(&mut map, &mut tracker, "top");
        assert!(
            matches!(map.get("top"), Some(super::Loadable::Ready(v)) if v == &vec!["anterior"]),
            "al refrescar por TTL debe conservar los datos anteriores en vez de mostrar Loading"
        );
        assert!(
            !super::should_reload_entry(
                map.get("top"),
                &tracker,
                "top",
                expired_at,
                super::PAGE_DATA_TTL
            ),
            "mientras el refresco está en curso no debe lanzar peticiones duplicadas"
        );

        map.insert("top".into(), super::Loadable::Ready(vec!["nuevo"]));
        tracker.record("top", expired_at);
        assert!(!super::should_reload_entry(
            map.get("top"),
            &tracker,
            "top",
            expired_at + ONE_SECOND,
            super::PAGE_DATA_TTL
        ));
    }

    #[test]
    fn streams_cache_key_combines_game_and_language() {
        assert_eq!(super::streams_cache_key(None, None), "top");
        assert_eq!(super::streams_cache_key(None, Some("es")), "top:es");
        assert_eq!(super::streams_cache_key(Some("123"), None), "123");
        assert_eq!(super::streams_cache_key(Some("123"), Some("es")), "123:es");
        assert_eq!(super::streams_cache_key(None, Some("")), "top");
        assert_eq!(super::streams_cache_key(Some("123"), Some("  ")), "123");
    }

    #[test]
    fn navigation_evicts_thumbnails_and_box_art_only_on_watch_and_fullscreen() {
        use crate::app::Page;
        use crate::app::chat_pause::test_support::test_app;
        use crate::images::ImgKind;

        let mut app = test_app();
        app.page = Page::Following;
        let seed_all = |app: &mut super::super::App| {
            app.images
                .seed_test_image("https://cdn/thumb.jpg", ImgKind::Thumbnail, 384, 216);
            app.images
                .seed_test_image("https://cdn/box.jpg", ImgKind::BoxArt, 188, 250);
            app.images
                .seed_test_image("https://cdn/av.png", ImgKind::Avatar, 64, 64);
            app.images
                .seed_test_image("https://cdn/avl.png", ImgKind::AvatarLarge, 96, 96);
            app.images
                .seed_test_image("https://cdn/emote.png", ImgKind::Emote, 32, 32);
            app.images
                .seed_test_image("https://cdn/badge.png", ImgKind::Badge, 18, 18);
        };

        seed_all(&mut app);
        for page in [Page::Home, Page::Explore, Page::Following] {
            app.navigate(page);
            assert!(
                app.images
                    .contains_test_image("https://cdn/thumb.jpg", ImgKind::Thumbnail),
                "navegar entre páginas no debe purgar miniaturas"
            );
            assert!(
                app.images
                    .contains_test_image("https://cdn/box.jpg", ImgKind::BoxArt),
                "navegar entre páginas no debe purgar carátulas"
            );
        }

        app.navigate(Page::Watch);
        assert!(
            !app.images
                .contains_test_image("https://cdn/thumb.jpg", ImgKind::Thumbnail),
            "entrar en Watch debe purgar miniaturas"
        );
        assert!(
            !app.images
                .contains_test_image("https://cdn/box.jpg", ImgKind::BoxArt),
            "entrar en Watch debe purgar carátulas"
        );
        assert!(
            app.images
                .contains_test_image("https://cdn/av.png", ImgKind::Avatar)
        );
        assert!(
            app.images
                .contains_test_image("https://cdn/avl.png", ImgKind::AvatarLarge)
        );
        assert!(
            app.images
                .contains_test_image("https://cdn/emote.png", ImgKind::Emote)
        );
        assert!(
            app.images
                .contains_test_image("https://cdn/badge.png", ImgKind::Badge)
        );

        // Estando ya en Watch, activar pantalla completa también debe purgar miniaturas y carátulas.
        seed_all(&mut app);
        let ctx = app.bridge.ctx.clone();
        app.toggle_fullscreen(&ctx);
        assert!(app.fullscreen);
        assert!(
            !app.images
                .contains_test_image("https://cdn/thumb.jpg", ImgKind::Thumbnail)
        );
        assert!(
            !app.images
                .contains_test_image("https://cdn/box.jpg", ImgKind::BoxArt)
        );
        assert!(
            app.images
                .contains_test_image("https://cdn/avl.png", ImgKind::AvatarLarge)
        );
    }
}
