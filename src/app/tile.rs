//! Modelo de cada reproductor (`Tile`), tipos de fuente, estado, propiedades y utilidades de canal.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;

use super::ad_notice::TileAd;
use crate::config::Config;
use crate::mpv::{Mpv, MpvEvent};
use crate::streamlink::{self, ProbeError};
use crate::win::{self, PixelRect, RawHwnd};

pub const MAX_TILES: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Live {
        login: String,
    },
    Vod {
        id: String,
        login: String,
        title: String,
    },
    Clip {
        url: String,
        login: String,
        title: String,
    },
}

impl Source {
    pub fn login(&self) -> &str {
        match self {
            Source::Live { login } | Source::Vod { login, .. } | Source::Clip { login, .. } => {
                login
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TileStatus {
    Idle,
    Starting,
    Playing,
    Offline,
    Ended,
    Error(String),
}

/// Estado del reproductor, actualizado directamente desde la tarea IPC (sin repintar por cada
/// cambio de posición, para que la interfaz no consuma CPU de más).
#[derive(Debug, Clone, Default)]
pub struct Props {
    pub pause: bool,
    pub volume: f64,
    pub mute: bool,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub cache: Option<(f64, f64)>,
    /// Bytes ya leídos por delante de la posición actual.
    pub forward_bytes: u64,
    pub buffering: bool,
    pub video: Option<(u32, u32)>,
    pub idle: bool,
    pub vid_on: bool,
}

/// Aplica un cambio de propiedad. Devuelve `true` si conviene repintar ya.
pub(super) fn apply_prop(p: &mut Props, name: &str, v: &Value) -> bool {
    match name {
        "time-pos" => {
            p.time_pos = v.as_f64();
            false
        }
        "demuxer-cache-state" => {
            p.cache = crate::mpv::seekable_range(v);
            p.forward_bytes = crate::mpv::forward_bytes(v);
            false
        }
        "duration" => {
            p.duration = v.as_f64();
            false
        }
        "pause" => {
            p.pause = v.as_bool().unwrap_or(false);
            true
        }
        "volume" => {
            p.volume = v.as_f64().unwrap_or(p.volume);
            true
        }
        "mute" => {
            p.mute = v.as_bool().unwrap_or(false);
            true
        }
        "paused-for-cache" => {
            p.buffering = v.as_bool().unwrap_or(false);
            true
        }
        "video-params" => {
            p.video = v
                .get("w")
                .and_then(Value::as_u64)
                .zip(v.get("h").and_then(Value::as_u64))
                .map(|(w, h)| (w as u32, h as u32));
            true
        }
        "core-idle" => {
            p.idle = v.as_bool().unwrap_or(false);
            false
        }
        "vid" => {
            p.vid_on = !(v.as_bool() == Some(false) || v.as_str() == Some("no"));
            true
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub title: String,
    pub category: String,
    pub author: String,
}

pub enum PlayerEv {
    Mpv {
        mpv_gen: u64,
        ev: MpvEvent,
    },
    Probed {
        epoch: u64,
        result: Result<streamlink::Probe, ProbeError>,
    },
    Server {
        epoch: u64,
        result: Result<streamlink::LiveServer, String>,
    },
    Direct {
        epoch: u64,
        result: Result<streamlink::DirectProbe, ProbeError>,
        start: Option<f64>,
    },
    DiskCacheUpdated {
        epoch: u64,
        disk_cache: bool,
        result: Result<(), String>,
    },
    ClipSaved(Result<PathBuf, String>),
}

pub struct Tile {
    pub id: u64,
    pub(super) host: RawHwnd,
    pub(super) mpv: Option<Mpv>,
    pub(super) props: Arc<Mutex<Props>>,
    pub source: Option<Source>,
    pub(super) epoch: u64,
    pub status: TileStatus,
    pub qualities: Vec<String>,
    pub quality: String,
    pub(super) server: Option<tokio::process::Child>,
    /// Pausas publicitarias de ese Streamlink.
    pub(super) ad: TileAd,
    pub(super) last_rect: Option<PixelRect>,
    pub(super) hidden: bool,
    pub(super) placed: bool,
    pub meta: Meta,
    pub(super) last_vod_save: Instant,
    /// Calidad a la que volver al salir del modo escucha.
    pub listen_prev: Option<String>,
    /// Calidad a la que volver al enchufar el equipo (se bajó por ir con batería).
    pub battery_prev: Option<String>,
    /// Velocidad de reproducción (vídeos y clips).
    pub speed: f64,
    /// En el mosaico, se oye aunque no sea el enfocado.
    pub extra_audio: bool,
    /// Recorte aplicado a la ventana del vídeo: (ancho, alto, agujeros); vacío = sin recorte.
    cut: (i32, i32, Vec<PixelRect>),
    pub(super) log_slot: usize,
    /// Caché en disco confirmada para este tile (al arrancar o tras confirmación IPC en caliente).
    pub(super) disk_cache: bool,
    /// Calidad fijada manualmente para este recuadro (`None` = automática, según su papel).
    pub manual_quality: Option<String>,
    /// Época y estado objetivo (`true` activar, `false` desactivar) de la caché en disco en curso.
    pub(super) disk_cache_pending: Option<(u64, bool)>,
    /// Generación del proceso `mpv` activo en este recuadro para descartar eventos tardíos.
    pub(super) mpv_gen: u64,
    /// Arranque diferido hasta la primera pasada de `draw_tiles` (multi-canal).
    pub(super) pending_start: bool,
    /// Desde cuándo está en pausa el flujo cargado (para volver al directo al reanudar).
    pub(super) paused_since: Option<Instant>,
}

impl Tile {
    pub(super) fn new(
        id: u64,
        host: RawHwnd,
        mpv: Mpv,
        props: Arc<Mutex<Props>>,
        log_slot: usize,
        disk_cache: bool,
    ) -> Self {
        Self {
            id,
            host,
            mpv: Some(mpv),
            props,
            source: None,
            epoch: 0,
            status: TileStatus::Idle,
            qualities: Vec::new(),
            battery_prev: None,
            speed: 1.0,
            quality: "best".into(),
            server: None,
            ad: TileAd::default(),
            last_rect: None,
            hidden: true,
            placed: false,
            meta: Meta::default(),
            last_vod_save: Instant::now(),
            listen_prev: None,
            extra_audio: false,
            cut: (0, 0, Vec::new()),
            log_slot,
            disk_cache,
            manual_quality: None,
            disk_cache_pending: None,
            mpv_gen: 0,
            pending_start: false,
            paused_since: None,
        }
    }

    pub fn props(&self) -> Props {
        self.props.lock().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn live_login(&self) -> Option<&str> {
        match &self.source {
            Some(Source::Live { login }) => Some(login),
            _ => None,
        }
    }

    /// Canal cuyo chat se muestra con este reproductor (sólo directos).
    pub fn chat_login(&self) -> Option<&str> {
        self.live_login()
    }

    /// Ventana donde mpv dibuja este reproductor.
    pub fn host(&self) -> RawHwnd {
        self.host
    }

    pub fn set_video_enabled(&self, on: bool) {
        if let Some(m) = &self.mpv {
            m.set("vid", if on { "auto" } else { "no" });
        }
    }

    pub(super) fn mpv(&self) -> Option<&Mpv> {
        self.mpv.as_ref()
    }

    pub(super) fn set_muted(&self, muted: bool) {
        if let Some(m) = &self.mpv {
            m.set("mute", muted);
        }
    }

    pub(super) fn set_paused(&self, paused: bool) {
        if let Some(m) = &self.mpv {
            m.set("pause", paused);
        }
    }

    /// Detiene la reproducción sin cerrar el reproductor (se reanuda con `App::retry`): no se
    /// descarga nada mientras tanto y se descarta lo que estuviera arrancando.
    pub(super) fn stop_playback(&mut self) {
        self.epoch += 1;
        self.disk_cache_pending = None;
        self.pending_start = false;
        if let Some(mut s) = self.server.take() {
            let _ = s.start_kill();
        }
        if let Some(m) = &self.mpv {
            m.stop();
        }
        self.status = TileStatus::Starting;
    }

    /// Detiene el directo y cierra el proceso `mpv` al aparcar en la bandeja para liberar RAM.
    pub(super) fn park_stop(&mut self) {
        self.epoch += 1;
        self.mpv_gen += 1;
        self.disk_cache_pending = None;
        self.pending_start = false;
        self.paused_since = None;
        if let Some(mut s) = self.server.take() {
            let _ = s.start_kill();
        }
        drop(self.mpv.take());
        if let Ok(mut p) = self.props.lock() {
            p.pause = false;
            p.time_pos = None;
            p.cache = None;
            p.forward_bytes = 0;
            p.duration = None;
            p.video = None;
            p.buffering = false;
        }
        self.status = TileStatus::Idle;
    }

    /// Recorta su ventana de vídeo bajo `overlays` (píxeles de la ventana principal). Devuelve
    /// si queda algún recorte.
    pub(super) fn update_cut(&mut self, overlays: &[PixelRect]) -> bool {
        let want = match self.last_rect.filter(|_| !self.hidden) {
            Some(r) => {
                let holes = win::holes_in(r, overlays);
                if holes.is_empty() {
                    (0, 0, Vec::new())
                } else {
                    (r.w, r.h, holes)
                }
            }
            None => (0, 0, Vec::new()),
        };
        if self.cut != want {
            win::cut_holes(self.host, want.0, want.1, &want.2);
            self.cut = want;
        }
        !self.cut.2.is_empty()
    }

    pub(super) fn set_cut_state(&mut self, cut: (i32, i32, Vec<PixelRect>)) {
        self.cut = cut;
    }

    pub(super) fn label(&self) -> String {
        match &self.source {
            Some(Source::Live { login }) => login.clone(),
            Some(Source::Vod { title, .. }) | Some(Source::Clip { title, .. }) => title.clone(),
            None => "—".into(),
        }
    }
}

impl Drop for Tile {
    fn drop(&mut self) {
        if let Some(mut s) = self.server.take() {
            let _ = s.start_kill();
        }
        // `self.mpv` encola `quit` y al destruir `self.host` (`DestroyWindow`), `mpv` recibe
        // `CLOSE_WIN quit` para salir limpio sea cual sea el orden, sin bloquear la interfaz.
        drop(self.mpv.take());
        win::destroy(self.host);
    }
}

/// Valida y normaliza lo que el usuario escribe: "Ibai", "@ibai", "twitch.tv/ibai"…
pub fn parse_channel(input: &str) -> Option<String> {
    let s = input.trim().trim_end_matches('/');
    let s = s.rsplit('/').next().unwrap_or(s);
    let s = s
        .split('?')
        .next()
        .unwrap_or(s)
        .trim_start_matches('@')
        .to_lowercase();
    let valid =
        (1..=25).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some(s)
}

/// Minutos de retroceso que valen en un recuadro según lo que reproduce (`None` = sin
/// retroceso). El ajuste «Retroceso del directo» solo manda en los directos: los vídeos y
/// clips usan siempre los minutos elegidos. Sin fuente todavía, las reglas del directo.
pub(super) fn rewind_for(cfg: &Config, source: Option<&Source>) -> Option<u32> {
    match source {
        Some(Source::Vod { .. } | Source::Clip { .. }) => Some(cfg.rewind_minutes),
        Some(Source::Live { .. }) | None => cfg.rewind_window(),
    }
}

/// Decide si el reproductor `idx` debe usar caché de retroceso en disco (papel principal).
pub(super) fn tile_uses_disk_cache(idx: usize, focused: usize, total: usize) -> bool {
    total <= 1 || idx == focused
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;

    use super::*;

    pub(in crate::app) fn new_for_test(id: u64, login: &str) -> Tile {
        Tile {
            id,
            host: 0,
            mpv: None,
            props: Arc::new(Mutex::new(Props::default())),
            source: Some(Source::Live {
                login: login.into(),
            }),
            epoch: 1,
            status: TileStatus::Playing,
            qualities: vec!["1080p60".into(), "720p60".into(), "audio_only".into()],
            quality: "best".into(),
            server: None,
            ad: Default::default(),
            last_rect: None,
            hidden: false,
            placed: false,
            meta: Meta::default(),
            last_vod_save: Instant::now(),
            listen_prev: None,
            battery_prev: None,
            speed: 1.0,
            extra_audio: false,
            cut: (0, 0, Vec::new()),
            log_slot: 0,
            disk_cache: true,
            manual_quality: None,
            disk_cache_pending: None,
            mpv_gen: 0,
            pending_start: false,
            paused_since: None,
        }
    }

    #[test]
    fn parses_channel_inputs() {
        assert_eq!(parse_channel("Ibai").as_deref(), Some("ibai"));
        assert_eq!(parse_channel("@xQc ").as_deref(), Some("xqc"));
        assert_eq!(
            parse_channel("https://www.twitch.tv/auronplay").as_deref(),
            Some("auronplay")
        );
        assert_eq!(
            parse_channel("twitch.tv/caseoh_/").as_deref(),
            Some("caseoh_")
        );
        assert_eq!(
            parse_channel("https://www.twitch.tv/ibai?sr=a").as_deref(),
            Some("ibai")
        );
        assert_eq!(parse_channel("no válido"), None);
        assert_eq!(parse_channel(""), None);
    }

    #[test]
    fn props_parsing() {
        let mut p = Props::default();
        assert!(!apply_prop(&mut p, "time-pos", &json!(12.5)));
        assert_eq!(p.time_pos, Some(12.5));
        assert!(apply_prop(
            &mut p,
            "video-params",
            &json!({"w":1920,"h":1080})
        ));
        assert_eq!(p.video, Some((1920, 1080)));
        assert!(apply_prop(&mut p, "vid", &json!(false)));
        assert!(!p.vid_on);
        apply_prop(&mut p, "vid", &json!(1));
        assert!(p.vid_on);
        apply_prop(
            &mut p,
            "demuxer-cache-state",
            &json!({"seekable-ranges":[{"start":1.0,"end":9.0}]}),
        );
        assert_eq!(p.cache, Some((1.0, 9.0)));
    }

    #[test]
    fn rewind_setting_only_rules_live_streams() {
        let live = Source::Live {
            login: "ibai".into(),
        };
        let vod = Source::Vod {
            id: "123".into(),
            login: "ibai".into(),
            title: "VOD".into(),
        };
        let clip = Source::Clip {
            url: "https://clips.twitch.tv/Ejemplo".into(),
            login: "ibai".into(),
            title: "Jugada".into(),
        };
        for (rewind_enabled, live_window) in [(false, None), (true, Some(12))] {
            let cfg = Config {
                rewind_enabled,
                rewind_minutes: 12,
                ..Config::default()
            };
            assert_eq!(rewind_for(&cfg, Some(&live)), live_window);
            assert_eq!(rewind_for(&cfg, None), live_window);
            assert_eq!(rewind_for(&cfg, Some(&vod)), Some(12));
            assert_eq!(rewind_for(&cfg, Some(&clip)), Some(12));
        }
    }

    #[test]
    fn tile_disk_cache_role_follows_focus_and_single_tile() {
        /// Índice del primer reproductor del mosaico.
        const FIRST_IDX: usize = 0;
        /// Índice de un reproductor secundario del mosaico.
        const SECOND_IDX: usize = 1;
        /// Reproducción de un único directo.
        const SINGLE_TILE: usize = 1;
        /// Mosaico con varios directos activos.
        const MULTI_TILES: usize = 3;

        assert!(tile_uses_disk_cache(FIRST_IDX, FIRST_IDX, SINGLE_TILE));
        assert!(tile_uses_disk_cache(FIRST_IDX, FIRST_IDX, MULTI_TILES));
        assert!(tile_uses_disk_cache(SECOND_IDX, SECOND_IDX, MULTI_TILES));
        assert!(!tile_uses_disk_cache(SECOND_IDX, FIRST_IDX, MULTI_TILES));
        assert!(!tile_uses_disk_cache(FIRST_IDX, SECOND_IDX, MULTI_TILES));
    }
}
