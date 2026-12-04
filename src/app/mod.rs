//! Interfaz principal (egui). El estado vive aquí; las vistas están en los submódulos.

mod about;
mod background;
mod browse;
mod chat_list;
mod chat_store;
mod chat_view;
mod controls;
mod emote_picker;
mod feeds;
mod layout;
mod media_keys;
mod mini;
mod moderation;
mod modes;
mod mosaic;
mod park;
mod player;
mod power;
mod rail;
mod session;
mod settings;
mod style;
mod tray;
mod user_card;
mod widgets;

pub use background::Cmd as DesktopCmd;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::alerts::{self, LiveSnapshot};
use crate::auth::{self, DeviceCode, Session, SessionStore};
use crate::chat::{self, ChatCmd, ChatEvent};
use crate::config::Config;
use crate::emotes::{self, EmoteMap};
use crate::helix::{self, Helix};
use crate::images::ImageCache;
use crate::win::RawHwnd;

pub use player::{PlayerEv, Tile, parse_channel};

/// Clave (conjunto, versión) -> (url de la imagen, título).
pub type BadgeMap = HashMap<(String, String), (String, String)>;

#[derive(Debug, Clone, PartialEq)]
pub enum Page {
    Following,
    Explore,
    Category { id: String, name: String },
    Search(String),
    Channel(String),
    Watch,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExploreTab {
    Categories,
    Streams,
}

/// Dato que se carga en segundo plano.
#[derive(Debug, Clone, Default)]
pub enum Loadable<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Loadable<T> {
    pub fn is_idle(&self) -> bool {
        matches!(self, Loadable::Idle)
    }
}

#[derive(Debug, Clone)]
pub struct ChannelPageData {
    pub user: helix::User,
    pub stream: Option<helix::Stream>,
    pub videos: Vec<helix::Video>,
    pub clips: Vec<helix::Clip>,
}

pub enum AuthEvent {
    Code(DeviceCode),
    Done(Result<Session, String>),
    Restored(auth::RestoreOutcome),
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
    tx: Sender<Event>,
    ctx: egui::Context,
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

pub struct Tools {
    pub streamlink: Option<PathBuf>,
    pub mpv: Option<PathBuf>,
    pub input_conf: Option<PathBuf>,
    /// `None` mientras no se compruebe en segundo plano si `mpv` admite `--media-controls`.
    pub mpv_media_controls: Option<bool>,
}

impl Tools {
    /// Actualiza la ruta de `mpv` y reinicia el soporte detectado si el ejecutable cambió.
    pub fn update_mpv_path(&mut self, mpv: Option<PathBuf>) {
        if self.mpv != mpv {
            self.mpv = mpv;
            self.mpv_media_controls = None;
        }
    }

    /// Guarda el resultado de la detección si sigue correspondiendo al `mpv` actual.
    pub fn apply_mpv_media_controls(&mut self, exe: &std::path::Path, supported: bool) -> bool {
        if self.mpv.as_deref() == Some(exe) {
            self.mpv_media_controls = Some(supported);
            true
        } else {
            false
        }
    }
}

pub enum LoginState {
    Idle,
    Requesting,
    Waiting(DeviceCode),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatTab {
    Chat,
    Moments,
}

pub struct MomentEntry {
    pub moment: crate::moments::Moment,
    pub at: chrono::DateTime<chrono::Local>,
    /// Posición del reproductor correspondiente (si el canal se estaba viendo).
    pub player_pos: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct UserCard {
    pub login: String,
    pub user_id: String,
    pub display: String,
    /// Canal donde escribió (en el chat combinado del mosaico puede no ser el de este chat).
    pub channel: String,
    pub color: Option<[u8; 3]>,
    pub badges: Vec<(String, String)>,
    /// Datos de la API; `None` mientras cargan.
    pub info: Option<user_card::CardInfo>,
}

/// Intervalo de repintado mientras la ventana está visible con vídeo o avisos activos.
const ACTIVE_REPAINT_INTERVAL: Duration = Duration::from_millis(500);
/// Intervalo de reposo para sondeos periódicos y cuando la ventana está oculta en la bandeja.
const IDLE_REPAINT_INTERVAL: Duration = Duration::from_secs(5);
/// Espera tras el último cambio antes de escribir `config.json` en disco.
const CONFIG_SAVE_DEBOUNCE: Duration = Duration::from_secs(2);
/// Tiempo que permanece visible cada aviso flotante en pantalla.
const NOTICE_TTL: Duration = Duration::from_secs(6);
/// Margen al salir (400 ms) para que `shutdown_timeout` deje acabar tareas `spawn_blocking` en curso
/// (p. ej. decodificación o escrituras `.tmp` de caché de imágenes) sin retrasar el cierre.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(400);
/// Tope de espera (3 s) para detectar `--media-controls` antes de abrir `pending_channel`: sobra para
/// `mpv --list-options` (~50-150 ms) y evita bloquear el arranque si mpv tarda o se queda colgado.
const MEDIA_CONTROLS_WAIT_MAX: Duration = Duration::from_secs(3);

/// Decide si ya toca abrir `pending_channel` o conviene esperar a detectar `--media-controls`.
fn pending_channel_ready(
    has_mpv: bool,
    media_controls_known: bool,
    waited: Duration,
    max_wait: Duration,
) -> bool {
    !has_mpv || media_controls_known || waited >= max_wait
}

/// Elige el intervalo de repintado según si la ventana está oculta y si hay vídeo o avisos.
fn repaint_interval(hidden: bool, has_tiles: bool, has_notices: bool) -> Duration {
    if !hidden && (has_tiles || has_notices) {
        ACTIVE_REPAINT_INTERVAL
    } else {
        IDLE_REPAINT_INTERVAL
    }
}

/// Un panel cambió de ancho porque el usuario arrastró su borde (botón del ratón pulsado),
/// no porque la ventana se encogió (ventana flotante, pantalla pequeña): sólo entonces se
/// guarda el nuevo ancho.
pub(super) fn user_resized(ctx: &egui::Context, width: f32, saved: f32) -> bool {
    (width - saved).abs() > 2.0 && ctx.input(|i| i.pointer.primary_down())
}

struct SavedWindow {
    pos: egui::Pos2,
    size: egui::Vec2,
}

pub struct App {
    pub cfg: Config,
    cfg_dirty: bool,
    last_save: Instant,
    runtime: Option<tokio::runtime::Runtime>,
    pub bridge: Bridge,
    rx: Receiver<Event>,
    pub http: reqwest::Client,
    pub store: SessionStore,
    pub helix: Helix,
    session_seen: u64,
    /// Época de sesión que sube al iniciar, restaurar o cerrar sesión para descartar sondeos tardíos.
    session_epoch: u64,
    session_checked: bool,
    pub chat_tx: tokio::sync::mpsc::UnboundedSender<ChatCmd>,
    pub images: ImageCache,
    pub main_hwnd: Option<RawHwnd>,
    pub tools: Tools,

    pub page: Page,
    back_stack: Vec<Page>,
    pub explore_tab: ExploreTab,

    pub followed_live: Vec<helix::Stream>,
    followed_live_ver: u64,
    pub followed: Vec<helix::FollowedChannel>,
    followed_ver: u64,
    offline_count_cache: browse::OfflineCountCache,
    pub avatars: HashMap<String, String>,
    avatars_cache: feeds::CacheTracker,
    /// Distribución calculada en cada fotograma según el tamaño de la ventana.
    layout: layout::Layout,
    followed_polled: Option<Instant>,
    followed_channels_polled: Option<Instant>,
    alert_state: alerts::AlertState,
    pub followed_error: Option<String>,
    pub top_games: Loadable<Vec<helix::Game>>,
    pub streams: HashMap<String, Loadable<Vec<helix::Stream>>>,
    streams_cache: feeds::CacheTracker,
    pub search: (String, Loadable<Vec<helix::ChannelResult>>),
    pub channel_pages: HashMap<String, Loadable<ChannelPageData>>,
    channel_pages_cache: feeds::CacheTracker,
    /// Sección «Acerca de» de cada canal (biografía, seguidores, horario…).
    pub about: HashMap<String, Loadable<crate::channel_about::ChannelAbout>>,
    about_cache: feeds::CacheTracker,
    pub stream_info: HashMap<String, helix::Stream>,
    stream_info_polled: Option<Instant>,

    pub login_state: LoginState,
    pub client_id_input: String,

    pub chats: HashMap<String, chat_store::ChannelChat>,
    pub global_emotes: EmoteMap,
    global_emotes_ver: u64,
    recent_emotes_ver: u64,
    hidden_words_cache: chat_list::NormalizedWords,
    combined_chat_cache: chat_list::CombinedLinesCache,
    pub global_badges: BadgeMap,
    pub channel_badges: HashMap<String, BadgeMap>,
    channel_badges_cache: feeds::CacheTracker,

    pub tiles: Vec<Tile>,
    pub focused: usize,
    next_tile_id: u64,
    pub fullscreen: bool,
    pip: Option<SavedWindow>,
    power: power::PowerState,
    last_reminder_check: Option<Instant>,

    // Escritorio: bandeja, avisos, teclas multimedia.
    desktop_ready: bool,
    tray: Option<tray::Tray>,
    media: Option<media_keys::MediaKeys>,
    /// Ventana oculta en la bandeja.
    hidden: bool,
    /// Cierre real (desde «Salir»), no a la bandeja.
    quitting: bool,
    pending_show: bool,
    pending_quit: bool,
    pending_media: Vec<media_keys::MediaCmd>,
    /// Clic en el vídeo esperando a ver si es doble (pantalla completa) antes de pausar.
    pending_click: Option<(u64, Instant)>,
    /// Directo del mosaico que se ve solo, en grande (`None`: el mosaico entero).
    solo: Option<u64>,
    /// Lo que se detuvo o pasó a sólo audio al cerrar la ventana a la bandeja.
    parked: park::Parked,
    last_dblclick: Option<Instant>,
    /// Último clic en un vídeo (directo y momento), para reconocer el doble clic aunque
    /// Windows no lo dé como tal.
    last_click: Option<(u64, Instant)>,
    /// Directo con el foco la última vez que se repartió la calidad.
    role_focus: Option<u64>,
    /// Chat en una ventana aparte.
    chat_window: bool,
    chat_window_framed: bool,

    pub open_input: String,
    pub search_input: String,
    pub notices: VecDeque<(Instant, String)>,
    pending_channel: Option<String>,
    /// Instante desde el que espera `pending_channel` a que concluya la detección de `--media-controls`.
    pending_channel_since: Option<Instant>,
    mini_rect: Option<egui::Rect>,
    /// Cambia al reducir la barra lateral arrastrándola, para que el panel nuevo recupere
    /// el ancho guardado.
    sidebar_gen: u32,
    /// Ancho de la barra lateral al empezar a arrastrar su borde.
    sidebar_drag_from: Option<f32>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, open_channel: Option<String>) -> Self {
        let ctx = cc.egui_ctx.clone();
        let cfg = Config::load();
        style::apply(&ctx, &cfg);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("purpura-io")
            .build()
            .expect("no se pudo crear el runtime de tokio");
        let rt = runtime.handle().clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let bridge = Bridge {
            rt: rt.clone(),
            tx,
            ctx: ctx.clone(),
        };
        let http = crate::http_client();
        let store = SessionStore::default();
        let helix = Helix::new(http.clone(), store.clone());

        let chat_bridge = bridge.clone();
        let chat_tx = chat::spawn(&rt, move |ev| chat_bridge.send_lazy(Event::Chat(ev)));

        let mut images = ImageCache::new(http.clone(), rt.clone(), ctx.clone());
        images.animate = cfg.animated_emotes;

        let tools = Tools {
            streamlink: crate::streamlink::find_streamlink(&cfg.streamlink_path),
            mpv: crate::streamlink::find_mpv(&cfg.mpv_path),
            input_conf: crate::mpv::write_input_conf()
                .map_err(|e| log::warn!("input.conf: {e:#}"))
                .ok(),
            mpv_media_controls: None,
        };
        log::info!("streamlink: {:?} | mpv: {:?}", tools.streamlink, tools.mpv);

        let mut app = Self {
            client_id_input: cfg.client_id.clone(),
            cfg,
            cfg_dirty: false,
            last_save: Instant::now(),
            runtime: Some(runtime),
            bridge,
            rx,
            http,
            store,
            helix,
            session_seen: 0,
            session_epoch: 0,
            session_checked: false,
            chat_tx,
            images,
            main_hwnd: None,
            tools,
            page: Page::Following,
            back_stack: Vec::new(),
            explore_tab: ExploreTab::Categories,
            followed_live: Vec::new(),
            followed_live_ver: 0,
            followed: Vec::new(),
            followed_ver: 0,
            offline_count_cache: browse::OfflineCountCache::default(),
            avatars: HashMap::new(),
            avatars_cache: feeds::CacheTracker::default(),
            layout: layout::Layout::compute(
                1280.0,
                760.0,
                layout::Prefs {
                    sidebar_width: 240.0,
                    sidebar_collapsed: false,
                    chat_wanted: true,
                    chat_width: 340.0,
                    theater: false,
                },
            ),
            followed_polled: None,
            followed_channels_polled: None,
            alert_state: alerts::AlertState::new(),
            followed_error: None,
            top_games: Loadable::Idle,
            streams: HashMap::new(),
            streams_cache: feeds::CacheTracker::default(),
            search: (String::new(), Loadable::Idle),
            channel_pages: HashMap::new(),
            channel_pages_cache: feeds::CacheTracker::default(),
            about: HashMap::new(),
            about_cache: feeds::CacheTracker::default(),
            stream_info: HashMap::new(),
            stream_info_polled: None,
            login_state: LoginState::Idle,
            chats: HashMap::new(),
            global_emotes: EmoteMap::new(),
            global_emotes_ver: 0,
            recent_emotes_ver: 0,
            hidden_words_cache: chat_list::NormalizedWords::default(),
            combined_chat_cache: chat_list::CombinedLinesCache::default(),
            global_badges: BadgeMap::new(),
            channel_badges: HashMap::new(),
            channel_badges_cache: feeds::CacheTracker::default(),
            tiles: Vec::new(),
            focused: 0,
            next_tile_id: 1,
            fullscreen: false,
            pip: None,
            power: power::PowerState::default(),
            last_reminder_check: None,
            desktop_ready: false,
            tray: None,
            media: None,
            hidden: false,
            quitting: false,
            pending_show: false,
            pending_quit: false,
            pending_media: Vec::new(),
            pending_click: None,
            solo: None,
            parked: park::Parked::default(),
            last_dblclick: None,
            last_click: None,
            role_focus: None,
            chat_window: false,
            chat_window_framed: false,
            open_input: String::new(),
            search_input: String::new(),
            notices: VecDeque::new(),
            pending_channel_since: open_channel.as_ref().map(|_| Instant::now()),
            pending_channel: open_channel,
            mini_rect: None,
            sidebar_gen: 0,
            sidebar_drag_from: None,
        };
        app.startup_tasks();
        app
    }

    fn startup_tasks(&mut self) {
        // Emotes globales.
        let (b, http) = (self.bridge.clone(), self.http.clone());
        self.bridge.spawn(async move {
            let map = emotes::fetch_global(&http).await;
            b.send(Event::Emotes { channel: None, map });
        });
        // Sesión guardada.
        if let Some(saved) = auth::load_session() {
            let (b, http) = (self.bridge.clone(), self.http.clone());
            self.bridge.spawn(async move {
                let restored = auth::restore(&http, saved).await;
                b.send(Event::Auth(AuthEvent::Restored(restored)));
            });
        } else {
            self.session_checked = true;
        }
        // Limpieza de cachés en segundo plano.
        std::thread::spawn(|| {
            crate::mpv::clean_video_cache();
            crate::images::prune_disk_cache();
        });
        self.probe_mpv_media_controls();
    }

    /// Comprueba en segundo plano si `mpv` admite `--media-controls`, sin bloquear la interfaz.
    pub(super) fn probe_mpv_media_controls(&self) {
        let Some(exe) = self.tools.mpv.clone() else {
            return;
        };
        let b = self.bridge.clone();
        self.bridge.rt.spawn_blocking(move || {
            let supported = crate::mpv::supports_media_controls(&exe);
            b.send(Event::MpvMediaControls { exe, supported });
        });
    }

    /// Vuelve a detectar Streamlink y mpv desde Ajustes y relanza la comprobación de mpv.
    pub(super) fn redetect_tools(&mut self) {
        self.tools.streamlink = crate::streamlink::find_streamlink(&self.cfg.streamlink_path);
        self.tools
            .update_mpv_path(crate::streamlink::find_mpv(&self.cfg.mpv_path));
        self.probe_mpv_media_controls();
    }

    pub fn session(&self) -> Option<Session> {
        self.store.get()
    }

    pub fn logged_in(&self) -> bool {
        self.store.get().is_some()
    }

    pub fn mark_dirty(&mut self) {
        self.cfg_dirty = true;
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        let text = text.into();
        log::info!("aviso: {text}");
        self.notices.push_back((Instant::now(), text));
        while self.notices.len() > 4 {
            self.notices.pop_front();
        }
    }

    pub fn navigate(&mut self, page: Page) {
        if self.page != page {
            let prev = std::mem::replace(&mut self.page, page);
            self.back_stack.push(prev);
            if self.back_stack.len() > 30 {
                self.back_stack.remove(0);
            }
        }
        self.on_page_enter();
    }

    pub fn go_back(&mut self) {
        if let Some(prev) = self.back_stack.pop() {
            self.page = prev;
            self.on_page_enter();
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    // ------------------------------------------------------------ eventos

    fn handle_event(&mut self, ev: Event) {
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

    // ------------------------------------------------------------ bucle

    fn tick(&mut self, ctx: &egui::Context) {
        if self.page != Page::Settings {
            self.flush_settings_list_drafts(ctx);
        }
        while let Ok(ev) = self.rx.try_recv() {
            self.handle_event(ev);
        }

        let version = self.store.version();
        if version != self.session_seen {
            self.session_seen = version;
            self.on_session_changed();
        }

        self.tick_periodic_and_moments();

        // Ventana minimizada: sin vídeo (el audio sigue). Con batería, hasta 720p.
        self.power_tick(ctx);
        self.reminders_tick();
        self.player_tick();

        if self.cfg_dirty && self.last_save.elapsed() > CONFIG_SAVE_DEBOUNCE {
            self.save_config();
        }
        self.notices.retain(|(t, _)| t.elapsed() < NOTICE_TTL);
        ctx.request_repaint_after(repaint_interval(
            self.hidden,
            !self.tiles.is_empty(),
            !self.notices.is_empty(),
        ));
    }

    fn tick_periodic_and_moments(&mut self) {
        if self.logged_in() {
            if self
                .followed_polled
                .is_none_or(|t| t.elapsed() > Duration::from_secs(60))
            {
                self.poll_followed(false);
            }
            if !self.tiles.is_empty()
                && self
                    .stream_info_polled
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(60))
            {
                self.poll_stream_info();
            }
        }
        // Momentos: avanza el reloj aunque el chat esté en silencio.
        let mut detected_moments = Vec::new();
        for (channel, chat) in &mut self.chats {
            let t = chat.joined_at.elapsed().as_secs_f64();
            if let Some(m) = chat.detector.tick(t) {
                detected_moments.push((channel.clone(), m));
            }
        }
        for (channel, m) in detected_moments {
            self.record_moment(&channel, m);
        }
    }

    pub fn save_config(&mut self) {
        self.cfg_dirty = false;
        self.last_save = Instant::now();
        if let Err(e) = self.cfg.save() {
            log::warn!("no se pudo guardar la configuración: {e:#}");
        }
    }

    /// Encola uno o varios canales separados por comas en el flujo de `pending_channel`.
    pub(super) fn enqueue_pending_channels(&mut self, channels: String) {
        self.pending_channel_since.get_or_insert_with(Instant::now);
        match &mut self.pending_channel {
            Some(existing) if !existing.is_empty() => {
                existing.push(',');
                existing.push_str(&channels);
            }
            slot => *slot = Some(channels),
        }
    }

    /// Abre `pending_channel` cuando `--media-controls` ya se detectó, expiró el tope o falta mpv.
    fn maybe_open_pending_channels(&mut self, ctx: &egui::Context) {
        if self.main_hwnd.is_none() || self.pending_channel.is_none() {
            return;
        }
        let waited = self
            .pending_channel_since
            .get_or_insert_with(Instant::now)
            .elapsed();
        if !pending_channel_ready(
            self.tools.mpv.is_some(),
            self.tools.mpv_media_controls.is_some(),
            waited,
            MEDIA_CONTROLS_WAIT_MAX,
        ) {
            ctx.request_repaint_after(MEDIA_CONTROLS_WAIT_MAX.saturating_sub(waited));
            return;
        }
        self.pending_channel_since = None;
        if let Some(list) = self.pending_channel.take() {
            // "--channel a,b,c": el primero en grande y el resto en el mosaico.
            for (i, login) in list
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .enumerate()
            {
                if i == 0 {
                    self.open_live(None, login);
                } else {
                    self.add_to_mosaic(login);
                }
            }
        }
    }

    fn capture_hwnd(&mut self, frame: &eframe::Frame) {
        if self.main_hwnd.is_some() {
            return;
        }
        if let Ok(handle) = frame.window_handle()
            && let RawWindowHandle::Win32(h) = handle.as_raw()
        {
            let raw = h.hwnd.get();
            crate::win::prepare_parent(raw);
            self.main_hwnd = Some(raw);
            log::info!("ventana principal lista");
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
        self.click_tick(ctx);
        self.window_tick(ctx);
        self.media_tick();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.capture_hwnd(frame);
        if self.main_hwnd.is_some() {
            self.setup_desktop();
        }
        self.images.poll();
        self.maybe_open_pending_channels(ui.ctx());
        self.handle_shortcuts(ui.ctx());
        self.draw(ui);
        let ctx = ui.ctx().clone();
        // Menús y avisos que caen sobre el vídeo: se recorta su ventana para que se vean.
        self.cut_video_under_popups(&ctx);
        self.draw_chat_window(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let ctx = self.bridge.ctx.clone();
        self.flush_settings_list_drafts(&ctx);
        self.save_positions_on_exit();
        self.save_config();
        self.tiles.clear();
        if let Some(rt) = self.runtime.take() {
            // `shutdown_timeout` deja terminar tareas `spawn_blocking` en curso (p. ej.
            // decodificación/escrituras `.tmp` de caché de imágenes) hasta 400 ms; no espera
            // tareas async pendientes.
            rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        style::bg().to_normalized_gamma_f32()
    }
}

impl App {
    fn draw(&mut self, ui: &mut egui::Ui) {
        if self.pip.is_some() {
            self.draw_pip(ui);
            return;
        }
        if self.fullscreen {
            self.draw_fullscreen(ui);
            return;
        }
        let size = ui.available_size();
        self.layout = layout::Layout::compute(
            size.x,
            size.y,
            layout::Prefs {
                sidebar_width: self.cfg.sidebar_width,
                sidebar_collapsed: self.sidebar_collapsed(),
                // Los vídeos grabados y clips no tienen chat: el vídeo se queda ese espacio.
                chat_wanted: !self.cfg.chat_hidden
                    && !self.chat_window
                    && (self.tiles.is_empty() || self.focused_chat_login().is_some()),
                chat_width: self.cfg.chat_width,
                theater: self.theater_active(),
            },
        );
        if self.layout.chrome {
            self.draw_top_bar(ui);
            self.draw_sidebar(ui);
        }
        let watching = self.page == Page::Watch && !self.tiles.is_empty();
        // En modo escucha el chat va en el centro, no en un panel aparte.
        let listening = watching && self.listening();
        if watching && !listening {
            match self.layout.chat {
                layout::ChatPlace::Side { max_width } => self.draw_chat_panel(ui, max_width),
                layout::ChatPlace::Bottom { height } => self.draw_chat_bottom(ui, height),
                layout::ChatPlace::Hidden => {}
            }
        }
        egui::CentralPanel::no_frame()
            .frame(
                egui::Frame::new()
                    .fill(style::bg())
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ui, |ui| {
                if listening {
                    self.draw_listen(ui);
                } else if watching {
                    self.draw_watch(ui);
                } else {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(18, 12))
                        .show(ui, |ui| self.draw_page(ui));
                }
            });
        self.draw_floating_mini(&ui.ctx().clone());
        self.draw_notices(ui.ctx());
        if !watching {
            self.place_tiles_for_mini();
        }
    }

    fn draw_page(&mut self, ui: &mut egui::Ui) {
        match self.page.clone() {
            Page::Following => self.page_following(ui),
            Page::Explore => self.page_explore(ui),
            Page::Category { id, name } => self.page_category(ui, &id, &name),
            Page::Search(q) => self.page_search(ui, &q),
            Page::Channel(login) => self.page_channel(ui, &login),
            Page::Settings => self.page_settings(ui),
            Page::Watch => self.page_empty_watch(ui),
        }
    }

    fn draw_notices(&self, ctx: &egui::Context) {
        if self.notices.is_empty() {
            return;
        }
        // Dentro del ancho de la barra lateral para no tapar los controles del reproductor.
        let max_w = (self.cfg.sidebar_width - 40.0).max(180.0);
        // Se dibujan en la esquina inferior derecha, sobre la zona del chat/página, nunca sobre
        // el vídeo (que es una ventana nativa y las taparía).
        egui::Area::new(egui::Id::unique("notices"))
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -12.0))
            .interactable(false)
            .show(ctx, |ui| {
                for (_, text) in &self.notices {
                    egui::Frame::new()
                        .fill(style::surface())
                        .stroke(egui::Stroke::new(1.0, style::border_hi()))
                        .corner_radius(style::R_CARD)
                        .shadow(egui::Shadow {
                            offset: [0, 4],
                            blur: 14,
                            spread: 0,
                            color: egui::Color32::from_black_alpha(120),
                        })
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(max_w);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("●").size(10.0).color(style::accent()),
                                );
                                ui.add(
                                    egui::Label::new(egui::RichText::new(text).color(style::TEXT))
                                        .wrap(),
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
            });
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let keys: Vec<egui::Key> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.is_none() => Some(*key),
                    _ => None,
                })
                .collect()
        });
        for key in keys {
            let name = match key {
                egui::Key::Space => "space",
                egui::Key::M => "m",
                egui::Key::F => "f",
                egui::Key::Escape => "esc",
                egui::Key::ArrowLeft => "left",
                egui::Key::ArrowRight => "right",
                egui::Key::ArrowUp => "up",
                egui::Key::ArrowDown => "down",
                egui::Key::C => "c",
                egui::Key::L => "l",
                egui::Key::P => "p",
                egui::Key::T => "t",
                egui::Key::H => "h",
                egui::Key::A => "a",
                egui::Key::I => "i",
                egui::Key::Backspace if self.page != Page::Watch => {
                    self.go_back();
                    continue;
                }
                _ => continue,
            };
            self.player_key(None, name, ctx);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if self.pip.is_some() {
            self.toggle_pip(ctx);
        }
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        if self.fullscreen && self.page != Page::Watch {
            self.navigate(Page::Watch);
        }
    }

    fn toggle_pip(&mut self, ctx: &egui::Context) {
        if self.tiles.is_empty() && self.pip.is_none() {
            return;
        }
        if self.fullscreen {
            self.fullscreen = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        match self.pip.take() {
            Some(saved) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::Normal,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(saved.size));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(saved.pos));
            }
            None => {
                let (pos, size) = ctx.input(|i| {
                    let v = i.viewport();
                    (
                        v.outer_rect
                            .map(|r| r.min)
                            .unwrap_or(egui::pos2(80.0, 80.0)),
                        v.inner_rect
                            .map(|r| r.size())
                            .unwrap_or(egui::vec2(1280.0, 760.0)),
                    )
                });
                self.pip = Some(SavedWindow { pos, size });
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(480.0, 298.0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::user_resized;
    use eframe::egui;

    pub(super) fn run_ui_once(
        ctx: &egui::Context,
        input: egui::RawInput,
        run_ui: impl FnMut(&mut egui::Ui),
    ) {
        let mut output = ctx.run_ui(input, run_ui);
        output.textures_delta.clear();
    }

    fn check(pressed: bool, width: f32, saved: f32) -> bool {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput::default();
        if pressed {
            let pos = egui::pos2(10.0, 10.0);
            input.events.push(egui::Event::PointerMoved(pos));
            input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let mut result = false;
        run_ui_once(&ctx, input, |ui| {
            result = user_resized(ui.ctx(), width, saved);
        });
        result
    }

    #[test]
    fn saves_width_only_when_user_drags() {
        assert!(check(true, 300.0, 240.0), "arrastre del borde");
        assert!(!check(false, 284.0, 340.0), "la ventana se encogió (PiP)");
        assert!(!check(true, 241.0, 240.0), "cambio despreciable");
    }

    #[test]
    fn tools_media_controls_ignores_stale_path_and_resets_on_change() {
        let path_a = std::path::PathBuf::from(r"C:\mpv-a\mpv.exe");
        let path_b = std::path::PathBuf::from(r"C:\mpv-b\mpv.exe");
        let mut tools = super::Tools {
            streamlink: None,
            mpv: Some(path_a.clone()),
            input_conf: None,
            mpv_media_controls: None,
        };
        assert!(!tools.apply_mpv_media_controls(&path_b, true));
        assert_eq!(tools.mpv_media_controls, None);
        assert!(tools.apply_mpv_media_controls(&path_a, true));
        assert_eq!(tools.mpv_media_controls, Some(true));

        tools.update_mpv_path(Some(path_a.clone()));
        assert_eq!(tools.mpv_media_controls, Some(true));
        tools.update_mpv_path(Some(path_b.clone()));
        assert_eq!(tools.mpv_media_controls, None);
        assert!(!tools.apply_mpv_media_controls(&path_a, false));
        assert_eq!(tools.mpv_media_controls, None);
        assert!(tools.apply_mpv_media_controls(&path_b, false));
        assert_eq!(tools.mpv_media_controls, Some(false));
    }

    #[test]
    fn repaint_interval_rests_when_hidden_in_tray() {
        assert_eq!(
            super::repaint_interval(true, true, true),
            super::IDLE_REPAINT_INTERVAL
        );
        assert_eq!(
            super::repaint_interval(true, false, false),
            super::IDLE_REPAINT_INTERVAL
        );
        assert_eq!(
            super::repaint_interval(false, true, false),
            super::ACTIVE_REPAINT_INTERVAL
        );
        assert_eq!(
            super::repaint_interval(false, false, true),
            super::ACTIVE_REPAINT_INTERVAL
        );
        assert_eq!(
            super::repaint_interval(false, false, false),
            super::IDLE_REPAINT_INTERVAL
        );
    }

    #[test]
    fn pending_channel_waits_until_media_controls_known_timeout_or_no_mpv() {
        /// Espera parcial inferior al tope de 3 s.
        const HALF_SECOND: std::time::Duration = std::time::Duration::from_millis(500);
        /// Espera superior al tope para comprobar la salida por tiempo límite.
        const OVER_LIMIT: std::time::Duration = std::time::Duration::from_secs(4);

        assert!(
            !super::pending_channel_ready(true, false, HALF_SECOND, super::MEDIA_CONTROLS_WAIT_MAX),
            "con mpv presente y detección en curso dentro del límite debe esperar"
        );
        assert!(
            super::pending_channel_ready(true, true, HALF_SECOND, super::MEDIA_CONTROLS_WAIT_MAX),
            "en cuanto se conoce soporte de --media-controls debe abrir ya"
        );
        assert!(
            super::pending_channel_ready(
                true,
                false,
                super::MEDIA_CONTROLS_WAIT_MAX,
                super::MEDIA_CONTROLS_WAIT_MAX
            ),
            "al alcanzar el límite de espera debe abrir ya sin bloquear"
        );
        assert!(
            super::pending_channel_ready(true, false, OVER_LIMIT, super::MEDIA_CONTROLS_WAIT_MAX),
            "pasado el límite debe abrir ya"
        );
        assert!(
            super::pending_channel_ready(false, false, HALF_SECOND, super::MEDIA_CONTROLS_WAIT_MAX),
            "si no hay mpv configurado no tiene sentido esperar"
        );
    }
}
