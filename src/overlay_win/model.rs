#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlHit {
    SeekBar,
    PlayPause,
    SkipBack,
    SkipFwd,
    Mute,
    VolumeSlider,
    LiveBadge,
    QualityMenu,
    Speed,
    Clip,
    Pip,
    Listen,
    Chat,
    Theater,
    MoreMenu,
    Fullscreen,
}

#[derive(Debug, Clone)]
pub enum OverlayAction {
    TogglePlay,
    SeekAbsolute(f64),
    GoLive,
    Skip(f64),
    ToggleMute,
    SetVolume(f64),
    VolumeWheel(i32),
    ToggleQualityMenu,
    ToggleMoreMenu,
    NextSpeed,
    ResetSpeed,
    SaveClip,
    TogglePip,
    ToggleListen,
    ToggleChat,
    ToggleTheater,
    ToggleFullscreen,
    VideoClick,
    VideoDoubleClick,
    VideoRightClick,
    /// La capa nativa falló de forma irrecuperable y debe volverse a la barra integrada.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineState {
    pub live: bool,
    pub at_live: bool,
    pub lo: f64,
    pub hi: f64,
    pub buf_lo: f64,
    pub pos: f64,
    pub buf_start_frac: f32,
    pub pos_frac: f32,
    pub badge_or_clock: String,
}

impl TimelineState {
    /// Directo sin retroceso: no hay tramo que recorrer y la barra va llena.
    pub(super) fn is_fixed_line(&self) -> bool {
        self.live && self.hi <= self.lo && self.pos_frac >= 1.0
    }
}

impl Default for TimelineState {
    fn default() -> Self {
        Self {
            live: true,
            at_live: true,
            lo: 0.0,
            hi: 0.0,
            buf_lo: 0.0,
            pos: 0.0,
            buf_start_frac: 0.0,
            pos_frac: 0.0,
            badge_or_clock: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverlayViewState {
    pub paused: bool,
    pub muted: bool,
    pub volume: f64,
    pub buffering: bool,
    pub has_speed: bool,
    pub speed_on: bool,
    pub speed_label: String,
    pub quality_label: String,
    /// Lleva el ⚙ de calidad (no en el mosaico: allí va en la cabecera de cada recuadro).
    pub show_quality: bool,
    pub show_quality_label: bool,
    pub show_skip: bool,
    pub show_volume: bool,
    pub show_clip: bool,
    /// «Guardar clip» necesita el retroceso encendido: apagado se ve atenuado y no responde.
    pub clip_enabled: bool,
    pub show_speed: bool,
    pub show_pip: bool,
    pub show_listen: bool,
    pub show_chat: bool,
    pub show_theater: bool,
    pub show_more: bool,
    pub listening: bool,
    pub chat_shown: bool,
    pub chat_fits: bool,
    pub theater: bool,
    pub fullscreen: bool,
    pub quality_menu_open: bool,
    pub more_menu_open: bool,
    pub reduce_animations: bool,
    pub accent_rgb: [u8; 3],
    pub surface_rgb: [u8; 3],
    pub border_rgb: [u8; 3],
}

impl OverlayViewState {
    pub(super) fn popup_open(&self) -> bool {
        self.quality_menu_open || self.more_menu_open
    }
}

impl Default for OverlayViewState {
    fn default() -> Self {
        Self {
            paused: false,
            muted: false,
            volume: 100.0,
            buffering: false,
            has_speed: false,
            speed_on: false,
            speed_label: "1×".into(),
            quality_label: "Auto".into(),
            show_quality: true,
            show_quality_label: true,
            show_skip: true,
            show_volume: true,
            show_clip: true,
            clip_enabled: true,
            show_speed: false,
            show_pip: true,
            show_listen: false,
            show_chat: true,
            show_theater: true,
            show_more: false,
            listening: false,
            chat_shown: true,
            chat_fits: true,
            theater: false,
            fullscreen: false,
            quality_menu_open: false,
            more_menu_open: false,
            reduce_animations: false,
            accent_rgb: [139, 92, 246],
            surface_rgb: [25, 25, 34],
            border_rgb: [66, 62, 88],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FadeDir {
    None,
    In,
    Out,
}

pub type ActionSink = Box<dyn Fn(OverlayAction)>;
pub type TimelineSampler = Box<dyn Fn() -> Option<TimelineState>>;
