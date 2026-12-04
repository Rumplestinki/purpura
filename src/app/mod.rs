//! Interfaz principal (egui). El estado vive aquí; las vistas están en los submódulos.

mod about;
mod background;
mod browse;
mod chat_list;
mod chat_view;
mod controls;
mod emote_picker;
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
mod settings;
mod style;
mod tray;
mod user_card;
mod widgets;

pub use background::Cmd as DesktopCmd;

use std::collections::{HashMap, HashSet, VecDeque};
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

pub struct ChannelChat {
    pub login: String,
    pub room_id: Option<String>,
    pub lines: VecDeque<chat::ChatLine>,
    /// Versión que sube al añadir, borrar o retokenizar mensajes (invalida cachés de lista).
    lines_version: u64,
    pub emotes: EmoteMap,
    emotes_ver: u64,
    pub is_mod: bool,
    pub slow_secs: Option<u64>,
    pub subs_only: bool,
    pub emote_only: bool,
    pub followers_mins: Option<i64>,
    pub unique_chat: bool,
    /// Acción de moderación esperando confirmación (banear, advertir, limpiar).
    pending: Option<moderation::Pending>,
    pub moments: Vec<MomentEntry>,
    pub detector: crate::moments::MomentDetector,
    pub joined_at: Instant,
    pub input: String,
    pub reply_to: Option<(String, String)>,
    pub user_card: Option<UserCard>,
    pub tab: ChatTab,
    pub chatters: VecDeque<String>,
    pub unread_moments: usize,
    pub jump_bottom: bool,
    /// Emotes de Twitch que la cuenta puede usar aquí y los sets de los que salen.
    pub twitch_emotes: Vec<helix::TwitchEmote>,
    twitch_emotes_ver: u64,
    pub emote_sets: Vec<String>,
    pub picker: emote_picker::Picker,
    /// Mostrar sólo los mensajes que me mencionan.
    pub only_mentions: bool,
    /// Texto del buscador de usuarios del menú de moderación.
    pub user_search: String,
}

impl ChannelChat {
    fn new(login: &str, sensitivity: f32) -> Self {
        Self {
            login: login.to_string(),
            room_id: None,
            lines: VecDeque::new(),
            lines_version: 0,
            emotes: EmoteMap::new(),
            emotes_ver: 0,
            is_mod: false,
            slow_secs: None,
            subs_only: false,
            emote_only: false,
            followers_mins: None,
            unique_chat: false,
            pending: None,
            moments: Vec::new(),
            detector: crate::moments::MomentDetector::new(sensitivity),
            joined_at: Instant::now(),
            input: String::new(),
            reply_to: None,
            user_card: None,
            tab: ChatTab::Chat,
            chatters: VecDeque::new(),
            unread_moments: 0,
            jump_bottom: false,
            twitch_emotes: Vec::new(),
            twitch_emotes_ver: 0,
            emote_sets: Vec::new(),
            picker: emote_picker::Picker::default(),
            only_mentions: false,
            user_search: String::new(),
        }
    }
}

pub const MAX_CHAT_LINES: usize = 1500;
/// Intervalo de repintado mientras la ventana está visible con vídeo o avisos activos.
const ACTIVE_REPAINT_INTERVAL: Duration = Duration::from_millis(500);
/// Intervalo de reposo para sondeos periódicos y cuando la ventana está oculta en la bandeja.
const IDLE_REPAINT_INTERVAL: Duration = Duration::from_secs(5);
/// Espera tras el último cambio antes de escribir `config.json` en disco.
const CONFIG_SAVE_DEBOUNCE: Duration = Duration::from_secs(2);
/// Tiempo que permanece visible cada aviso flotante en pantalla.
const NOTICE_TTL: Duration = Duration::from_secs(6);
/// Vigencia de los datos de páginas (`streams`, `channel_pages` y `about`) antes de refrescarlos.
const PAGE_DATA_TTL: Duration = Duration::from_secs(3 * 60);
/// Tope de entradas por caché de páginas e insignias en memoria de `App`.
const MAX_APP_CACHE_ENTRIES: usize = 300;
/// Número de claves que ocupa cada usuario en `avatars` (identificador numérico y login).
const AVATAR_KEYS_PER_USER: usize = 2;
/// Margen extra en `avatars` para páginas de exploración, categorías, búsquedas y canales.
const AVATAR_CACHE_EXTRA_MARGIN: usize = 500;
/// Margen al salir (400 ms) para que `shutdown_timeout` deje acabar tareas `spawn_blocking` en curso
/// (p. ej. decodificación o escrituras `.tmp` de caché de imágenes) sin retrasar el cierre.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(400);
/// Tope de espera (3 s) para detectar `--media-controls` antes de abrir `pending_channel`: sobra para
/// `mpv --list-options` (~50-150 ms) y evita bloquear el arranque si mpv tarda o se queda colgado.
const MEDIA_CONTROLS_WAIT_MAX: Duration = Duration::from_secs(3);
/// Tope de URLs de avatares en memoria: cubre todos los canales seguidos (id + login) y margen.
const MAX_AVATAR_CACHE_ENTRIES: usize =
    crate::helix::MAX_FOLLOWED_CHANNELS * AVATAR_KEYS_PER_USER + AVATAR_CACHE_EXTRA_MARGIN;

/// Registra el instante y orden de inserción de las entradas de una caché `HashMap`
/// para comprobar su caducidad (`PAGE_DATA_TTL`) y expulsar las más antiguas al superar el tope.
#[derive(Debug, Default)]
struct CacheTracker {
    entries: HashMap<String, (Instant, u64)>,
    refreshing: HashSet<String>,
    seq: u64,
}

impl CacheTracker {
    fn record(&mut self, key: impl Into<String>, now: Instant) {
        let key = key.into();
        self.refreshing.remove(&key);
        self.seq = self.seq.wrapping_add(1);
        self.entries.insert(key, (now, self.seq));
    }

    fn mark_refreshing(&mut self, key: impl Into<String>) {
        self.refreshing.insert(key.into());
    }

    fn clear_refreshing(&mut self, key: &str) {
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

    fn evict_excess<V>(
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

/// Acepta una respuesta `Event::Followed` sólo si corresponde a la sesión activa actual.
fn followed_matches_session(
    ev_epoch: u64,
    current_epoch: u64,
    ev_user_id: &str,
    current_user_id: Option<&str>,
) -> bool {
    ev_epoch == current_epoch && current_user_id == Some(ev_user_id)
}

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

/// Línea informativa local (avisos del sistema o de moderación).
/// Un panel cambió de ancho porque el usuario arrastró su borde (botón del ratón pulsado),
/// no porque la ventana se encogió (ventana flotante, pantalla pequeña): sólo entonces se
/// guarda el nuevo ancho.
pub(super) fn user_resized(ctx: &egui::Context, width: f32, saved: f32) -> bool {
    (width - saved).abs() > 2.0 && ctx.input(|i| i.pointer.primary_down())
}

pub fn make_system_line(channel: &str, text: &str) -> chat::ChatLine {
    chat::ChatLine {
        id: format!(
            "local-{}",
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ),
        channel: channel.to_string(),
        user_id: String::new(),
        login: String::new(),
        display: String::new(),
        color: None,
        badges: Vec::new(),
        text: String::new(),
        twitch_emotes: Vec::new(),
        kind: chat::LineKind::System,
        system_text: Some(text.to_string()),
        time: chrono::Local::now(),
        reply_to: None,
        bits: None,
        tokens: Vec::new(),
        deleted: false,
        mention: false,
        highlight: false,
        historical: false,
    }
}

impl ChannelChat {
    /// Incrementa el contador de versión cuando cambian las líneas del chat.
    pub fn bump_lines(&mut self) {
        self.lines_version = self.lines_version.wrapping_add(1);
    }

    /// Añade un aviso local a este chat (útil mientras el chat está "prestado" a la vista).
    pub fn local_notice(&mut self, text: &str) {
        self.lines.push_back(make_system_line(&self.login, text));
        while self.lines.len() > MAX_CHAT_LINES {
            self.lines.pop_front();
        }
        self.bump_lines();
    }

    /// Registra un momento detectado en este chat, respetando `enabled`, el contador
    /// de no leídos según la pestaña activa y el tope de 60 momentos.
    pub(super) fn record_moment(
        &mut self,
        m: crate::moments::Moment,
        live_pos: Option<f64>,
        enabled: bool,
    ) {
        if !enabled {
            return;
        }
        let t = self.joined_at.elapsed().as_secs_f64();
        let ago = (t - m.start).max(0.0);
        self.moments.push(MomentEntry {
            at: chrono::Local::now() - chrono::Duration::milliseconds((ago * 1000.0) as i64),
            player_pos: live_pos.map(|p| p - ago),
            moment: m,
        });
        if self.tab != ChatTab::Moments {
            self.unread_moments += 1;
        }
        if self.moments.len() > 60 {
            self.moments.remove(0);
        }
    }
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
    avatars_cache: CacheTracker,
    /// Distribución calculada en cada fotograma según el tamaño de la ventana.
    layout: layout::Layout,
    followed_polled: Option<Instant>,
    followed_channels_polled: Option<Instant>,
    alert_state: alerts::AlertState,
    pub followed_error: Option<String>,
    pub top_games: Loadable<Vec<helix::Game>>,
    pub streams: HashMap<String, Loadable<Vec<helix::Stream>>>,
    streams_cache: CacheTracker,
    pub search: (String, Loadable<Vec<helix::ChannelResult>>),
    pub channel_pages: HashMap<String, Loadable<ChannelPageData>>,
    channel_pages_cache: CacheTracker,
    /// Sección «Acerca de» de cada canal (biografía, seguidores, horario…).
    pub about: HashMap<String, Loadable<crate::channel_about::ChannelAbout>>,
    about_cache: CacheTracker,
    pub stream_info: HashMap<String, helix::Stream>,
    stream_info_polled: Option<Instant>,

    pub login_state: LoginState,
    pub client_id_input: String,

    pub chats: HashMap<String, ChannelChat>,
    pub global_emotes: EmoteMap,
    global_emotes_ver: u64,
    recent_emotes_ver: u64,
    hidden_words_cache: chat_list::NormalizedWords,
    combined_chat_cache: chat_list::CombinedLinesCache,
    pub global_badges: BadgeMap,
    pub channel_badges: HashMap<String, BadgeMap>,
    channel_badges_cache: CacheTracker,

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
            avatars_cache: CacheTracker::default(),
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
            streams_cache: CacheTracker::default(),
            search: (String::new(), Loadable::Idle),
            channel_pages: HashMap::new(),
            channel_pages_cache: CacheTracker::default(),
            about: HashMap::new(),
            about_cache: CacheTracker::default(),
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
            channel_badges_cache: CacheTracker::default(),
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

    /// Carga los datos que necesita la página al entrar en ella, refrescándolos si superaron `PAGE_DATA_TTL`.
    fn on_page_enter(&mut self) {
        let now = Instant::now();
        match self.page.clone() {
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
                    if self.top_games.is_idle() || matches!(self.top_games, Loadable::Failed(_)) {
                        self.load_top_games();
                    }
                    if self.streams_need_reload("top", now) {
                        self.load_streams("top".into(), None);
                    }
                }
            }
            Page::Category { id, .. } => {
                if self.logged_in() && self.streams_need_reload(&id, now) {
                    self.load_streams(id.clone(), Some(id));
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
                if self.logged_in()
                    && let Some(login) = self.focused_chat_login()
                {
                    self.refresh_stale_about(&login, now);
                }
            }
            Page::Search(_) | Page::Settings => {}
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
            Page::Following | Page::Watch | Page::Settings => {}
            Page::Explore => {
                if let Some(Loadable::Ready(list)) = self.streams.get("top") {
                    protect_stream_avatars(list, protected);
                }
            }
            Page::Category { id, .. } => {
                if let Some(Loadable::Ready(list)) = self.streams.get(id) {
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

    fn protected_streams(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        match &self.page {
            Page::Explore => {
                protected.insert("top".into());
            }
            Page::Category { id, .. } => {
                protected.insert(id.clone());
            }
            _ => {}
        }
        protected
    }

    fn protected_channel_pages(&self) -> HashSet<String> {
        let mut protected = HashSet::new();
        if let Page::Channel(login) = &self.page {
            protected.insert(login.clone());
        }
        protected
    }

    fn protected_about(&self) -> HashSet<String> {
        let mut protected = self.protected_channel_pages();
        for t in &self.tiles {
            if let Some(src) = &t.source {
                protected.insert(src.login().to_lowercase());
            }
        }
        protected
    }

    fn protected_channel_badges(&self) -> HashSet<String> {
        let mut protected: HashSet<String> = self.chats.keys().cloned().collect();
        for t in &self.tiles {
            if let Some(login) = t.live_login() {
                protected.insert(login.to_lowercase());
            }
        }
        protected
    }

    fn insert_avatar(&mut self, key: String, url: String) {
        let now = Instant::now();
        self.avatars.insert(key.clone(), url);
        self.avatars_cache.record(key, now);
    }

    fn prune_avatars(&mut self) {
        if self.avatars.len() <= MAX_AVATAR_CACHE_ENTRIES {
            return;
        }
        let protected = self.protected_avatars();
        self.avatars_cache
            .evict_excess(&mut self.avatars, MAX_AVATAR_CACHE_ENTRIES, &protected);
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
    fn request_avatars(&mut self, ids: Vec<String>) {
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
        self.top_games = Loadable::Loading;
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let r = h.top_games().await.map_err(|e| format!("{e:#}"));
            b.send(Event::TopGames(r));
        });
    }

    pub fn load_streams(&mut self, key: String, game_id: Option<String>) {
        begin_load_entry(&mut self.streams, &mut self.streams_cache, &key);
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            let result = h
                .top_streams(game_id.as_deref())
                .await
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
    fn poll_stream_info(&mut self) {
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

    fn load_badges(&mut self, channel: Option<(String, String)>) {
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

    // ------------------------------------------------------------ chat

    pub fn ensure_chat(&mut self, login: &str) {
        let login = login.to_lowercase();
        if !self.chats.contains_key(&login) {
            self.chats.insert(
                login.clone(),
                ChannelChat::new(&login, self.cfg.moments_sensitivity),
            );
            let _ = self.chat_tx.send(ChatCmd::Join(login.clone()));
            if self.cfg.chat_history {
                self.request_chat_history(login);
            }
        }
    }

    fn request_twitch_emotes(&self, login: String, sets: Vec<String>) {
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            match h.emote_sets(&sets).await {
                Ok(list) => b.send(Event::TwitchEmotes(login, list)),
                Err(e) => log::warn!("emotes de Twitch de {login}: {e:#}"),
            }
        });
    }

    fn request_chat_history(&self, login: String) {
        let (b, http) = (self.bridge.clone(), self.http.clone());
        self.bridge.spawn(async move {
            match crate::chat_history::fetch(&http, &login).await {
                Ok(lines) => b.send(Event::ChatHistory(login, lines)),
                Err(e) => log::warn!("historial del chat de {login}: {e:#}"),
            }
        });
    }

    /// Pone el historial delante de lo que ya haya llegado en directo, sin duplicados.
    fn insert_history(&mut self, login: &str, lines: Vec<chat::ChatLine>) {
        let me = self.session().map(|s| s.login).unwrap_or_default();
        let mut prepared = Vec::with_capacity(lines.len());
        for mut line in lines {
            self.tokenize_line(&mut line);
            line.mention =
                !line.login.is_empty() && line.login != me && chat::mentions(&line.text, &me);
            line.highlight = chat::contains_any_ci(&line.text, &self.cfg.highlight_words);
            prepared.push(line);
        }
        let Some(chat) = self.chats.get_mut(login) else {
            return;
        };
        let known: std::collections::HashSet<String> =
            chat.lines.iter().map(|l| l.id.clone()).collect();
        let fresh: Vec<chat::ChatLine> = prepared
            .into_iter()
            .filter(|l| l.id.is_empty() || !known.contains(&l.id))
            .collect();
        for line in &fresh {
            if !line.display.is_empty() && !chat.chatters.contains(&line.display) {
                chat.chatters.push_front(line.display.clone());
            }
        }
        let live = std::mem::take(&mut chat.lines);
        chat.lines = fresh.into_iter().chain(live).collect();
        while chat.lines.len() > MAX_CHAT_LINES {
            chat.lines.pop_front();
        }
        chat.bump_lines();
    }

    /// Sale de los chats de canales que ya no se ven.
    pub fn prune_chats(&mut self) {
        let watching: Vec<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.chat_login().map(str::to_string))
            .collect();
        let stale: Vec<String> = self
            .chats
            .keys()
            .filter(|k| !watching.contains(k))
            .cloned()
            .collect();
        for login in stale {
            self.chats.remove(&login);
            let _ = self.chat_tx.send(ChatCmd::Part(login));
        }
    }

    // ------------------------------------------------------------ inicio de sesión

    pub fn start_login(&mut self) {
        let client_id = match auth::clean_client_id(&self.client_id_input) {
            Ok(id) => id,
            Err(msg) => {
                self.login_state = LoginState::Failed(msg.into());
                return;
            }
        };
        self.client_id_input = client_id.clone();
        if self.cfg.client_id != client_id {
            self.cfg.client_id = client_id.clone();
            self.mark_dirty();
        }
        self.login_state = LoginState::Requesting;
        let (b, http) = (self.bridge.clone(), self.http.clone());
        self.bridge.spawn(async move {
            let code = match auth::start_device_flow(&http, &client_id).await {
                Ok(c) => c,
                Err(e) => {
                    b.send(Event::Auth(AuthEvent::Done(Err(format!("{e:#}")))));
                    return;
                }
            };
            b.send(Event::Auth(AuthEvent::Code(code.clone())));
            let result = async {
                let tokens = auth::poll_device(&http, &client_id, &code).await?;
                auth::session_from_tokens(&http, &client_id, tokens).await
            }
            .await
            .map_err(|e| format!("{e:#}"));
            b.send(Event::Auth(AuthEvent::Done(result)));
        });
    }

    fn start_session_epoch(&mut self) {
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self.alert_state.reset();
    }

    pub fn logout(&mut self) {
        if let Some(s) = self.session() {
            let http = self.http.clone();
            self.bridge.spawn(async move {
                auth::revoke(&http, &s.client_id, &s.access_token).await;
            });
        }
        self.store.set(None);
        // Sincronizamos `session_seen` para que `on_session_changed` no vuelva a subir la época.
        self.session_seen = self.store.version();
        self.start_session_epoch();
        let _ = self.chat_tx.send(ChatCmd::Login(None));
        self.followed_live.clear();
        self.followed_live_ver = self.followed_live_ver.wrapping_add(1);
        self.followed.clear();
        self.followed_ver = self.followed_ver.wrapping_add(1);
        self.login_state = LoginState::Idle;
        self.notice("Sesión cerrada.");
    }

    fn on_session_changed(&mut self) {
        let creds = self
            .session()
            .map(|s| (s.login.clone(), s.access_token.clone()));
        let logged = creds.is_some();
        let _ = self.chat_tx.send(ChatCmd::Login(creds));
        if logged {
            self.poll_followed(true);
            self.load_badges(None);
            let rooms: Vec<(String, String)> = self
                .chats
                .values()
                .filter_map(|c| c.room_id.clone().map(|id| (c.login.clone(), id)))
                .collect();
            for room in rooms {
                self.load_badges(Some(room));
            }
            self.poll_stream_info();
        } else {
            self.start_session_epoch();
        }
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
        if !followed_matches_session(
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
        self.streams_cache
            .evict_excess(&mut self.streams, MAX_APP_CACHE_ENTRIES, &protected);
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
            MAX_APP_CACHE_ENTRIES,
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
            .evict_excess(&mut self.about, MAX_APP_CACHE_ENTRIES, &protected);
    }

    fn handle_badges_loaded(&mut self, channel: Option<String>, map: BadgeMap) {
        match channel {
            Some(c) => {
                self.channel_badges.insert(c.clone(), map);
                self.channel_badges_cache.record(c, Instant::now());
                let protected = self.protected_channel_badges();
                self.channel_badges_cache.evict_excess(
                    &mut self.channel_badges,
                    MAX_APP_CACHE_ENTRIES,
                    &protected,
                );
            }
            None => self.global_badges = map,
        }
    }

    fn handle_auth(&mut self, ev: AuthEvent) {
        match ev {
            AuthEvent::Code(code) => {
                // La URL de Twitch ya incluye el código del dispositivo.
                let _ = open::that(&code.verification_uri);
                self.login_state = LoginState::Waiting(code);
            }
            AuthEvent::Done(Ok(session)) => {
                self.notice(format!("Sesión iniciada como {}", session.login));
                self.start_session_epoch();
                self.store.set(Some(session));
                self.login_state = LoginState::Idle;
                if self.page == Page::Settings {
                    self.navigate(Page::Following);
                }
            }
            AuthEvent::Done(Err(e)) => self.login_state = LoginState::Failed(e),
            AuthEvent::Restored(outcome) => {
                self.session_checked = true;
                match outcome {
                    auth::RestoreOutcome::Valid { session, changed } => {
                        log::info!("sesión restaurada: {}", session.login);
                        self.start_session_epoch();
                        if changed {
                            self.store.set(Some(session));
                        } else {
                            self.store.set_loaded(session);
                        }
                    }
                    auth::RestoreOutcome::Unchecked { session, reason } => {
                        log::warn!(
                            "no se pudo comprobar la sesión al arrancar ({reason}); se conserva la guardada"
                        );
                        self.start_session_epoch();
                        self.store.set_loaded(session);
                    }
                    auth::RestoreOutcome::Invalid(reason) => {
                        log::warn!("sesión guardada rechazada por Twitch: {reason}");
                        auth::delete_session();
                        self.notice("La sesión guardada caducó; vuelve a iniciar sesión.");
                    }
                }
            }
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

    fn handle_chat(&mut self, ev: ChatEvent) {
        match ev {
            ChatEvent::Line(line) => self.push_line(*line),
            ChatEvent::Notice { channel, text } => {
                let target = channel
                    .map(|c| c.to_lowercase())
                    .or_else(|| self.focused_chat_login());
                match target {
                    Some(c) if self.chats.contains_key(&c) => self.system_line(&c, &text),
                    _ => self.notice(text),
                }
            }
            ChatEvent::ClearUser {
                channel,
                login,
                seconds,
            } => {
                if let Some(chat) = self.chats.get_mut(&channel) {
                    for l in chat.lines.iter_mut().filter(|l| l.login == login) {
                        l.deleted = true;
                    }
                    chat.bump_lines();
                }
                let what = match seconds {
                    Some(s) => format!("{login} fue expulsado {s} s."),
                    None => format!("{login} fue baneado."),
                };
                self.system_line(&channel, &what);
            }
            ChatEvent::ClearAll { channel } => {
                if let Some(chat) = self.chats.get_mut(&channel) {
                    chat.lines.clear();
                    chat.bump_lines();
                }
                self.system_line(&channel, "Un moderador limpió el chat.");
            }
            ChatEvent::Delete {
                channel,
                message_id,
            } => {
                if let Some(chat) = self.chats.get_mut(&channel)
                    && let Some(l) = chat.lines.iter_mut().find(|l| l.id == message_id)
                {
                    l.deleted = true;
                    chat.bump_lines();
                }
            }
            ChatEvent::RoomState {
                channel,
                room_id,
                slow_secs,
                subs_only,
                emote_only,
                followers_mins,
                unique_chat,
            } => {
                let mut need_emotes = false;
                if let Some(chat) = self.chats.get_mut(&channel) {
                    if chat.room_id.as_deref() != Some(room_id.as_str()) {
                        chat.room_id = Some(room_id.clone());
                        need_emotes = true;
                    }
                    if let Some(s) = slow_secs {
                        chat.slow_secs = (s > 0).then_some(s);
                    }
                    if let Some(s) = subs_only {
                        chat.subs_only = s;
                    }
                    if let Some(e) = emote_only {
                        chat.emote_only = e;
                    }
                    if let Some(f) = followers_mins {
                        chat.followers_mins = (f >= 0).then_some(f);
                    }
                    if let Some(u) = unique_chat {
                        chat.unique_chat = u;
                    }
                }
                if need_emotes {
                    let (b, http) = (self.bridge.clone(), self.http.clone());
                    let (c, id) = (channel.clone(), room_id.clone());
                    self.bridge.spawn(async move {
                        let map = emotes::fetch_channel(&http, &id).await;
                        b.send(Event::Emotes {
                            channel: Some(c),
                            map,
                        });
                    });
                    if !self.channel_badges.contains_key(&channel) {
                        self.load_badges(Some((channel, room_id)));
                    }
                }
            }
            ChatEvent::UserState {
                channel,
                badges,
                emote_sets,
            } => {
                let Some(chat) = self.chats.get_mut(&channel) else {
                    return;
                };
                chat.is_mod = chat::ChatLine::is_mod_or_broadcaster(&badges);
                // Twitch repite USERSTATE tras cada mensaje: sólo se piden si cambian.
                if emote_sets != chat.emote_sets && !emote_sets.is_empty() {
                    chat.emote_sets = emote_sets.clone();
                    self.request_twitch_emotes(channel, emote_sets);
                }
            }
        }
    }

    pub fn focused_chat_login(&self) -> Option<String> {
        self.tiles
            .get(self.focused)
            .and_then(|t| t.chat_login().map(str::to_string))
    }

    pub fn system_line(&mut self, channel: &str, text: &str) {
        self.push_line(make_system_line(channel, text));
    }

    fn tokenize_line(&self, line: &mut chat::ChatLine) {
        let channel_emotes = self.chats.get(&line.channel).map(|c| &c.emotes);
        let global = &self.global_emotes;
        line.tokens = chat::tokenize(&line.text, &line.twitch_emotes, |w| {
            channel_emotes
                .and_then(|m| m.get(w))
                .or_else(|| global.get(w))
        });
    }

    fn retokenize(&mut self, channel: Option<&str>) {
        let logins: Vec<String> = match channel {
            Some(c) => vec![c.to_string()],
            None => self.chats.keys().cloned().collect(),
        };
        for login in logins {
            let Some(mut lines) = self
                .chats
                .get_mut(&login)
                .map(|c| std::mem::take(&mut c.lines))
            else {
                continue;
            };
            let n = lines.len();
            for line in lines.iter_mut().skip(n.saturating_sub(300)) {
                self.tokenize_line(line);
            }
            if let Some(c) = self.chats.get_mut(&login) {
                c.lines = lines;
                c.bump_lines();
            }
        }
    }

    fn record_moment(&mut self, channel: &str, m: crate::moments::Moment) {
        let live_pos = self
            .tiles
            .iter()
            .find(|t| t.live_login() == Some(channel))
            .and_then(|t| t.props().cache.map(|c| c.1));
        if let Some(chat) = self.chats.get_mut(channel) {
            chat.record_moment(m, live_pos, self.cfg.moments_enabled);
        }
    }

    fn push_line(&mut self, mut line: chat::ChatLine) {
        let channel = line.channel.to_lowercase();
        if !self.chats.contains_key(&channel) {
            return;
        }
        let me = self.session().map(|s| s.login).unwrap_or_default();
        self.tokenize_line(&mut line);
        line.mention =
            !line.login.is_empty() && line.login != me && chat::mentions(&line.text, &me);
        line.highlight = chat::contains_any_ci(&line.text, &self.cfg.highlight_words);

        let moments_on = self.cfg.moments_enabled;
        let mut detected = None;
        let Some(chat) = self.chats.get_mut(&channel) else {
            return;
        };
        if moments_on && line.kind != chat::LineKind::System && !line.historical {
            let t = chat.joined_at.elapsed().as_secs_f64();
            detected = chat.detector.push(t, chat::keywords(&line.text));
        }
        if !line.display.is_empty() {
            chat.chatters.retain(|c| c != &line.display);
            chat.chatters.push_back(line.display.clone());
            if chat.chatters.len() > 300 {
                chat.chatters.pop_front();
            }
        }
        chat.lines.push_back(line);
        while chat.lines.len() > MAX_CHAT_LINES {
            chat.lines.pop_front();
        }
        chat.bump_lines();
        if let Some(m) = detected {
            self.record_moment(&channel, m);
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

    fn sample_moment(messages: u32) -> crate::moments::Moment {
        crate::moments::Moment {
            start: 0.0,
            messages,
            ratio: 3.5,
            top_words: vec!["GOLAZO".into()],
        }
    }

    #[test]
    fn record_moment_tracks_unread_only_outside_moments_tab() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.tab = super::ChatTab::Chat;
        chat.record_moment(sample_moment(20), Some(120.0), true);
        assert_eq!(chat.moments.len(), 1);
        assert_eq!(chat.unread_moments, 1);

        chat.tab = super::ChatTab::Moments;
        chat.record_moment(sample_moment(25), Some(150.0), true);
        assert_eq!(chat.moments.len(), 2);
        assert_eq!(
            chat.unread_moments, 1,
            "estando en la pestaña de momentos no debe incrementar los no leídos"
        );
    }

    #[test]
    fn record_moment_caps_history_at_60_newest() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        for n in 1..=65 {
            chat.record_moment(sample_moment(n), None, true);
        }
        assert_eq!(chat.moments.len(), 60);
        assert_eq!(chat.moments.first().map(|e| e.moment.messages), Some(6));
        assert_eq!(chat.moments.last().map(|e| e.moment.messages), Some(65));
    }

    #[test]
    fn record_moment_ignores_moment_when_disabled() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.record_moment(sample_moment(40), Some(80.0), false);
        assert!(chat.moments.is_empty());
        assert_eq!(chat.unread_moments, 0);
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
    fn followed_event_from_previous_session_or_user_is_rejected() {
        /// Época de sesión en la que se lanzó la consulta de canales seguidos.
        const EPOCH_A: u64 = 1;
        /// Época siguiente tras cerrar sesión o cambiar de cuenta.
        const EPOCH_B: u64 = 2;

        assert!(
            super::followed_matches_session(EPOCH_A, EPOCH_A, "cuenta_a", Some("cuenta_a")),
            "misma época y mismo usuario deben aceptarse"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_B, "cuenta_a", None),
            "tras cerrar sesión debe descartarse la respuesta tardía"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_B, "cuenta_a", Some("cuenta_b")),
            "tras cambiar de cuenta debe descartarse la respuesta de la cuenta anterior"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_B, "cuenta_a", Some("cuenta_a")),
            "si se cerró y volvió a iniciar sesión, la época antigua debe descartarse"
        );
        assert!(
            !super::followed_matches_session(EPOCH_A, EPOCH_A, "cuenta_a", None),
            "sin sesión activa nunca debe aceptarse una respuesta de seguidos"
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
