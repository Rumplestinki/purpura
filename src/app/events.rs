//! Mensajes entre tareas en segundo plano e interfaz, puente `Bridge`, despachador de eventos y alertas.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use eframe::egui;

use super::{
    App, BadgeMap, ChannelPageData, DesktopCmd, Loadable, PlayerEv, feeds, session, user_card,
};
use crate::alerts::{self, LiveSnapshot};
use crate::auth::{self, DeviceCode, Session};
use crate::chat::{self, ChatEvent};
use crate::emotes::EmoteMap;
use crate::helix;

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
    /// Mensajes recientes de un chat recién abierto.
    ChatHistory(String, Vec<chat::ChatLine>),
    /// Emotes de Twitch que la cuenta puede usar en un canal.
    TwitchEmotes(String, Vec<helix::TwitchEmote>),
    /// Datos de la sección «Acerca de» de un canal.
    About(String, Result<crate::channel_about::ChannelAbout, String>),
    TopGames(Result<Vec<helix::Game>, String>),
    Streams {
        key: String,
        result: Result<Vec<helix::Stream>, String>,
    },
    Search {
        query: String,
        result: Result<Vec<helix::ChannelResult>, String>,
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
    /// Bandeja, notificaciones pulsadas, otra instancia o teclas multimedia.
    Desktop(DesktopCmd),
    /// Resultado en segundo plano de `mpv --list-options` para `--media-controls`.
    MpvMediaControls {
        exe: PathBuf,
        supported: bool,
    },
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
            Event::TopGames(r) => {
                self.top_games = match r {
                    Ok(g) => Loadable::Ready(g),
                    Err(e) => Loadable::Failed(e),
                }
            }
            Event::Streams { key, result } => self.handle_streams_loaded(key, result),
            Event::Search { query, result } => {
                if self.search.0 == query {
                    self.search.1 = match result {
                        Ok(r) => Loadable::Ready(helix::rank_search(r, &query)),
                        Err(e) => Loadable::Failed(e),
                    };
                }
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
            Event::Emotes { channel, map } => match channel {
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
            },
            Event::Chat(ev) => self.handle_chat(ev),
            Event::Player { tile, ev } => self.handle_player(tile, ev),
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
        match live {
            Ok(live) => {
                self.followed_error = None;
                self.check_alerts(&live);
                self.followed_live = live;
                self.followed_live
                    .sort_by_key(|s| std::cmp::Reverse(s.viewer_count));
                self.followed_live_ver = self.followed_live_ver.wrapping_add(1);
            }
            Err(e) => self.followed_error = Some(e),
        }
        if let Some(mut c) = channels {
            c.sort_by_key(|c| c.broadcaster_name.to_lowercase());
            self.followed = c;
            self.followed_ver = self.followed_ver.wrapping_add(1);
        }
    }

    fn handle_users_loaded(&mut self, users: Vec<helix::User>) {
        for u in users {
            self.insert_avatar(u.id, u.profile_image_url.clone());
            self.insert_avatar(u.login.to_lowercase(), u.profile_image_url);
        }
        self.prune_avatars();
    }

    fn handle_streams_loaded(&mut self, key: String, result: Result<Vec<helix::Stream>, String>) {
        match result {
            Ok(list) => {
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
    }

    fn handle_channel_page_loaded(
        &mut self,
        login: String,
        result: Result<ChannelPageData, String>,
    ) {
        match result {
            Ok(data) => {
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
