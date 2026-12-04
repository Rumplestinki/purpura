//! Reproductores: cada "tile" es un mpv incrustado en una ventana hija. Hasta 6 en mosaico.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Sense};
use serde_json::{Value, json};

use super::mosaic::TileAction;
use super::{App, Event, Page, layout, style, widgets};
use crate::helix;
use crate::mpv::{Mpv, MpvEvent, MpvOptions};
use crate::streamlink::{self, ProbeError, StreamOpts};
use crate::win::{self, PixelRect, RawHwnd};

pub const MAX_TILES: usize = 6;
/// Tope de posiciones guardadas de vídeos (VOD) en `config.json`.
const MAX_VOD_POSITIONS: usize = 200;
/// Índice del reproductor principal al abrir el primer vídeo o directo.
const PRIMARY_TILE_IDX: usize = 0;
/// Cantidad de reproductores cuando sólo hay uno abierto.
const SINGLE_TILE_COUNT: usize = 1;
/// Espera tras un clic en el vídeo antes de pausar: algo más que el tiempo de doble clic de
/// Windows, para que un doble clic sólo cambie la pantalla completa.
fn click_delay() -> Duration {
    win::double_click_time() + Duration::from_millis(30)
}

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
    pub buffering: bool,
    pub video: Option<(u32, u32)>,
    pub idle: bool,
    pub vid_on: bool,
}

/// Aplica un cambio de propiedad. Devuelve `true` si conviene repintar ya.
fn apply_prop(p: &mut Props, name: &str, v: &Value) -> bool {
    match name {
        "time-pos" => {
            p.time_pos = v.as_f64();
            false
        }
        "demuxer-cache-state" => {
            p.cache = crate::mpv::seekable_range(v);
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
    Mpv(MpvEvent),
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
    ClipSaved(Result<PathBuf, String>),
}

pub struct Tile {
    pub id: u64,
    host: RawHwnd,
    mpv: Option<Mpv>,
    props: Arc<Mutex<Props>>,
    pub source: Option<Source>,
    epoch: u64,
    pub status: TileStatus,
    pub qualities: Vec<String>,
    pub quality: String,
    server: Option<tokio::process::Child>,
    last_rect: Option<PixelRect>,
    hidden: bool,
    placed: bool,
    pub meta: Meta,
    last_vod_save: Instant,
    pub show_quality: bool,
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
    log_slot: usize,
    /// Caché en disco pedida para este tile (se actualiza al lanzar/recargar porque `set_property`
    /// no espera confirmación de mpv).
    pub(super) disk_cache: bool,
}

impl Tile {
    fn new(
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
            last_rect: None,
            hidden: true,
            placed: false,
            meta: Meta::default(),
            last_vod_save: Instant::now(),
            show_quality: false,
            listen_prev: None,
            extra_audio: false,
            cut: (0, 0, Vec::new()),
            log_slot,
            disk_cache,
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

    fn mpv(&self) -> Option<&Mpv> {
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
        if let Some(mut s) = self.server.take() {
            let _ = s.start_kill();
        }
        if let Some(m) = &self.mpv {
            m.stop();
        }
        self.status = TileStatus::Starting;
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

/// Decide si el reproductor `idx` debe usar caché de retroceso en disco (papel principal).
pub(super) fn tile_uses_disk_cache(idx: usize, focused: usize, total: usize) -> bool {
    total <= 1 || idx == focused
}

impl App {
    pub(super) fn tile_wants_disk_cache(&self, idx: usize) -> bool {
        tile_uses_disk_cache(idx, self.focused, self.tiles.len())
    }

    fn stream_opts(&self) -> StreamOpts {
        StreamOpts {
            low_latency: self.cfg.low_latency,
            codecs: self.cfg.codecs.clone(),
        }
    }

    fn build_mpv_options(
        &self,
        host: RawHwnd,
        muted: bool,
        slot: usize,
        disk_cache: bool,
    ) -> Result<MpvOptions, String> {
        let exe = self
            .tools
            .mpv
            .clone()
            .ok_or("No se encontró mpv. Instálalo con «winget install shinchiro.mpv» o indica la ruta en Ajustes.")?;
        let input_conf = self
            .tools
            .input_conf
            .clone()
            .ok_or("No se pudo preparar la configuración de mpv.")?;
        let no_media_controls = self.media.is_some()
            && crate::mpv::use_no_media_controls(self.tools.mpv_media_controls);
        Ok(MpvOptions {
            exe,
            wid: Some(host),
            volume: self.cfg.volume,
            muted,
            hwdec: self.cfg.hwdec,
            rewind_minutes: self.cfg.rewind_minutes,
            disk_cache,
            input_conf,
            // El registro de mpv es muy detallado: sólo se activa para diagnosticar problemas.
            log_file: std::env::var_os("PURPURA_MPV_LOG")
                .map(|_| crate::paths::logs_dir().join(format!("mpv-{slot}.log"))),
            // Con nuestra sesión de medios activa, la de mpv sobraría (saldrían dos).
            no_media_controls,
        })
    }

    fn spawn_mpv(
        &self,
        host: RawHwnd,
        id: u64,
        props: Arc<Mutex<Props>>,
        muted: bool,
        slot: usize,
        disk_cache: bool,
    ) -> Result<Mpv, String> {
        let opts = self.build_mpv_options(host, muted, slot, disk_cache)?;
        let video_enabled = self
            .power
            .tile_should_enable_video(self.cfg.audio_only_when_minimized, id);
        if let Ok(mut p) = props.lock() {
            p.vid_on = video_enabled;
        }
        let bridge = self.bridge.clone();
        let repaint = self.bridge.clone();
        Mpv::spawn_with_video(&self.bridge.rt, &opts, video_enabled, move |ev| match ev {
            MpvEvent::Prop(name, v) => {
                let important = props
                    .lock()
                    .map(|mut p| apply_prop(&mut p, &name, &v))
                    .unwrap_or(false);
                if important {
                    repaint.ctx.request_repaint();
                }
            }
            other => bridge.send(Event::Player {
                tile: id,
                ev: PlayerEv::Mpv(other),
            }),
        })
        .map_err(|e| format!("{e:#}"))
    }

    fn create_tile(&mut self, muted: bool, disk_cache: bool) -> Result<usize, String> {
        if self.tiles.len() >= MAX_TILES {
            return Err(format!(
                "El mosaico admite como máximo {MAX_TILES} directos."
            ));
        }
        let parent = self.main_hwnd.ok_or("La ventana aún no está lista.")?;
        let host = win::create_video_host(parent).map_err(|e| format!("{e:#}"))?;
        let id = self.next_tile_id;
        self.next_tile_id += 1;
        let slot = (0..MAX_TILES)
            .find(|s| !self.tiles.iter().any(|t| t.log_slot == *s))
            .unwrap_or(0);
        let props = Arc::new(Mutex::new(Props {
            volume: self.cfg.volume,
            mute: muted,
            vid_on: true,
            ..Default::default()
        }));
        let mpv = match self.spawn_mpv(host, id, props.clone(), muted, slot, disk_cache) {
            Ok(m) => m,
            Err(e) => {
                win::destroy(host);
                return Err(e);
            }
        };
        self.tiles
            .push(Tile::new(id, host, mpv, props, slot, disk_cache));
        Ok(self.tiles.len() - 1)
    }

    /// Índice del reproductor a usar: el indicado, el enfocado o uno nuevo.
    fn target_tile(&mut self, tile: Option<usize>) -> Option<usize> {
        if let Some(i) = tile.filter(|i| *i < self.tiles.len()) {
            return Some(i);
        }
        if !self.tiles.is_empty() {
            return Some(self.focused.min(self.tiles.len() - 1));
        }
        let disk_cache =
            tile_uses_disk_cache(PRIMARY_TILE_IDX, PRIMARY_TILE_IDX, SINGLE_TILE_COUNT);
        match self.create_tile(false, disk_cache) {
            Ok(i) => {
                self.focused = i;
                Some(i)
            }
            Err(e) => {
                self.notice(e);
                None
            }
        }
    }

    pub fn open_live(&mut self, tile: Option<usize>, input: &str) {
        let Some(login) = parse_channel(input) else {
            self.notice(format!(
                "«{}» no es un nombre de canal válido.",
                input.trim()
            ));
            return;
        };
        let Some(idx) = self.target_tile(tile) else {
            return;
        };
        self.cfg.remember_channel(&login);
        self.mark_dirty();
        self.ensure_chat(&login);
        let quality = if idx == self.focused {
            self.cfg.preferred_quality.clone()
        } else {
            self.cfg.secondary_quality.clone()
        };
        if let Some(v) = self.cfg.channel_volumes.get(&login).copied()
            && let Some(m) = self.tiles[idx].mpv()
        {
            m.set("volume", v);
        }
        self.start_capped(idx, Source::Live { login }, quality, None);
        self.prune_chats();
        if self.page != Page::Watch {
            self.navigate(Page::Watch);
        }
    }

    /// Abre un directo en un reproductor nuevo del mosaico (silenciado y en calidad secundaria).
    pub fn add_to_mosaic(&mut self, input: &str) {
        let Some(login) = parse_channel(input) else {
            return;
        };
        if self
            .tiles
            .iter()
            .any(|t| t.live_login() == Some(login.as_str()))
        {
            self.notice(format!("{login} ya está en el mosaico."));
            return;
        }
        if self.tiles.is_empty() {
            self.open_live(None, &login);
            return;
        }
        // Si se veía uno solo en grande, se vuelve al mosaico para ver el nuevo.
        self.solo = None;
        let next_idx = self.tiles.len();
        let disk_cache = tile_uses_disk_cache(next_idx, self.focused, next_idx + 1);
        match self.create_tile(true, disk_cache) {
            Ok(idx) => {
                self.ensure_chat(&login);
                self.cfg.remember_channel(&login);
                self.mark_dirty();
                let q = self.cfg.secondary_quality.clone();
                self.start_capped(idx, Source::Live { login }, q, None);
                if self.page != Page::Watch {
                    self.navigate(Page::Watch);
                }
            }
            Err(e) => self.notice(e),
        }
    }

    pub fn open_vod(&mut self, v: &helix::Video) {
        let Some(idx) = self.target_tile(None) else {
            return;
        };
        let start = self.cfg.vod_positions.get(&v.id).copied();
        crate::history::remember(
            &mut self.cfg.vod_history,
            crate::history::VodEntry::from_video(v),
        );
        self.mark_dirty();
        let q = self.cfg.preferred_quality.clone();
        self.start_capped(
            idx,
            Source::Vod {
                id: v.id.clone(),
                login: v.user_login.clone(),
                title: v.title.clone(),
            },
            q,
            start,
        );
        self.prune_chats();
        self.navigate(Page::Watch);
    }

    pub fn open_clip(&mut self, c: &helix::Clip, login: &str) {
        let Some(idx) = self.target_tile(None) else {
            return;
        };
        if !streamlink::valid_twitch_url(&c.url) {
            let tile = &mut self.tiles[idx];
            tile.stop_playback();
            tile.source = None;
            tile.status =
                TileStatus::Error("La URL del clip no es una dirección válida de Twitch.".into());
            self.prune_chats();
            self.navigate(Page::Watch);
            return;
        }
        self.start_source(
            idx,
            Source::Clip {
                url: c.url.clone(),
                login: login.to_string(),
                title: c.title.clone(),
            },
            "best".into(),
            None,
        );
        self.prune_chats();
        self.navigate(Page::Watch);
    }

    pub(super) fn start_source(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        start: Option<f64>,
    ) {
        let Some(sl) = self.tools.streamlink.clone() else {
            if let Some(t) = self.tiles.get_mut(idx) {
                t.status = TileStatus::Error(
                    "No se encontró Streamlink. Instálalo con «winget install Streamlink.Streamlink».".into(),
                );
            }
            return;
        };
        if !self.ensure_tile_mpv(idx) {
            return;
        }
        let (tile_id, epoch) = self.reset_tile_for_source(idx, source.clone(), quality.clone());
        let light = self.cfg.light_mosaic && idx != self.focused && self.tiles.len() > 1;
        self.spawn_source_tasks(SourceLaunch {
            sl,
            tile_id,
            epoch,
            source,
            quality,
            start,
            light,
        });
    }

    fn ensure_tile_mpv(&mut self, idx: usize) -> bool {
        let respawn = self.tiles[idx].mpv.as_mut().is_none_or(|m| !m.is_running());
        if !respawn {
            return true;
        }
        let t = &self.tiles[idx];
        let (host, id, props, muted, slot) = (
            t.host,
            t.id,
            t.props.clone(),
            idx != self.focused && !t.extra_audio,
            t.log_slot,
        );
        let disk_cache = self.tile_wants_disk_cache(idx);
        match self.spawn_mpv(host, id, props, muted, slot, disk_cache) {
            Ok(m) => {
                self.tiles[idx].mpv = Some(m);
                self.tiles[idx].disk_cache = disk_cache;
                true
            }
            Err(e) => {
                self.tiles[idx].status = TileStatus::Error(e);
                false
            }
        }
    }

    fn reset_tile_for_source(&mut self, idx: usize, source: Source, quality: String) -> (u64, u64) {
        let want_disk_cache = self.tile_wants_disk_cache(idx);
        let tile = &mut self.tiles[idx];
        tile.epoch += 1;
        if let Some(mut s) = tile.server.take()
            && let Err(e) = s.start_kill()
        {
            log::debug!("no se pudo detener el proceso anterior de streamlink: {e}");
        }
        if let Some(m) = tile.mpv() {
            m.stop();
        }
        if let Ok(mut p) = tile.props.lock() {
            p.time_pos = None;
            p.cache = None;
            p.duration = None;
            p.video = None;
        }
        tile.source = Some(source);
        tile.status = TileStatus::Starting;
        if tile.speed != 1.0 {
            tile.speed = 1.0;
            if let Some(m) = tile.mpv() {
                m.set("speed", 1.0);
            }
        }
        apply_source_role_state(
            &mut tile.quality,
            &mut tile.disk_cache,
            quality,
            want_disk_cache,
        );
        tile.show_quality = false;
        tile.meta = Meta::default();
        (tile.id, tile.epoch)
    }

    fn spawn_source_tasks(&self, launch: SourceLaunch) {
        let SourceLaunch {
            sl,
            tile_id,
            epoch,
            source,
            quality,
            start,
            light,
        } = launch;
        match source {
            Source::Live { login } if !light => {
                let url = streamlink::channel_url(&login);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                self.spawn_live_server_tasks(sl, tile_id, epoch, url, fallbacks);
            }
            Source::Live { login } => {
                let url = streamlink::channel_url(&login);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                self.spawn_direct_task(sl, tile_id, epoch, url, fallbacks, None);
            }
            Source::Vod { id, .. } => {
                let url = streamlink::vod_url(&id);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                self.spawn_direct_task(sl, tile_id, epoch, url, fallbacks, start);
            }
            Source::Clip { url, .. } => {
                self.spawn_direct_task(sl, tile_id, epoch, url, "best".into(), None);
            }
        }
    }

    fn spawn_live_server_tasks(
        &self,
        sl: PathBuf,
        tile_id: u64,
        epoch: u64,
        url: String,
        fallbacks: String,
    ) {
        let opts = self.stream_opts();
        let (b1, sl2, opts2, url2) = (self.bridge.clone(), sl.clone(), opts.clone(), url.clone());
        self.bridge.spawn(async move {
            let result = streamlink::probe(&sl2, &url2, &opts2).await;
            b1.send(Event::Player {
                tile: tile_id,
                ev: PlayerEv::Probed { epoch, result },
            });
        });
        let b2 = self.bridge.clone();
        self.bridge.spawn(async move {
            let result = streamlink::start_live_server(&sl, &url, &fallbacks, &opts)
                .await
                .map_err(|e| format!("{e:#}"));
            b2.send(Event::Player {
                tile: tile_id,
                ev: PlayerEv::Server { epoch, result },
            });
        });
    }

    fn spawn_direct_task(
        &self,
        sl: PathBuf,
        tile_id: u64,
        epoch: u64,
        url: String,
        quality: String,
        start: Option<f64>,
    ) {
        let opts = self.stream_opts();
        let b = self.bridge.clone();
        self.bridge.spawn(async move {
            let result = streamlink::probe_direct(&sl, &url, &quality, &opts).await;
            b.send(Event::Player {
                tile: tile_id,
                ev: PlayerEv::Direct {
                    epoch,
                    result,
                    start,
                },
            });
        });
    }

    /// Cambio de calidad elegido a mano: se respeta aunque se vaya con batería.
    pub fn set_quality(&mut self, idx: usize, quality: &str) {
        if let Some(t) = self.tiles.get_mut(idx) {
            t.battery_prev = None;
        }
        self.restart_with_quality(idx, quality);
    }

    pub(super) fn restart_with_quality(&mut self, idx: usize, quality: &str) {
        let Some(t) = self.tiles.get(idx) else { return };
        let Some(source) = t.source.clone() else {
            return;
        };
        let start = match source {
            Source::Vod { .. } => t.props().time_pos,
            _ => None,
        };
        self.start_source(idx, source, quality.to_string(), start);
    }

    pub fn retry(&mut self, idx: usize) {
        if let Some(t) = self.tiles.get(idx)
            && let Some(source) = t.source.clone()
        {
            let q = t.quality.clone();
            self.start_source(idx, source, q, None);
        }
    }

    pub fn close_tile(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        self.save_vod_position(idx);
        if self.solo == Some(self.tiles[idx].id) {
            self.solo = None;
        }
        let had_sound = self.tiles.get(self.focused).map(|t| t.id);
        self.tiles.remove(idx);
        // Si sólo queda uno que estaba silenciado por ser secundario, vuelve a sonar (si era
        // el principal, se respeta su silencio).
        if let [last] = self.tiles.as_slice()
            && Some(last.id) != had_sound
            && !last.extra_audio
        {
            last.set_muted(false);
        }
        if self.tiles.is_empty() {
            self.focused = 0;
            let ctx = self.bridge.ctx.clone();
            if self.fullscreen {
                self.toggle_fullscreen(&ctx);
            }
            if self.pip.is_some() {
                self.toggle_pip(&ctx);
            }
            if self.page == Page::Watch {
                self.go_back();
            }
        } else {
            if self.focused >= idx && self.focused > 0 {
                self.focused -= 1;
            }
            self.focus_tile(self.focused.min(self.tiles.len() - 1));
            // Puede cambiar el del primer puesto (o quedar uno solo).
            self.apply_roles();
        }
        self.prune_chats();
    }

    /// Da el foco (audio y chat) a un reproductor del mosaico.
    pub fn focus_tile(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        self.focused = idx;
        if self.tiles.len() > 1 {
            for (i, t) in self.tiles.iter().enumerate() {
                t.set_muted(i != idx && !t.extra_audio);
            }
        }
        // La calidad preferida va con el foco (sonido y chat); los demás, a la de los demás.
        // Sólo cuando cambia el foco, y sólo se recargan los que cambian de calidad.
        let id = self.tiles[idx].id;
        if self.role_focus != Some(id) {
            self.role_focus = Some(id);
            self.apply_roles();
        }
    }

    /// Pasa `idx` al primer puesto (el grande con «poner en principal») y le da el foco.
    pub fn make_main(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        if idx != 0 {
            self.tiles.swap(0, idx);
            for t in &mut self.tiles {
                t.last_rect = None;
            }
        }
        self.focus_tile(0);
        // Con el principal grande, el que deja el primer puesto también cambia de papel.
        self.apply_roles();
    }

    pub(super) fn tile_index(&self, id: u64) -> Option<usize> {
        self.tiles.iter().position(|t| t.id == id)
    }

    pub(super) fn handle_player(&mut self, id: u64, ev: PlayerEv) {
        let Some(idx) = self.tile_index(id) else {
            // Reproductor ya cerrado: si llega un servidor de streamlink, se descarta (se mata al soltarlo).
            return;
        };
        match ev {
            PlayerEv::Probed { epoch, result } => self.handle_probed(idx, epoch, result),
            PlayerEv::Server { epoch, result } => self.handle_server(idx, epoch, result),
            PlayerEv::Direct {
                epoch,
                result,
                start,
            } => self.handle_direct(idx, epoch, result, start),
            PlayerEv::ClipSaved(result) => match result {
                Ok(path) => {
                    if let Some(m) = self.tiles[idx].mpv() {
                        m.show_text("Clip guardado");
                    }
                    self.notice(format!("Clip guardado en {}", path.display()));
                }
                Err(e) => self.notice(format!("No se pudo guardar el clip: {e}")),
            },
            PlayerEv::Mpv(ev) => self.handle_mpv(idx, ev),
        }
    }

    fn handle_probed(
        &mut self,
        idx: usize,
        epoch: u64,
        result: Result<streamlink::Probe, ProbeError>,
    ) {
        let tile = &mut self.tiles[idx];
        if tile.epoch != epoch {
            return;
        }
        match result {
            Ok(p) => apply_probe_meta(tile, p),
            Err(ProbeError::Offline) => mark_live_offline(tile),
            Err(ProbeError::Failed(e)) => log::warn!("probe: {e}"),
        }
    }

    fn handle_server(
        &mut self,
        idx: usize,
        epoch: u64,
        result: Result<streamlink::LiveServer, String>,
    ) {
        let want_disk_cache = self.tile_wants_disk_cache(idx);
        let rewind_minutes = self.cfg.rewind_minutes;
        let tile = &mut self.tiles[idx];
        if tile.epoch != epoch || tile.status == TileStatus::Offline {
            return; // el servidor sobrante se mata al soltarlo
        }
        match result {
            Ok(server) => {
                apply_tile_cache_before_load(tile, want_disk_cache, rewind_minutes);
                if let Some(m) = tile.mpv() {
                    m.load(&server.url, &[]);
                }
                tile.server = Some(server.child);
            }
            Err(e) => {
                tile.status =
                    if e.contains("No playable streams") || e.contains("could not be found") {
                        TileStatus::Offline
                    } else {
                        TileStatus::Error(e)
                    };
            }
        }
    }

    fn handle_direct(
        &mut self,
        idx: usize,
        epoch: u64,
        result: Result<streamlink::DirectProbe, ProbeError>,
        start: Option<f64>,
    ) {
        /// Umbral mínimo en segundos para reanudar un vídeo desde la posición guardada.
        const MIN_RESUME_SECS: f64 = 5.0;
        let want_disk_cache = self.tile_wants_disk_cache(idx);
        let rewind_minutes = self.cfg.rewind_minutes;
        let tile = &mut self.tiles[idx];
        if should_ignore_direct_result(tile.epoch, epoch, tile.source.as_ref(), &tile.status) {
            return;
        }
        match result {
            Ok(direct) => {
                if should_store_direct_meta(tile.source.as_ref()) {
                    apply_probe_meta(tile, direct.probe);
                }
                let opts: Vec<(&str, String)> = start
                    .filter(|s| *s > MIN_RESUME_SECS)
                    .map(|s| vec![("start", format!("{s:.1}"))])
                    .unwrap_or_default();
                apply_tile_cache_before_load(tile, want_disk_cache, rewind_minutes);
                if let Some(m) = tile.mpv() {
                    m.load(&direct.url, &opts);
                }
            }
            Err(err) => {
                let status = direct_error_status(tile.source.as_ref(), err);
                if status == TileStatus::Offline {
                    mark_live_offline(tile);
                } else {
                    tile.status = status;
                }
            }
        }
    }

    fn handle_mpv(&mut self, idx: usize, ev: MpvEvent) {
        match ev {
            MpvEvent::Event(name, msg) => self.handle_mpv_event(idx, &name, &msg),
            MpvEvent::Input(args) => {
                let ctx = self.bridge.ctx.clone();
                match args.first().map(String::as_str) {
                    Some(name) if win::VideoMouse::from_mpv(name).is_some() => {
                        if let Some(g) = win::VideoMouse::from_mpv(name) {
                            self.video_gesture(idx, g, &ctx);
                        }
                    }
                    Some("key") => {
                        if let Some(k) = args.get(1) {
                            self.player_key(Some(idx), k, &ctx);
                        }
                    }
                    _ => {}
                }
            }
            MpvEvent::Closed => {
                self.mark_mpv_closed(idx, "El reproductor se cerró inesperadamente.".into());
            }
            MpvEvent::StartupExited(code) => {
                self.mark_mpv_closed(idx, startup_exit_message(code));
            }
            MpvEvent::Prop(..) => {}
        }
    }

    fn handle_mpv_event(&mut self, idx: usize, name: &str, msg: &Value) {
        let tile = &mut self.tiles[idx];
        match name {
            "file-loaded" | "playback-restart" => {
                if tile.status == TileStatus::Starting {
                    tile.status = TileStatus::Playing;
                }
            }
            "end-file" => {
                let reason = msg.get("reason").and_then(Value::as_str).unwrap_or("");
                match reason {
                    "eof" if tile.status == TileStatus::Playing => {
                        if matches!(tile.source, Some(Source::Live { .. })) {
                            tile.status = TileStatus::Ended;
                        }
                    }
                    "error" if tile.status != TileStatus::Offline => {
                        let err = msg
                            .get("file_error")
                            .and_then(Value::as_str)
                            .unwrap_or("error de reproducción");
                        tile.status = TileStatus::Error(format!("mpv: {err}"));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn mark_mpv_closed(&mut self, idx: usize, msg: String) {
        let tile = &mut self.tiles[idx];
        tile.mpv = None;
        if !matches!(tile.status, TileStatus::Offline | TileStatus::Idle) {
            tile.status = TileStatus::Error(msg);
        }
    }

    pub(super) fn player_tick(&mut self) {
        for t in &mut self.tiles {
            if t.status == TileStatus::Starting && t.props().time_pos.is_some_and(|p| p > 0.0) {
                t.status = TileStatus::Playing;
            }
        }
        let due: Vec<usize> = self
            .tiles
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                matches!(t.source, Some(Source::Vod { .. }))
                    && t.last_vod_save.elapsed() > Duration::from_secs(10)
            })
            .map(|(i, _)| i)
            .collect();
        for i in due {
            self.save_vod_position(i);
        }
    }

    fn save_vod_position(&mut self, idx: usize) {
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        t.last_vod_save = Instant::now();
        let Some(Source::Vod { id, .. }) = &t.source else {
            return;
        };
        let p = t.props();
        if let (Some(pos), Some(dur)) = (p.time_pos, p.duration) {
            let id = id.clone();
            if pos > 30.0 && pos < dur - 30.0 {
                self.cfg.vod_positions.insert(id.clone(), pos);
            } else {
                self.cfg.vod_positions.remove(&id);
            }
            while self.cfg.vod_positions.len() > MAX_VOD_POSITIONS {
                let Some(victim) = self.cfg.vod_positions.keys().find(|k| *k != &id).cloned()
                else {
                    break;
                };
                self.cfg.vod_positions.remove(&victim);
            }
            self.mark_dirty();
        }
    }

    pub(super) fn save_positions_on_exit(&mut self) {
        for i in 0..self.tiles.len() {
            self.save_vod_position(i);
        }
    }

    // ------------------------------------------------------------ acciones

    /// Ratón sobre el vídeo: clic pausa o reanuda (o enfoca otro directo del mosaico), doble
    /// clic cambia la pantalla completa, clic derecho pausa y la rueda cambia el volumen.
    pub(super) fn video_gesture(&mut self, idx: usize, g: win::VideoMouse, ctx: &egui::Context) {
        use win::VideoMouse;
        match g {
            VideoMouse::Click => {
                // Si el primer clic recargó el vídeo (al darle el foco sube de calidad), el
                // segundo ya no llega como doble clic: se reconoce aquí por el tiempo.
                let id = self.tiles.get(idx).map(|t| t.id);
                if let (Some(id), Some((last, at))) = (id, self.last_click)
                    && id == last
                    && at.elapsed() <= win::double_click_time()
                {
                    return self.video_gesture(idx, VideoMouse::DoubleClick, ctx);
                }
                self.last_click = id.map(|id| (id, Instant::now()));
                if let Some(main) = self.main_hwnd {
                    win::reclaim_focus(main);
                }
                // egui no ve este clic (es de la ventana del vídeo): soltar el foco del cuadro
                // del chat, para que los atajos vuelvan a funcionar, y cerrar los menús.
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id);
                    }
                });
                egui::Popup::close_all(ctx);
                let was_focused = idx == self.focused;
                self.focus_tile(idx);
                if self.page != Page::Watch && self.pip.is_none() {
                    self.navigate(Page::Watch);
                } else if was_focused && !self.just_double_clicked() {
                    // Pausa o reanuda, pero no al momento: si llega el segundo clic de un doble
                    // clic (pantalla completa), no se pausa.
                    if let Some(t) = self.tiles.get(idx) {
                        self.pending_click = Some((t.id, Instant::now()));
                        ctx.request_repaint_after(click_delay());
                    }
                }
            }
            VideoMouse::DoubleClick => {
                self.last_click = None;
                self.pending_click = None;
                self.last_dblclick = Some(Instant::now());
                if self.tiles.len() > 1 {
                    // En el mosaico: ver ese solo en grande, o volver a verlos todos.
                    if self.solo_idx().is_some() {
                        self.back_to_mosaic();
                    } else {
                        self.show_only(idx);
                    }
                } else {
                    self.toggle_fullscreen(ctx);
                }
            }
            // En el mosaico: ponerlo en principal (arriba y más grande); en el principal,
            // alterna con la cuadrícula. Fuera del mosaico, pausa.
            VideoMouse::RightClick if self.tiles.len() > 1 && self.solo_idx().is_none() => {
                egui::Popup::close_all(ctx);
                self.tile_action(idx, TileAction::Feature);
            }
            VideoMouse::RightClick => self.player_key(Some(idx), "space", ctx),
            // El volumen es el del directo con sonido: en el mosaico, girar sobre otro no lo
            // activa (sonarían dos a la vez).
            VideoMouse::Wheel(steps) => {
                let target = if self.audible(idx) { idx } else { self.focused };
                self.change_volume(target, 5.0 * f64::from(steps));
            }
        }
    }

    fn just_double_clicked(&self) -> bool {
        self.last_dblclick
            .is_some_and(|t| t.elapsed() < click_delay())
    }

    /// Clic en el vídeo: pasado el tiempo de doble clic sin que llegue el segundo, pausa o
    /// reanuda.
    pub(super) fn click_tick(&mut self, ctx: &egui::Context) {
        let Some((id, at)) = self.pending_click else {
            return;
        };
        let left = click_delay().saturating_sub(at.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        self.pending_click = None;
        // Por identificador: en ese rato el directo pudo cambiar de sitio o cerrarse.
        if let Some(idx) = self.tiles.iter().position(|t| t.id == id) {
            self.player_key(Some(idx), "space", ctx);
        }
    }

    fn change_volume(&mut self, idx: usize, delta: f64) {
        let Some(t) = self.tiles.get(idx) else { return };
        let v = (t.props().volume + delta).clamp(0.0, 130.0);
        self.set_volume(idx, v);
    }

    /// Velocidad de reproducción (sólo vídeos y clips: un directo no puede adelantarse).
    pub(super) fn set_speed(&mut self, idx: usize, speed: f64) {
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        if matches!(t.source, Some(Source::Live { .. })) {
            return;
        }
        t.speed = speed;
        if let Some(m) = t.mpv() {
            m.set("speed", speed);
        }
    }

    pub(super) fn set_volume(&mut self, idx: usize, v: f64) {
        let Some(t) = self.tiles.get(idx) else { return };
        if let Some(m) = t.mpv() {
            m.set("volume", v);
            m.set("mute", false);
            m.show_text(&format!("Volumen {v:.0}%"));
        }
        if let Ok(mut p) = t.props.lock() {
            p.volume = v;
        }
        let login = t.live_login().map(str::to_string);
        // El volumen por defecto es el del directo principal.
        if idx == self.focused {
            self.cfg.volume = v;
        }
        if let Some(l) = login {
            let open: Vec<String> = self
                .tiles
                .iter()
                .filter_map(|tile| tile.live_login().map(str::to_string))
                .collect();
            let open_refs: Vec<&str> = open.iter().map(String::as_str).collect();
            self.cfg.set_channel_volume(l, v, &open_refs);
        }
        self.mark_dirty();
    }

    pub fn player_key(&mut self, idx: Option<usize>, key: &str, ctx: &egui::Context) {
        let idx = idx.unwrap_or(self.focused);
        match key {
            "f" => return self.toggle_fullscreen(ctx),
            "p" => return self.toggle_pip(ctx),
            "t" => return self.toggle_theater(),
            "h" => return self.toggle_chat(),
            "a" => return self.toggle_listen(idx),
            "i" => return self.toggle_about(),
            "esc" => {
                if self.fullscreen {
                    self.toggle_fullscreen(ctx);
                } else if self.pip.is_some() {
                    self.toggle_pip(ctx);
                } else if self.solo_idx().is_some() {
                    self.back_to_mosaic();
                } else if self.theater_active() {
                    self.toggle_theater();
                }
                return;
            }
            _ => {}
        }
        let Some(t) = self.tiles.get(idx) else { return };
        let Some(m) = t.mpv() else { return };
        match key {
            "space" => m.command(json!(["cycle", "pause"])),
            "m" => m.command(json!(["cycle", "mute"])),
            "left" => self.seek_relative(idx, -10.0),
            "right" => self.seek_relative(idx, 10.0),
            "up" => self.change_volume(idx, 5.0),
            "down" => self.change_volume(idx, -5.0),
            "c" => self.save_clip(idx, None),
            "l" => self.go_live(idx),
            _ => {}
        }
    }

    pub fn seek_relative(&mut self, idx: usize, secs: f64) {
        let Some(t) = self.tiles.get(idx) else { return };
        let p = t.props();
        if let (Some(m), Some(pos)) = (t.mpv(), p.time_pos) {
            let mut target = pos + secs;
            if let Some((s, e)) = p
                .cache
                .filter(|_| matches!(t.source, Some(Source::Live { .. })))
            {
                target = target.clamp(s + 0.5, (e - 1.0).max(s + 0.5));
            }
            m.command(json!(["seek", target, "absolute"]));
        }
    }

    pub fn seek_absolute(&mut self, idx: usize, target: f64) {
        if let Some(m) = self.tiles.get(idx).and_then(|t| t.mpv()) {
            m.command(json!(["seek", target, "absolute"]));
        }
    }

    pub fn go_live(&mut self, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        if let (Some(m), Some((_, end))) = (t.mpv(), t.props().cache) {
            m.command(json!(["seek", (end - 1.5).max(0.0), "absolute"]));
            m.set("pause", false);
        }
    }

    /// Guarda un clip local desde la caché: los últimos N segundos, o alrededor de `around`.
    pub fn save_clip(&mut self, idx: usize, around: Option<f64>) {
        let Some(t) = self.tiles.get(idx) else { return };
        let p = t.props();
        let Some((cs, ce)) = p.cache else {
            self.notice("Todavía no hay vídeo suficiente en el búfer.");
            return;
        };
        let Some(handle) = t.mpv().map(|m| m.handle()) else {
            return;
        };
        let len = self.cfg.clip_seconds as f64;
        let (start, end) = match around {
            Some(at) => ((at - len * 0.6).max(cs), (at + len * 0.4).min(ce)),
            None => {
                let end = p.time_pos.map(|x| (x + 2.0).min(ce)).unwrap_or(ce);
                ((end - len).max(cs), end)
            }
        };
        if end - start < 2.0 {
            self.notice("Ese momento ya no está en el búfer.");
            return;
        }
        let dir = self.cfg.clips_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.notice(format!("No se pudo crear {}: {e}", dir.display()));
            return;
        }
        let name = t
            .source
            .as_ref()
            .map(|s| s.login().to_string())
            .unwrap_or_else(|| "clip".into());
        let path = dir.join(format!(
            "{name}_{}.ts",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
        let (b, id) = (self.bridge.clone(), t.id);
        self.bridge.spawn(async move {
            let result = handle
                .request(json!([
                    "dump-cache",
                    start,
                    end,
                    path.display().to_string()
                ]))
                .await
                .map(|_| path)
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Player {
                tile: id,
                ev: PlayerEv::ClipSaved(result),
            });
        });
    }

    // ------------------------------------------------------------ colocación de ventanas

    pub(super) fn begin_placement(&mut self) {
        for t in &mut self.tiles {
            t.placed = false;
        }
    }

    pub(super) fn place(&mut self, idx: usize, rect: egui::Rect, ppp: f32) {
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        let r = super::mosaic::pixel_rect(rect, ppp);
        if t.hidden || t.last_rect != Some(r) {
            win::place(t.host, r);
            t.last_rect = Some(r);
            t.hidden = false;
        }
        t.placed = true;
    }

    pub(super) fn end_placement(&mut self) {
        for t in &mut self.tiles {
            if !t.placed && !t.hidden {
                win::hide(t.host);
                t.hidden = true;
            }
        }
    }

    /// ¿Debe verse la ventana de mpv? Sólo cuando hay imagen; si no, se dibuja el estado con egui.
    pub(super) fn shows_video(t: &Tile) -> bool {
        t.status == TileStatus::Playing && t.props().video.is_some() && t.props().vid_on
    }

    pub(super) fn place_tiles_for_mini(&mut self) {
        self.begin_placement();
        if let (Some(rect), Some(t)) = (self.mini_rect(), self.tiles.get(self.focused))
            && Self::shows_video(t)
        {
            let ppp = self.bridge.ctx.pixels_per_point();
            self.place(self.focused, rect, ppp);
        }
        self.end_placement();
    }

    // ------------------------------------------------------------ dibujo

    pub(super) fn page_empty_watch(&mut self, ui: &mut egui::Ui) {
        widgets::section_title(ui, "Nada en reproducción");
        ui.label(widgets::dim(
            "Abre un canal desde la barra lateral o la página de inicio.",
        ));
    }

    /// Dibuja `add` dentro de `rect` con fondo propio. Se usa en lugar de paneles anidados
    /// porque egui 0.38 coloca mal los paneles inferiores dentro de otro panel.
    pub(super) fn strip(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        fill: Color32,
        margin: egui::Vec2,
        add: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        ui.painter().rect_filled(rect, 0, fill);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(margin))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(rect);
        add(self, &mut child);
    }

    pub(super) fn draw_watch(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        // En modo cine no hay franja de información: todo el sitio es para el vídeo.
        let theater = self.theater_active();
        let info_h = if theater { 0.0 } else { layout::INFO_H };
        let about_fits = layout::about_height(full.height());
        let about_h = about_fits.filter(|_| self.cfg.about_open && !theater);
        let login = self
            .tiles
            .get(focused)
            .and_then(|t| t.source.as_ref())
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        let video_room = full.height() - info_h - layout::CONTROLS_H - about_h.unwrap_or(0.0);
        // Un solo vídeo más estrecho que la zona: la información va justo debajo, sin franjas.
        let spare = match (theater, self.tiles.as_slice()) {
            (false, [t]) => {
                let aspect = t
                    .props()
                    .video
                    .filter(|(w, h)| *w > 0 && *h > 0)
                    .map_or(16.0 / 9.0, |(w, h)| w as f32 / h as f32);
                layout::spare_below_video(full.width(), video_room, aspect)
            }
            _ => 0.0,
        };
        let row = |top: f32, h: f32| {
            egui::Rect::from_min_size(egui::pos2(full.left(), top), egui::vec2(full.width(), h))
        };
        let area = row(full.top(), video_room - spare);
        let controls_rect = row(area.bottom(), layout::CONTROLS_H);
        let info_rect = row(controls_rect.bottom(), info_h);
        // «Acerca de» aprovecha también el hueco que sobra bajo el vídeo.
        let about_rect = egui::Rect::from_min_max(
            egui::pos2(full.left(), info_rect.bottom()),
            full.right_bottom(),
        );
        if info_h > 0.0 {
            self.strip(
                ui,
                info_rect,
                style::panel(),
                egui::vec2(12.0, 8.0),
                |a, ui| a.draw_info(ui, focused, about_fits.is_some()),
            );
        }
        if about_h.is_some() && !login.is_empty() {
            self.strip(
                ui,
                about_rect,
                style::bg(),
                egui::vec2(16.0, 12.0),
                |a, ui| a.draw_about_strip(ui, &login),
            );
            ui.painter().hline(
                about_rect.x_range(),
                about_rect.top(),
                egui::Stroke::new(1.0, style::border()),
            );
        }
        self.strip(
            ui,
            controls_rect,
            style::panel(),
            egui::vec2(8.0, 4.0),
            |a, ui| a.draw_controls(ui, focused),
        );
        ui.painter().rect_filled(area, 0, Color32::BLACK);
        self.draw_tiles(ui, area);
        self.end_placement();
    }

    pub(super) fn draw_fullscreen(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let (area, controls_rect) = full.split_top_bottom_at_y(full.bottom() - layout::CONTROLS_H);
        self.strip(
            ui,
            controls_rect,
            Color32::from_rgb(8, 8, 10),
            egui::vec2(8.0, 4.0),
            |a, ui| a.draw_controls(ui, focused),
        );
        ui.painter().rect_filled(area, 0, Color32::BLACK);
        self.draw_tiles(ui, area);
        self.end_placement();
    }

    pub(super) fn draw_pip(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let ctx = ui.ctx().clone();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        egui::Panel::top("pip_bar")
            .exact_size(26.0)
            .frame(
                egui::Frame::new()
                    .fill(style::panel())
                    .inner_margin(egui::Margin::symmetric(6, 2)),
            )
            .show(ui, |ui| {
                let bar = ui.max_rect();
                let drag = ui.interact(bar, egui::Id::unique("pip_drag"), Sense::click_and_drag());
                if drag.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    self.toggle_pip(&ctx);
                }
                ui.horizontal_centered(|ui| {
                    let label = self
                        .tiles
                        .get(focused)
                        .map(|t| t.label())
                        .unwrap_or_default();
                    ui.label(RichText::new(label).family(style::bold()).size(12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("✕")
                            .on_hover_text("Cerrar reproductor")
                            .clicked()
                        {
                            self.toggle_pip(&ctx);
                            self.close_tile(focused);
                        }
                        if ui
                            .small_button("⤢")
                            .on_hover_text("Salir del modo flotante (P)")
                            .clicked()
                        {
                            self.toggle_pip(&ctx);
                        }
                        let p = self
                            .tiles
                            .get(focused)
                            .map(|t| t.props())
                            .unwrap_or_default();
                        if ui.small_button(if p.mute { "🔇" } else { "🔊" }).clicked() {
                            self.player_key(Some(focused), "m", &ctx);
                        }
                        if ui.small_button(if p.pause { "▶" } else { "⏸" }).clicked() {
                            self.player_key(Some(focused), "space", &ctx);
                        }
                    });
                });
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            ui.allocate_rect(area, Sense::hover());
            ui.painter().rect_filled(area, 0, Color32::BLACK);
            if let Some(t) = self.tiles.get(focused) {
                if Self::shows_video(t) {
                    let ppp = ui.ctx().pixels_per_point();
                    self.place(focused, area, ppp);
                } else {
                    let status = status_text(t);
                    ui.painter().text(
                        area.center(),
                        egui::Align2::CENTER_CENTER,
                        status,
                        egui::FontId::proportional(14.0),
                        style::TEXT_DIM,
                    );
                }
            }
        });
        self.end_placement();
    }

    pub(super) fn draw_status(
        &self,
        ui: &mut egui::Ui,
        i: usize,
        rect: egui::Rect,
        action: &mut Option<(usize, TileAction)>,
    ) {
        let t = &self.tiles[i];
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        // Textos no seleccionables: así no se quedan los clics de la zona (en el mosaico, un
        // doble clic sobre un directo que está cargando debe llegar a la zona del vídeo).
        child.style_mut().interaction.selectable_labels = false;
        child.add_space((rect.height() / 2.0 - 40.0).max(4.0));
        match &t.status {
            TileStatus::Starting | TileStatus::Idle => {
                child.spinner();
                child.label(widgets::dim(format!("Conectando con {}…", t.label())));
            }
            TileStatus::Playing => {
                if t.props().video.is_none() || !t.props().vid_on {
                    child.label(RichText::new("🎧").size(32.0));
                    child.label(widgets::dim("Sólo audio"));
                } else {
                    child.spinner();
                }
            }
            TileStatus::Offline => {
                child.label(
                    RichText::new(format!("{} no está en directo", t.label()))
                        .size(16.0)
                        .family(style::bold()),
                );
                child.horizontal(|ui| {
                    ui.add_space((rect.width() / 2.0 - 110.0).max(0.0));
                    if ui.button("Ver canal y vídeos").clicked() {
                        *action = Some((i, TileAction::Channel));
                    }
                    if ui.button("Reintentar").clicked() {
                        *action = Some((i, TileAction::Retry));
                    }
                });
            }
            TileStatus::Ended => {
                child.label(
                    RichText::new("El directo terminó o se cortó")
                        .size(16.0)
                        .family(style::bold()),
                );
                if child.button("Reintentar").clicked() {
                    *action = Some((i, TileAction::Retry));
                }
            }
            TileStatus::Error(e) => {
                child.label(
                    RichText::new("No se pudo reproducir")
                        .size(16.0)
                        .family(style::bold())
                        .color(style::WARN),
                );
                child.add(egui::Label::new(widgets::dim(e.as_str())).wrap());
                if child.button("Reintentar").clicked() {
                    *action = Some((i, TileAction::Retry));
                }
            }
        }
    }

    /// `about_fits`: hay alto para desplegar «Acerca de» bajo el vídeo; si no, el botón lleva
    /// a la página del canal.
    fn draw_info(&mut self, ui: &mut egui::Ui, idx: usize, about_fits: bool) {
        let Some(t) = self.tiles.get(idx) else { return };
        let source = t.source.clone();
        let meta = t.meta.clone();
        let status = t.status.clone();
        let video = t.props().video;
        let login = source
            .as_ref()
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        // Los datos del directo actual (espectadores, tiempo, categoría) no describen un VOD
        // ni un clip del mismo canal.
        let info = self
            .stream_info
            .get(&login)
            .cloned()
            .filter(|_| matches!(source, Some(Source::Live { .. })));
        let avatar = self.avatars.get(&login).cloned().unwrap_or_default();
        let mut go_channel = false;
        let mut add_mosaic = false;
        let mut toggle_about = false;
        let mut go_category: Option<(String, String)> = None;
        let set = layout::InfoSet::for_width(ui.available_width());
        ui.horizontal(|ui| {
            let r = widgets::avatar(ui, &mut self.images, &avatar, &login, 46.0);
            if matches!(source, Some(Source::Live { .. })) && status == TileStatus::Playing {
                ui.painter().circle_stroke(
                    r.rect.center(),
                    25.5,
                    egui::Stroke::new(2.0, style::LIVE),
                );
            }
            if r.clicked() {
                go_channel = true;
            }
            ui.add_space(4.0);
            // Deja sitio a los botones de la derecha («Mosaico», «Abrir en Twitch»).
            let text_w = (ui.available_width() - set.buttons_width()).max(120.0);
            let title = match &source {
                Some(Source::Vod { title, .. }) | Some(Source::Clip { title, .. }) => title.clone(),
                _ => info
                    .as_ref()
                    .map(|s| s.title.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(meta.title.clone()),
            };
            let game = info
                .as_ref()
                .map(|s| s.game_name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or(meta.category.clone());
            let game_id = info
                .as_ref()
                .map(|s| s.game_id.clone())
                .filter(|g| !g.is_empty());
            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                ui.horizontal(|ui| {
                    let name = info
                        .as_ref()
                        .map(|s| s.user_name.clone())
                        .filter(|s| !s.is_empty())
                        .or_else(|| (!meta.author.is_empty()).then(|| meta.author.clone()))
                        .unwrap_or_else(|| login.clone());
                    if ui
                        .add(egui::Label::new(widgets::heading(name, 16.0)).sense(Sense::click()))
                        .on_hover_text("Ver canal, vídeos y clips")
                        .clicked()
                    {
                        go_channel = true;
                    }
                    // El directo ya lo indican el aro rojo del avatar y «EN DIRECTO» en la barra.
                    match &source {
                        Some(Source::Vod { .. }) => {
                            widgets::tag(ui, "VÍDEO", style::TEXT, style::panel_hi());
                        }
                        Some(Source::Clip { .. }) => {
                            widgets::tag(ui, "CLIP", style::TEXT, style::panel_hi());
                        }
                        _ => {}
                    }
                    if set.game && !game.is_empty() {
                        let link = ui.add(
                            egui::Label::new(
                                RichText::new(&game)
                                    .color(style::accent_soft())
                                    .family(style::bold())
                                    .size(13.0),
                            )
                            .sense(Sense::click()),
                        );
                        if let Some(id) = game_id.clone()
                            && link
                                .on_hover_text("Ver más directos de esta categoría")
                                .clicked()
                        {
                            go_category = Some((id, game.clone()));
                        }
                    }
                    if let Some(s) = &info {
                        ui.label(
                            RichText::new(format!("👤 {}", helix::compact_number(s.viewer_count)))
                                .color(style::LIVE)
                                .family(style::bold())
                                .size(13.0),
                        )
                        .on_hover_text("Espectadores");
                        if set.uptime {
                            ui.label(
                                widgets::dim(format!("⏱ {}", helix::uptime(&s.started_at)))
                                    .size(13.0),
                            )
                            .on_hover_text("Tiempo en directo");
                        }
                    }
                    if set.resolution
                        && let Some((w, h)) = video
                    {
                        ui.label(widgets::faint(format!("{w}×{h}")).size(11.5));
                    }
                });
                ui.add(egui::Label::new(RichText::new(&title).color(style::TEXT)).truncate())
                    .on_hover_text(&title);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !login.is_empty() {
                    let (twitch, mosaic) = if set.icon_buttons {
                        ("↗", "⊞")
                    } else {
                        ("↗ Twitch", "⊞ Mosaico")
                    };
                    if ui
                        .button(twitch)
                        .on_hover_text("Abrir en Twitch: para seguir, suscribirte o donar bits")
                        .clicked()
                    {
                        let _ = open::that(streamlink::channel_url(&login));
                    }
                    if self.tiles.len() < MAX_TILES
                        && ui
                            .button(mosaic)
                            .on_hover_text("Mosaico: añadir otro directo a la vista")
                            .clicked()
                    {
                        add_mosaic = true;
                    }
                    let about = if set.icon_buttons {
                        "ℹ"
                    } else {
                        "ℹ Acerca de"
                    };
                    let hint = if about_fits {
                        "Acerca de: descripción, redes, horario y etiquetas (I)"
                    } else {
                        "Acerca de (la ventana es baja: se abre la página del canal)"
                    };
                    let open = self.cfg.about_open && about_fits;
                    if ui
                        .add(egui::Button::new(about).selected(open))
                        .on_hover_text(hint)
                        .clicked()
                    {
                        toggle_about = true;
                    }
                }
            });
        });
        if toggle_about {
            if about_fits {
                self.toggle_about();
            } else {
                go_channel = true;
            }
        }
        if go_channel && !login.is_empty() {
            self.navigate(Page::Channel(login));
        }
        if let Some((id, name)) = go_category {
            self.navigate(Page::Category { id, name });
        }
        if add_mosaic {
            self.navigate(Page::Following);
            self.notice(
                "Elige otro directo: clic derecho en una tarjeta para añadirlo al mosaico.",
            );
        }
    }
}

struct SourceLaunch {
    sl: PathBuf,
    tile_id: u64,
    epoch: u64,
    source: Source,
    quality: String,
    start: Option<f64>,
    light: bool,
}

/// Actualiza de inmediato la calidad y caché en disco pedidas al iniciar una carga,
/// evitando que una segunda pasada inmediata de `apply_roles` lance otro Streamlink.
fn apply_source_role_state(
    tile_quality: &mut String,
    tile_disk_cache: &mut bool,
    quality: String,
    want_disk_cache: bool,
) {
    *tile_quality = quality;
    *tile_disk_cache = want_disk_cache;
}

/// Descarta un resultado `Direct` obsoleto o que sobrescribiría un directo ya marcado como desconectado.
fn should_ignore_direct_result(
    tile_epoch: u64,
    ev_epoch: u64,
    source: Option<&Source>,
    status: &TileStatus,
) -> bool {
    tile_epoch != ev_epoch
        || (matches!(source, Some(Source::Live { .. })) && *status == TileStatus::Offline)
}

/// En clips no se guardan calidades para no ofrecer un selector sin efecto que pise `preferred_quality`.
fn should_store_direct_meta(source: Option<&Source>) -> bool {
    !matches!(source, Some(Source::Clip { .. }))
}

/// Traduce un fallo de `probe_direct` al estado del reproductor según el tipo de fuente,
/// evitando mensajes de «no está en directo» para vídeos grabados o clips.
fn direct_error_status(source: Option<&Source>, err: ProbeError) -> TileStatus {
    match source {
        Some(Source::Live { .. }) => match err {
            ProbeError::Offline => TileStatus::Offline,
            ProbeError::Failed(e)
                if e.contains("No playable streams") || e.contains("could not be found") =>
            {
                TileStatus::Offline
            }
            ProbeError::Failed(e) => TileStatus::Error(e),
        },
        Some(Source::Vod { .. }) => match err {
            ProbeError::Offline => TileStatus::Error(
                "Este vídeo no está disponible o no tiene flujos reproducibles.".into(),
            ),
            ProbeError::Failed(e) => TileStatus::Error(e),
        },
        Some(Source::Clip { .. }) => match err {
            ProbeError::Offline => TileStatus::Error(
                "Este clip no está disponible o no tiene flujos reproducibles.".into(),
            ),
            ProbeError::Failed(e) => TileStatus::Error(e),
        },
        None => TileStatus::Error(err.to_string()),
    }
}

fn apply_tile_cache_before_load(tile: &mut Tile, want_disk_cache: bool, rewind_minutes: u32) {
    let cache = crate::mpv::cache_config_for_role(want_disk_cache, rewind_minutes);
    if let Some(m) = tile.mpv() {
        m.apply_cache_config(&cache, &crate::paths::video_cache_dir());
    }
    tile.disk_cache = cache.disk_cache;
}

fn apply_probe_meta(tile: &mut Tile, p: streamlink::Probe) {
    tile.qualities = p.qualities;
    tile.meta = Meta {
        title: p.title,
        category: p.category,
        author: p.author,
    };
}

fn mark_live_offline(tile: &mut Tile) {
    if matches!(tile.source, Some(Source::Live { .. })) {
        tile.status = TileStatus::Offline;
        if let Some(mut s) = tile.server.take()
            && let Err(e) = s.start_kill()
        {
            log::debug!("no se pudo detener streamlink al marcar canal desconectado: {e}");
        }
        if let Some(m) = tile.mpv() {
            m.stop();
        }
    }
}

/// Mensaje visible en el reproductor cuando `mpv` termina antes de abrir su canal IPC.
fn startup_exit_message(code: Option<i32>) -> String {
    match code {
        Some(c) => format!("mpv se cerró al arrancar (código {c})"),
        None => "mpv se cerró al arrancar.".into(),
    }
}

fn status_text(t: &Tile) -> String {
    match &t.status {
        TileStatus::Starting | TileStatus::Idle => "Conectando…".into(),
        TileStatus::Playing => "Sólo audio".into(),
        TileStatus::Offline => "No está en directo".into(),
        TileStatus::Ended => "El directo terminó".into(),
        TileStatus::Error(_) => "Error de reproducción".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn direct_error_status_never_says_offline_for_vod_or_clip() {
        let live = Source::Live {
            login: "ibai".into(),
        };
        let vod = Source::Vod {
            id: "123".into(),
            login: "ibai".into(),
            title: "Resumen".into(),
        };
        let clip = Source::Clip {
            url: "https://clips.twitch.tv/Ejemplo".into(),
            login: "ibai".into(),
            title: "Jugada".into(),
        };

        assert_eq!(
            direct_error_status(Some(&live), ProbeError::Offline),
            TileStatus::Offline
        );
        assert_eq!(
            direct_error_status(
                Some(&live),
                ProbeError::Failed("No playable streams found".into())
            ),
            TileStatus::Offline
        );

        for src in [&vod, &clip] {
            match direct_error_status(Some(src), ProbeError::Offline) {
                TileStatus::Error(msg) => {
                    assert!(
                        !msg.to_lowercase().contains("en directo"),
                        "un VOD o clip no debe decir 'en directo': {msg}"
                    );
                }
                other => panic!("estado inesperado para VOD/clip: {other:?}"),
            }
            assert!(matches!(
                direct_error_status(
                    Some(src),
                    ProbeError::Failed("No playable streams found".into())
                ),
                TileStatus::Error(_)
            ));
        }
    }

    #[test]
    fn direct_probe_meta_keeps_clip_qualities_empty() {
        let live = Source::Live {
            login: "ibai".into(),
        };
        let vod = Source::Vod {
            id: "123".into(),
            login: "ibai".into(),
            title: "Resumen".into(),
        };
        let clip = Source::Clip {
            url: "https://clips.twitch.tv/Ejemplo".into(),
            login: "ibai".into(),
            title: "Jugada".into(),
        };
        assert!(should_store_direct_meta(Some(&live)));
        assert!(should_store_direct_meta(Some(&vod)));
        assert!(!should_store_direct_meta(Some(&clip)));
    }

    #[test]
    fn direct_result_does_not_overwrite_offline_live_tile() {
        /// Época compartida entre el reproductor y el evento recibido.
        const SAME_EPOCH: u64 = 3;
        /// Época anterior que siempre debe descartarse.
        const STALE_EPOCH: u64 = 2;

        let live = Source::Live {
            login: "ibai".into(),
        };
        let vod = Source::Vod {
            id: "123".into(),
            login: "ibai".into(),
            title: "Resumen".into(),
        };

        assert!(
            should_ignore_direct_result(
                SAME_EPOCH,
                STALE_EPOCH,
                Some(&live),
                &TileStatus::Starting
            ),
            "una época obsoleta siempre debe descartarse"
        );
        assert!(
            should_ignore_direct_result(SAME_EPOCH, SAME_EPOCH, Some(&live), &TileStatus::Offline),
            "un resultado Direct no debe pisar un directo ya marcado Offline"
        );
        assert!(
            !should_ignore_direct_result(
                SAME_EPOCH,
                SAME_EPOCH,
                Some(&live),
                &TileStatus::Starting
            ),
            "un directo arrancando debe aceptar su resultado Direct"
        );
        assert!(
            !should_ignore_direct_result(SAME_EPOCH, SAME_EPOCH, Some(&vod), &TileStatus::Offline),
            "la protección de Offline sólo aplica a directos"
        );
    }

    #[test]
    fn consecutive_role_passes_after_promotion_trigger_only_one_reload() {
        /// Número de recargas esperadas tras dos pasadas seguidas de `apply_roles`.
        const EXPECTED_RELOADS: usize = 1;

        for (initial_quality, preferred, secondary, expected_quality) in [
            ("best", "best", "best", "best"),
            ("audio_only", "best", "480p", "audio_only"),
            ("480p", "best", "480p", "best"),
        ] {
            let mut quality = initial_quality.to_string();
            let mut disk_cache = false;
            let want_disk_cache = true;
            let mut reloads = 0usize;

            for _ in 0..2 {
                if let Some(next_q) = super::super::mosaic::role_reload_quality(
                    &quality,
                    true,
                    preferred,
                    secondary,
                    disk_cache,
                    want_disk_cache,
                ) {
                    apply_source_role_state(&mut quality, &mut disk_cache, next_q, want_disk_cache);
                    reloads += 1;
                }
            }

            assert_eq!(
                reloads, EXPECTED_RELOADS,
                "dos pasadas seguidas tras promocionar ({initial_quality}) deben lanzar un solo Streamlink"
            );
            assert_eq!(quality, expected_quality);
            assert!(
                disk_cache,
                "la caché pedida debe quedar fijada al iniciar la recarga"
            );
        }
    }

    #[test]
    fn startup_exit_message_includes_exit_code_when_present() {
        /// Código de salida de ejemplo al fallar el arranque de mpv.
        const SAMPLE_EXIT_CODE: i32 = 2;
        assert_eq!(
            startup_exit_message(Some(SAMPLE_EXIT_CODE)),
            "mpv se cerró al arrancar (código 2)"
        );
        assert_eq!(startup_exit_message(None), "mpv se cerró al arrancar.");
    }
}
