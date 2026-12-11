//! Mensajes entre tareas en segundo plano e interfaz, puente `Bridge`, despachador de eventos y alertas.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use eframe::egui;

use super::categories::CategoriesEvent;
use super::following_extra::FollowingExtraEvent;
use super::home::HomeEvent;
use super::install_ui::InstallEvent;
use super::updates::UpdateEvent;
use super::{
    App, BadgeMap, ChannelPageData, DesktopCmd, Loadable, Page, PlayerEv, feeds, search_suggest,
    session, user_card,
};
use crate::alerts::{self, LiveSnapshot};
use crate::auth::{self, DeviceCode, Session};
use crate::chat::{self, ChatEvent};
use crate::config::MAX_FAVORITE_CHANNELS;
use crate::emotes::EmoteMap;
use crate::helix;

/// Resultado de alternar un canal en la lista de favoritos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FavoriteToggle {
    Added,
    Removed,
    LimitReached,
    Ignored,
}

/// Comprueba si `login` está en `favorites` sin distinguir mayúsculas ni minúsculas.
pub(super) fn is_favorite(login: &str, favorites: &[String]) -> bool {
    let login = login.trim();
    !login.is_empty() && favorites.iter().any(|f| f.eq_ignore_ascii_case(login))
}

/// Ordena los directos seguidos poniendo arriba los favoritos y manteniendo en ambos grupos
/// el orden descendente por espectadores.
pub(super) fn sort_followed_live(streams: &mut [helix::Stream], favorites: &[String]) {
    streams.sort_by_key(|s| {
        (
            !is_favorite(&s.user_login, favorites),
            std::cmp::Reverse(s.viewer_count),
        )
    });
}

/// Añade o quita `login` de `favorites` (respetando `MAX_FAVORITE_CHANNELS`) y reordena `streams`.
pub(super) fn toggle_favorite_in(
    favorites: &mut Vec<String>,
    streams: &mut [helix::Stream],
    login: &str,
) -> FavoriteToggle {
    let norm = login.trim().to_lowercase();
    if norm.is_empty() {
        return FavoriteToggle::Ignored;
    }
    if let Some(pos) = favorites.iter().position(|f| f.eq_ignore_ascii_case(&norm)) {
        favorites.remove(pos);
        sort_followed_live(streams, favorites);
        return FavoriteToggle::Removed;
    }
    if favorites.len() >= MAX_FAVORITE_CHANNELS {
        return FavoriteToggle::LimitReached;
    }
    favorites.push(norm);
    sort_followed_live(streams, favorites);
    FavoriteToggle::Added
}

pub enum AuthEvent {
    Code {
        attempt: u64,
        code: DeviceCode,
    },
    Done {
        attempt: u64,
        result: Result<Session, String>,
    },
    Restored {
        expected_version: u64,
        outcome: auth::RestoreOutcome,
    },
}

/// Mensajes de las tareas en segundo plano hacia la interfaz.
pub enum Event {
    Auth(AuthEvent),
    Followed {
        session_epoch: u64,
        user_id: String,
        live: Result<Vec<helix::Stream>, String>,
        channels: Option<Vec<helix::FollowedChannel>>,
    },
    Users(Vec<helix::User>),
    /// Falló el lote de usuarios que pidió la franja de información para estos logins.
    ChannelUsersFailed(Vec<String>),
    /// Mensajes recientes de un chat recién abierto.
    ChatHistory(String, Vec<chat::ChatLine>),
    /// Emotes de Twitch que la cuenta puede usar en un canal.
    TwitchEmotes(String, Vec<helix::TwitchEmote>),
    /// Datos de la sección «Acerca de» de un canal.
    About(String, Result<crate::channel_about::ChannelAbout, String>),
    TopGames(Result<helix::Paged<helix::Game>, String>),
    Streams {
        key: String,
        result: Result<helix::Paged<helix::Stream>, String>,
    },
    /// Búsqueda de categorías y páginas siguientes de categorías y de sus directos.
    Categories(CategoriesEvent),
    Search {
        query: String,
        result: Result<Vec<helix::ChannelResult>, String>,
    },
    /// Sugerencias del buscador de arriba para el texto `query`.
    SearchSuggestions {
        query: String,
        result: Result<Vec<search_suggest::Suggestion>, String>,
    },
    ChannelPage {
        login: String,
        result: Result<ChannelPageData, String>,
    },
    StreamInfo {
        login: String,
        stream: Option<helix::Stream>,
    },
    Badges {
        channel: Option<String>,
        map: BadgeMap,
    },
    Emotes {
        channel: Option<String>,
        map: EmoteMap,
    },
    Chat(ChatEvent),
    /// Ratón sobre la ventana de un vídeo.
    VideoMouse(crate::win::RawHwnd, crate::win::VideoMouse),
    /// Acciones concretas de la capa de controles superpuesta sobre el vídeo.
    Overlay(crate::overlay_win::OverlayAction),
    /// Datos de la tarjeta de usuario abierta en un chat.
    UserCard {
        channel: String,
        login: String,
        info: user_card::CardInfo,
    },
    Player {
        tile: u64,
        ev: PlayerEv,
    },
    PlayerSwap {
        tile: u64,
        swap_id: u64,
        ev: PlayerEv,
    },
    PlayerSwapTimeout {
        tile: u64,
        swap_id: u64,
    },
    /// Bandeja, notificaciones pulsadas, otra instancia o teclas multimedia.
    Desktop(DesktopCmd),
    /// Resultado en segundo plano de `mpv --list-options` para `--media-controls`.
    MpvMediaControls {
        exe: PathBuf,
        supported: bool,
    },
    /// Estado y progreso de la comprobación o descarga de actualizaciones.
    Update(UpdateEvent),
    /// Instalar Purpura, instalar Streamlink y mpv con winget y desinstalar.
    Install(InstallEvent),
    /// Eventos en segundo plano de la página de Inicio y recomendados.
    Home(HomeEvent),
    /// Eventos en segundo plano de las secciones ampliadas de Siguiendo.
    FollowingExtra(FollowingExtraEvent),
}

/// Puente entre las tareas de tokio y la interfaz.
#[derive(Clone)]
pub struct Bridge {
    pub rt: tokio::runtime::Handle,
    pub(super) tx: Sender<Event>,
    pub(super) ctx: egui::Context,
}

impl Bridge {
    pub fn send(&self, ev: Event) {
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
    }

    /// Para eventos frecuentes (mensajes de chat): agrupa repintados a ~8 por segundo.
    pub fn send_lazy(&self, ev: Event) {
        let _ = self.tx.send(ev);
        self.ctx.request_repaint_after(Duration::from_millis(120));
    }

    pub fn spawn(&self, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        self.rt.spawn(fut);
    }
}

impl App {
    pub(super) fn is_favorite(&self, login: &str) -> bool {
        is_favorite(login, &self.cfg.favorite_channels)
    }

    pub(super) fn toggle_favorite(&mut self, login: &str) {
        match toggle_favorite_in(
            &mut self.cfg.favorite_channels,
            &mut self.followed_live,
            login,
        ) {
            FavoriteToggle::Added | FavoriteToggle::Removed => {
                self.followed_live_ver = self.followed_live_ver.wrapping_add(1);
                self.mark_dirty();
            }
            FavoriteToggle::LimitReached => {
                self.notice("Máximo 50 canales favoritos.");
            }
            FavoriteToggle::Ignored => {}
        }
    }

    pub(super) fn handle_event(&mut self, ev: Event) {
        match ev {
            Event::Auth(a) => self.handle_auth(a),
            Event::Desktop(cmd) => self.handle_desktop(cmd),
            Event::MpvMediaControls { exe, supported } => {
                if !self.tools.apply_mpv_media_controls(&exe, supported) {
                    log::debug!(
                        "resultado obsoleto de mpv --list-options ignorado ({})",
                        exe.display()
                    );
                }
            }
            Event::Followed {
                session_epoch,
                user_id,
                live,
                channels,
            } => self.handle_followed_loaded(session_epoch, &user_id, live, channels),
            Event::ChatHistory(login, lines) => self.insert_history(&login, lines),
            Event::About(login, result) => self.handle_about_loaded(login, result),
            Event::TwitchEmotes(login, list) => {
                if let Some(chat) = self.chats.get_mut(&login) {
                    chat.twitch_emotes = list;
                    chat.twitch_emotes_ver = chat.twitch_emotes_ver.wrapping_add(1);
                }
            }
            Event::VideoMouse(host, gesture) => {
                if let Some(idx) = self.tiles.iter().position(|t| t.host() == host) {
                    let ctx = self.bridge.ctx.clone();
                    self.video_gesture(idx, gesture, &ctx);
                }
            }
            Event::Overlay(action) => self.handle_overlay_action(action),
            Event::UserCard {
                channel,
                login,
                info,
            } => {
                if let Some(u) = &info.user {
                    self.insert_avatar(u.login.to_lowercase(), u.profile_image_url.clone());
                    self.prune_avatars();
                }
                let card = self
                    .chats
                    .get_mut(&channel)
                    .and_then(|c| c.user_card.as_mut())
                    .filter(|c| c.login == login);
                if let Some(card) = card {
                    card.apply(info);
                }
            }
            Event::Users(users) => self.handle_users_loaded(users),
            Event::ChannelUsersFailed(logins) => self.handle_channel_users_failed(logins),
            Event::TopGames(r) => {
                self.home.top_games_refreshing = false;
                match r {
                    Ok(page) => {
                        self.categories.top_loaded(page.next);
                        self.top_games = Loadable::Ready(page.items);
                        self.home.top_games_at = Some(Instant::now());
                    }
                    Err(e) => {
                        if matches!(self.top_games, Loadable::Ready(_)) {
                            log::warn!("refresco de categorías populares falló: {e}");
                        } else {
                            self.top_games = Loadable::Failed(e);
                        }
                    }
                }
            }
            Event::Streams { key, result } => self.handle_streams_loaded(key, result),
            Event::Categories(ev) => self.handle_categories_event(ev),
            Event::Search { query, result } => {
                if self.search.0 == query {
                    self.search.1 = match result {
                        Ok(r) => Loadable::Ready(helix::rank_search(r, &query)),
                        Err(e) => Loadable::Failed(e),
                    };
                }
            }
            Event::SearchSuggestions { query, result } => {
                self.handle_search_suggestions(query, result)
            }
            Event::ChannelPage { login, result } => self.handle_channel_page_loaded(login, result),
            Event::StreamInfo { login, stream } => match stream {
                Some(s) => {
                    self.stream_info.insert(login, s);
                }
                None => {
                    self.stream_info.remove(&login);
                }
            },
            Event::Badges { channel, map } => self.handle_badges_loaded(channel, map),
            Event::Emotes { channel, map } => self.handle_emotes_loaded(channel, map),
            Event::Chat(ev) => self.handle_chat(ev),
            Event::Player { tile, ev } => self.handle_player(tile, ev),
            Event::PlayerSwap { tile, swap_id, ev } => {
                self.handle_player_swap(tile, swap_id, ev);
            }
            Event::PlayerSwapTimeout { tile, swap_id } => {
                self.handle_player_swap_timeout(tile, swap_id);
            }
            Event::Update(ev) => self.handle_update_event(ev),
            Event::Install(ev) => self.handle_install_event(ev),
            Event::Home(ev) => self.handle_home_event(ev),
            Event::FollowingExtra(ev) => self.handle_following_extra_event(ev),
        }
    }

    fn handle_emotes_loaded(&mut self, channel: Option<String>, map: EmoteMap) {
        match channel {
            Some(c) => {
                if let Some(chat) = self.chats.get_mut(&c) {
                    chat.emotes = map;
                    chat.emotes_ver = chat.emotes_ver.wrapping_add(1);
                }
                self.retokenize(Some(&c));
            }
            None => {
                self.global_emotes = map;
                self.global_emotes_ver = self.global_emotes_ver.wrapping_add(1);
                self.retokenize(None);
            }
        }
    }

    fn handle_followed_loaded(
        &mut self,
        session_epoch: u64,
        user_id: &str,
        live: Result<Vec<helix::Stream>, String>,
        channels: Option<Vec<helix::FollowedChannel>>,
    ) {
        let current_user = self.session().map(|s| s.user_id);
        if !session::followed_matches_session(
            session_epoch,
            self.session_epoch,
            user_id,
            current_user.as_deref(),
        ) {
            log::debug!(
                "respuesta tardía de canales seguidos descartada (época {session_epoch} != {})",
                self.session_epoch
            );
            return;
        }
        let live_ok = live.is_ok();
        match live {
            Ok(live) => {
                self.followed_error = None;
                self.check_alerts(&live);
                self.followed_live = live;
                sort_followed_live(&mut self.followed_live, &self.cfg.favorite_channels);
                self.followed_live_ver = self.followed_live_ver.wrapping_add(1);
            }
            Err(e) => self.followed_error = Some(e),
        }
        if let Some(mut c) = channels {
            c.sort_by_key(|c| c.broadcaster_name.to_lowercase());
            self.followed = c;
            self.followed_ver = self.followed_ver.wrapping_add(1);
        }
        self.home
            .purge_followed_recommendations(&self.followed, &self.followed_live);
        let forced_recommended = self.handle_following_extra_followed(live_ok);
        if !forced_recommended
            && (self.page == Page::Home
                || (self.page == Page::Following && self.following_extra.recommended_visible))
        {
            self.ensure_home_recommendations_loaded(Instant::now());
        }
    }

    fn handle_users_loaded(&mut self, users: Vec<helix::User>) {
        for u in users {
            let login = u.login.to_lowercase();
            self.broadcaster_types
                .insert(login.clone(), u.broadcaster_type);
            self.insert_avatar(u.id, u.profile_image_url.clone());
            self.insert_avatar(login, u.profile_image_url);
        }
        self.prune_avatars();
    }

    fn handle_streams_loaded(
        &mut self,
        key: String,
        result: Result<helix::Paged<helix::Stream>, String>,
    ) {
        match result {
            Ok(page) => {
                self.categories.streams_loaded(&key, page.next);
                let list = page.items;
                self.request_avatars(list.iter().map(|s| s.user_id.clone()).collect());
                self.streams.insert(key.clone(), Loadable::Ready(list));
                self.streams_cache.record(key, Instant::now());
            }
            Err(e) => {
                self.streams_cache.clear_refreshing(&key);
                if matches!(self.streams.get(&key), Some(Loadable::Ready(_))) {
                    log::warn!("refresco de directos «{key}» falló: {e}");
                } else {
                    self.streams.insert(key, Loadable::Failed(e));
                }
            }
        }
        let protected = self.protected_streams();
        self.streams_cache.evict_excess(
            &mut self.streams,
            feeds::MAX_APP_CACHE_ENTRIES,
            &protected,
        );
        self.categories.retain_streams(&self.streams);
    }

    fn handle_channel_page_loaded(
        &mut self,
        login: String,
        result: Result<ChannelPageData, String>,
    ) {
        match result {
            Ok(data) => {
                self.broadcaster_types
                    .insert(login.clone(), data.user.broadcaster_type.clone());
                self.insert_avatar(login.clone(), data.user.profile_image_url.clone());
                self.prune_avatars();
                self.channel_pages
                    .insert(login.clone(), Loadable::Ready(data));
                self.channel_pages_cache.record(login, Instant::now());
            }
            Err(e) => {
                self.channel_pages_cache.clear_refreshing(&login);
                if matches!(self.channel_pages.get(&login), Some(Loadable::Ready(_))) {
                    log::warn!("refresco de página del canal «{login}» falló: {e}");
                } else {
                    self.channel_pages.insert(login, Loadable::Failed(e));
                }
            }
        }
        let protected = self.protected_channel_pages();
        self.channel_pages_cache.evict_excess(
            &mut self.channel_pages,
            feeds::MAX_APP_CACHE_ENTRIES,
            &protected,
        );
    }

    fn handle_about_loaded(
        &mut self,
        login: String,
        result: Result<crate::channel_about::ChannelAbout, String>,
    ) {
        match result {
            Ok(data) => {
                self.about_loaded(login.clone(), Ok(data));
                self.about_cache.record(login, Instant::now());
            }
            Err(e) => {
                self.about_cache.clear_refreshing(&login);
                if matches!(self.about.get(&login), Some(Loadable::Ready(_))) {
                    log::warn!("refresco de «Acerca de» de «{login}» falló: {e}");
                } else {
                    self.about_loaded(login, Err(e));
                }
            }
        }
        let protected = self.protected_about();
        self.about_cache
            .evict_excess(&mut self.about, feeds::MAX_APP_CACHE_ENTRIES, &protected);
    }

    fn handle_badges_loaded(&mut self, channel: Option<String>, map: BadgeMap) {
        match channel {
            Some(c) => {
                self.channel_badges.insert(c.clone(), map);
                self.channel_badges_cache.record(c, Instant::now());
                let protected = self.protected_channel_badges();
                self.channel_badges_cache.evict_excess(
                    &mut self.channel_badges,
                    feeds::MAX_APP_CACHE_ENTRIES,
                    &protected,
                );
            }
            None => self.global_badges = map,
        }
    }

    fn check_alerts(&mut self, live: &[helix::Stream]) {
        let snapshots: Vec<LiveSnapshot> = live
            .iter()
            .map(|s| LiveSnapshot {
                login: s.user_login.clone(),
                display_name: s.user_name.clone(),
                game: s.game_name.clone(),
                title: s.title.clone(),
                started_at: s.started_at.clone(),
            })
            .collect();
        let prefs = alerts::AlertPrefs {
            notifications: self.cfg.notifications,
            notify_all_live: self.cfg.notify_all_live,
            muted_channels: &self.cfg.muted_channels,
            rules: &self.cfg.alert_rules,
        };
        for alert in self
            .alert_state
            .evaluate(&snapshots, &prefs, Instant::now())
        {
            // Avatar del canal si ya está en la caché; pulsar el aviso abre el directo.
            let image = self
                .avatars
                .get(&alert.login)
                .map(|url| crate::images::disk_path(url));
            crate::notify::show(crate::notify::Note {
                action: Some(crate::notify::Action::OpenLive(alert.login).encode()),
                title: alert.title,
                body: alert.body,
                image,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(login: &str, viewers: u64) -> helix::Stream {
        helix::Stream {
            user_id: format!("id-{login}"),
            user_login: login.into(),
            user_name: login.into(),
            game_id: String::new(),
            game_name: String::new(),
            title: String::new(),
            viewer_count: viewers,
            started_at: String::new(),
            thumbnail_url: String::new(),
            tags: Vec::new(),
        }
    }

    fn logins(streams: &[helix::Stream]) -> Vec<&str> {
        streams.iter().map(|s| s.user_login.as_str()).collect()
    }

    #[test]
    fn sort_followed_live_puts_favorites_first_and_preserves_viewer_order() {
        let mut streams = vec![
            stream("masivo", 15_000),
            stream("fav_peque", 300),
            stream("medio", 4_000),
            stream("Fav_Grande", 2_500),
            stream("peque", 120),
        ];
        let favorites = vec!["fav_peque".to_string(), "fav_grande".to_string()];

        sort_followed_live(&mut streams, &favorites);

        assert_eq!(
            logins(&streams),
            vec!["Fav_Grande", "fav_peque", "masivo", "medio", "peque"]
        );
    }

    #[test]
    fn sort_followed_live_promotes_on_mark_and_restores_exact_position_on_unmark() {
        let mut streams = vec![
            stream("uno", 9_000),
            stream("dos", 5_000),
            stream("tres", 1_200),
            stream("cuatro", 400),
        ];
        let mut favorites: Vec<String> = Vec::new();
        sort_followed_live(&mut streams, &favorites);
        assert_eq!(logins(&streams), vec!["uno", "dos", "tres", "cuatro"]);

        // Marcar un canal con menos espectadores lo sube arriba del todo.
        favorites.push("tres".to_string());
        sort_followed_live(&mut streams, &favorites);
        assert_eq!(logins(&streams), vec!["tres", "uno", "dos", "cuatro"]);

        // Desmarcarlo lo devuelve al instante a su posición exacta por espectadores.
        favorites.clear();
        sort_followed_live(&mut streams, &favorites);
        assert_eq!(logins(&streams), vec!["uno", "dos", "tres", "cuatro"]);
    }

    #[test]
    fn toggle_favorite_in_normalizes_resorts_and_enforces_limit() {
        let mut streams = vec![
            stream("grande", 8_000),
            stream("mediano", 2_000),
            stream("chico", 150),
        ];
        let mut favorites = Vec::new();

        assert_eq!(
            toggle_favorite_in(&mut favorites, &mut streams, "   "),
            FavoriteToggle::Ignored
        );
        assert_eq!(
            toggle_favorite_in(&mut favorites, &mut streams, "  Chico "),
            FavoriteToggle::Added
        );
        assert_eq!(favorites, vec!["chico".to_string()]);
        assert_eq!(logins(&streams), vec!["chico", "grande", "mediano"]);

        // Quitar con distintas mayúsculas elimina y devuelve al orden por espectadores.
        assert_eq!(
            toggle_favorite_in(&mut favorites, &mut streams, "CHICO"),
            FavoriteToggle::Removed
        );
        assert!(favorites.is_empty());
        assert_eq!(logins(&streams), vec!["grande", "mediano", "chico"]);

        // Llenar hasta MAX_FAVORITE_CHANNELS bloquea el siguiente añadido.
        for i in 0..MAX_FAVORITE_CHANNELS {
            assert_eq!(
                toggle_favorite_in(&mut favorites, &mut streams, &format!("fav_{i}")),
                FavoriteToggle::Added
            );
        }
        assert_eq!(favorites.len(), MAX_FAVORITE_CHANNELS);
        assert_eq!(
            toggle_favorite_in(&mut favorites, &mut streams, "uno_mas"),
            FavoriteToggle::LimitReached
        );
        assert_eq!(favorites.len(), MAX_FAVORITE_CHANNELS);
        assert!(!is_favorite("uno_mas", &favorites));
    }
}
