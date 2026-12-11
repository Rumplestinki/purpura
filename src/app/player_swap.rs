//! Cambio de calidad sin pantalla negra («hacer antes de romper»): arranca el nuevo
//! reproductor detrás del viejo en el orden Z, espera al primer fotograma por IPC de mpv y
//! sólo entonces conmuta audio, foco y orden Z limpiando el anterior.
//!
//! El recuadro guarda en todo momento la última elección del usuario (calidad manual, sólo
//! audio, batería): al conmutar sólo cambian la calidad que suena y el reproductor, y si el
//! cambio falla se restaura la elección de antes del primer cambio pendiente.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::player::{MpvSpawnCfg, StreamTaskTarget};
use super::swap_queue::{MAX_CONCURRENT_SWAPS, QueueDecision, SwapRequest, SwapScheduler};
use super::tile::{MAX_TILES, Meta, PlayerEv, Props, Source, TileStatus, rewind_for};
use super::{App, Event};
use crate::ad_break::AdWatch;
use crate::mpv::{Mpv, MpvEvent};
use crate::streamlink::{self, DirectCacheKey, ProbeError};
use crate::win::{self, PixelRect, RawHwnd};

/// Tiempo máximo de espera para completar un cambio de calidad antes de abortar.
pub(super) const SWAP_TIMEOUT: Duration = Duration::from_secs(15);

/// Destino dinámico de los eventos de un proceso `mpv` (cambia de `Swap` a `Tile` al conmutar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MpvRoute {
    Tile { tile_id: u64, mpv_gen: u64 },
    Swap { tile_id: u64, swap_id: u64 },
}

/// Elección del usuario en el recuadro antes de un cambio, para restaurarla si falla.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TileSwapSnapshot {
    pub manual_quality: Option<String>,
    pub battery_prev: Option<String>,
    pub listen_prev: Option<String>,
}

impl TileSwapSnapshot {
    pub(super) fn of(t: &super::tile::Tile) -> Self {
        Self {
            manual_quality: t.manual_quality.clone(),
            battery_prev: t.battery_prev.clone(),
            listen_prev: t.listen_prev.clone(),
        }
    }
}

/// Señal de primer fotograma por IPC de mpv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FirstFrameSignal {
    expect_video: bool,
    has_video_params: bool,
    has_playback_restart: bool,
}

impl FirstFrameSignal {
    pub(super) fn new(expect_video: bool) -> Self {
        Self {
            expect_video,
            has_video_params: false,
            has_playback_restart: false,
        }
    }

    pub(super) fn set_expect_video(&mut self, expect_video: bool) {
        self.expect_video = expect_video;
    }

    pub(super) fn on_video_params(&mut self, dims: Option<(u32, u32)>) {
        self.has_video_params = dims.is_some_and(|(w, h)| w > 0 && h > 0);
    }

    pub(super) fn on_playback_restart(&mut self) {
        self.has_playback_restart = true;
    }

    pub(super) fn is_ready(&self) -> bool {
        if self.expect_video {
            self.has_video_params && self.has_playback_restart
        } else {
            self.has_playback_restart
        }
    }
}

/// Estado del cambio de calidad en curso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwapStage {
    ResolvingStream,
    WaitingFirstFrame,
    Ready,
    Aborted,
}

/// Cambio de calidad activo: posee la ventana, mpv y Streamlink nuevos hasta conmutar.
pub(super) struct PendingSwap {
    pub swap_id: u64,
    pub req: SwapRequest,
    pub disk_cache: bool,
    pub light: bool,
    pub run_probe: bool,
    pub started_at: Instant,
    pub stage: SwapStage,
    pub signal: FirstFrameSignal,
    pub host: RawHwnd,
    pub mpv: Option<Mpv>,
    pub props: Arc<Mutex<Props>>,
    pub route: Option<Arc<Mutex<MpvRoute>>>,
    pub server: Option<tokio::process::Child>,
    /// Pausas publicitarias de ese Streamlink; pasan al recuadro al conmutar.
    pub ads: AdWatch,
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
    pub probe_result: Option<streamlink::Probe>,
    pub cut: (i32, i32, Vec<PixelRect>),
    pub host_hidden: bool,
    pub host_rect: Option<PixelRect>,
    pub log_slot: usize,
    pub target_volume: Option<f64>,
    pub target_mute: Option<bool>,
    pub target_pause: Option<bool>,
}

impl PendingSwap {
    pub(super) fn new_for_state(
        swap_id: u64,
        req: SwapRequest,
        expect_video: bool,
        now: Instant,
    ) -> Self {
        Self {
            swap_id,
            req,
            disk_cache: false,
            light: false,
            run_probe: false,
            started_at: now,
            stage: SwapStage::ResolvingStream,
            signal: FirstFrameSignal::new(expect_video),
            host: 0,
            mpv: None,
            props: Arc::new(Mutex::new(Props::default())),
            route: None,
            server: None,
            ads: AdWatch::default(),
            tasks: Vec::new(),
            probe_result: None,
            cut: (0, 0, Vec::new()),
            host_hidden: true,
            host_rect: None,
            log_slot: 0,
            target_volume: None,
            target_mute: None,
            target_pause: None,
        }
    }

    /// El flujo nuevo ya está cargado en mpv: desde ahora cuentan las señales de primer
    /// fotograma (antes no se registran, así que aún no puede estar listo).
    pub(super) fn on_stream_loaded(&mut self) {
        if self.stage == SwapStage::ResolvingStream {
            self.stage = SwapStage::WaitingFirstFrame;
        }
    }

    /// Pasa a `Ready` si ya tiene su primer fotograma. Devuelve `true` sólo en ese paso: quien
    /// llama tiene que conmutar entonces.
    fn check_ready(&mut self) -> bool {
        if self.stage == SwapStage::WaitingFirstFrame && self.signal.is_ready() {
            self.stage = SwapStage::Ready;
            return true;
        }
        false
    }

    pub(super) fn on_video_params_json(&mut self, v: &Value) -> bool {
        if self.stage != SwapStage::WaitingFirstFrame {
            return false;
        }
        let dims = v
            .get("w")
            .and_then(Value::as_u64)
            .zip(v.get("h").and_then(Value::as_u64))
            .map(|(w, h)| (w as u32, h as u32));
        self.signal.on_video_params(dims);
        self.check_ready()
    }

    pub(super) fn on_playback_restart(&mut self) -> bool {
        if self.stage != SwapStage::WaitingFirstFrame {
            return false;
        }
        self.signal.on_playback_restart();
        self.check_ready()
    }

    /// Activa o apaga el vídeo del mpv nuevo. Devuelve `true` si con ello pasa a `Ready`.
    pub(super) fn set_video_enabled(&mut self, on: bool) -> bool {
        if let Some(m) = &self.mpv {
            m.set("vid", if on { "auto" } else { "no" });
        }
        if let Ok(mut p) = self.props.lock() {
            p.vid_on = on;
        }
        let expect_video = on && self.req.quality != super::modes::AUDIO_ONLY;
        self.signal.set_expect_video(expect_video);
        self.check_ready()
    }

    pub(super) fn on_error(&mut self) {
        self.stage = SwapStage::Aborted;
    }

    /// También caduca en `Ready`: si algo no conmutó, a los 15 s se limpia igual.
    pub(super) fn is_timed_out(&self, now: Instant) -> bool {
        self.stage != SwapStage::Aborted
            && now.saturating_duration_since(self.started_at) >= SWAP_TIMEOUT
    }

    /// Transfiere la propiedad de ventana, mpv y servidor al conmutar para que `Drop` no los cierre.
    pub(super) fn take_commit_resources(
        &mut self,
    ) -> (
        RawHwnd,
        Option<Mpv>,
        Option<tokio::process::Child>,
        Arc<Mutex<Props>>,
    ) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
        let host = std::mem::replace(&mut self.host, 0);
        let mpv = self.mpv.take();
        let server = self.server.take();
        let props = Arc::clone(&self.props);
        (host, mpv, server, props)
    }

    /// Desde ahora los eventos de su mpv van al recuadro con la generación `mpv_gen`.
    fn route_to_tile(&self, tile_id: u64, mpv_gen: u64) {
        if let Some(route) = &self.route
            && let Ok(mut r) = route.lock()
        {
            *r = MpvRoute::Tile { tile_id, mpv_gen };
        }
    }

    /// Recorta la ventana auxiliar bajo menús/avisos mientras el cambio sigue en curso.
    pub(super) fn update_cut(&mut self, overlays: &[PixelRect]) {
        if self.host == 0 {
            return;
        }
        let want = match self.host_rect.filter(|_| !self.host_hidden) {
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
    }
}

impl Drop for PendingSwap {
    fn drop(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
        if let Some(mut s) = self.server.take() {
            let _ = s.start_kill();
        }
        drop(self.mpv.take());
        if self.host != 0 {
            win::destroy(self.host);
            self.host = 0;
        }
    }
}

/// Principio del aviso cuando falla un cambio en curso.
fn swap_failed_prefix(req: &SwapRequest) -> String {
    let login = req.source.login();
    if req.reload {
        format!("No se pudo volver al directo de {login}")
    } else {
        format!("No se pudo cambiar la calidad de {login}")
    }
}

/// Aviso cuando un cambio en curso tarda más de `SWAP_TIMEOUT`.
fn swap_timeout_notice(req: &SwapRequest) -> String {
    let login = req.source.login();
    if req.reload {
        format!("Volver al directo de {login} tardó más de 15 s; sigue lo que se veía.")
    } else {
        format!("El cambio de calidad de {login} tardó más de 15 s; se mantiene el actual.")
    }
}

/// Parámetros de solicitud de cambio de calidad (evita listas largas de argumentos).
pub(super) struct QualityChangeArgs {
    pub idx: usize,
    pub source: Source,
    pub quality: String,
    pub start: Option<f64>,
    pub keep_probe: bool,
    pub snap: TileSwapSnapshot,
    /// `Some` en las peticiones que ya traen la calidad final (manual, sólo audio, batería):
    /// a ellas no se les aplica el tope de batería y dejan este `battery_prev`.
    pub battery_prev_override: Option<Option<String>>,
}

/// Gestor de cambios de calidad activos y encolados en `App`.
#[derive(Default)]
pub(super) struct SwapManager {
    pub scheduler: SwapScheduler,
    pub active: Vec<PendingSwap>,
}

impl SwapManager {
    pub(super) fn active_for_tile_mut(&mut self, tile_id: u64) -> Option<&mut PendingSwap> {
        self.active.iter_mut().find(|s| s.req.tile_id == tile_id)
    }

    pub(super) fn active_by_id_mut(&mut self, swap_id: u64) -> Option<&mut PendingSwap> {
        self.active.iter_mut().find(|s| s.swap_id == swap_id)
    }

    pub(super) fn remove_active_by_tile(&mut self, tile_id: u64) -> Option<PendingSwap> {
        let pos = self.active.iter().position(|s| s.req.tile_id == tile_id)?;
        Some(self.active.remove(pos))
    }

    pub(super) fn remove_active_by_id(&mut self, swap_id: u64) -> Option<PendingSwap> {
        let pos = self.active.iter().position(|s| s.swap_id == swap_id)?;
        Some(self.active.remove(pos))
    }

    pub(super) fn set_tile_target_mute(&mut self, tile_id: u64, muted: bool) {
        if let Some(swap) = self.active_for_tile_mut(tile_id) {
            swap.target_mute = Some(muted);
        }
    }

    pub(super) fn clear_all(&mut self) {
        self.active.clear();
        self.scheduler.clear();
    }
}

impl App {
    /// Calidad a la que va el cambio pendiente (activo o en cola) del recuadro, si lo hay. Las
    /// decisiones de calidad la toman como calidad actual: la que suena es la vieja hasta
    /// conmutar.
    pub(super) fn pending_swap_quality(&self, tile_id: u64) -> Option<String> {
        self.swaps
            .scheduler
            .pending(tile_id)
            .map(|r| r.quality.clone())
    }

    /// Primer número libre para el registro de mpv (`mpv-{n}.log`) entre los recuadros y los
    /// cambios en curso.
    pub(super) fn free_log_slot(&self) -> usize {
        (0..MAX_TILES + MAX_CONCURRENT_SWAPS)
            .find(|s| {
                !self.tiles.iter().any(|t| t.log_slot == *s)
                    && !self.swaps.active.iter().any(|w| w.log_slot == *s)
            })
            .unwrap_or(0)
    }

    /// Calidad que se pide y `battery_prev` que queda. El tope de batería sólo se aplica a las
    /// peticiones automáticas; las que traen `battery_prev_override` ya traen la calidad final.
    fn requested_quality(
        &self,
        quality: String,
        battery_prev_override: Option<Option<String>>,
    ) -> (String, Option<String>) {
        if let Some(battery_prev) = battery_prev_override {
            return (quality, battery_prev);
        }
        let effective = self.effective_quality_for_battery(&quality);
        let battery_prev = (effective != quality).then_some(quality);
        (effective, battery_prev)
    }

    /// Solicita un cambio de calidad sin negro si el directo está reproduciéndose activamente;
    /// si no (todavía arrancando, detenido, VOD o clip), recarga por el camino normal. Con un
    /// cambio pendiente decide siempre la cola: lo deduplica, lo cancela o lo sustituye.
    pub(super) fn apply_quality_change(&mut self, args: QualityChangeArgs) {
        let QualityChangeArgs {
            idx,
            source,
            quality,
            start,
            keep_probe,
            snap,
            battery_prev_override,
        } = args;
        let Some(tile_id) = self.tiles.get(idx).map(|t| t.id) else {
            return;
        };
        let (quality, battery_prev) = self.requested_quality(quality, battery_prev_override);
        let pending = self.swaps.scheduler.pending(tile_id).is_some();
        if !pending && !self.can_swap_live(idx, &source) {
            self.start_source_inner(idx, source, quality, start, keep_probe);
            self.tiles[idx].battery_prev = battery_prev;
            return;
        }
        let t = &mut self.tiles[idx];
        t.battery_prev = battery_prev;
        let req = SwapRequest {
            tile_id,
            source,
            quality,
            prev_quality: t.quality.clone(),
            prev: snap,
            start,
            keep_probe,
            reload: false,
        };
        self.enqueue_live_swap(req);
    }

    /// Vuelve al directo recargándolo a la calidad que suena, sin pantalla negra. Con un cambio
    /// de calidad pendiente ya viene un flujo nuevo.
    pub(super) fn reload_live(&mut self, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        let Some(source @ Source::Live { .. }) = t.source.clone() else {
            return;
        };
        let (tile_id, quality, keep_probe) = (t.id, t.quality.clone(), !t.qualities.is_empty());
        let prev = TileSwapSnapshot::of(t);
        if self.swaps.scheduler.pending(tile_id).is_some() {
            return;
        }
        if !self.can_swap_live(idx, &source) {
            self.start_source_inner(idx, source, quality, None, keep_probe);
            return;
        }
        self.enqueue_live_swap(SwapRequest {
            tile_id,
            source,
            prev_quality: quality.clone(),
            quality,
            prev,
            start: None,
            keep_probe,
            reload: true,
        });
        // El reproductor nuevo no hereda la pausa que se está quitando.
        if let Some(swap) = self.swaps.active_for_tile_mut(tile_id) {
            swap.target_pause = Some(false);
        }
    }

    fn can_swap_live(&self, idx: usize, source: &Source) -> bool {
        let Some(t) = self.tiles.get(idx) else {
            return false;
        };
        matches!(source, Source::Live { .. })
            && t.status == TileStatus::Playing
            && t.mpv.is_some()
            && !self.hidden
            && self.main_hwnd.is_some()
            && self.tools.streamlink.is_some()
    }

    fn enqueue_live_swap(&mut self, req: SwapRequest) {
        let tile_id = req.tile_id;
        let login = req.source.login().to_string();
        match self.swaps.scheduler.enqueue(req) {
            QueueDecision::StartNow {
                replaced_active,
                req,
            } => {
                if let Some(old_id) = replaced_active {
                    drop(self.swaps.remove_active_by_tile(old_id));
                }
                self.start_pending_swap(*req);
            }
            QueueDecision::Queued => {
                if let Some(queued) = self.swaps.scheduler.queued_request(tile_id) {
                    log::info!(
                        "cambio de calidad encolado para {login} -> {} (en curso: {}, en cola: {})",
                        queued.quality,
                        self.swaps.active.len(),
                        self.swaps.scheduler.queued_len(),
                    );
                }
            }
            QueueDecision::Deduplicated => {}
            QueueDecision::CancelledToCurrent { cancelled_active } => {
                // La elección nueva ya está en el recuadro: sólo sobra el cambio pendiente.
                log::info!("cambio de calidad cancelado para {login}: se queda la que suena");
                if cancelled_active.is_some() {
                    drop(self.swaps.remove_active_by_tile(tile_id));
                    if let Some(next) = self.swaps.scheduler.promote_next() {
                        self.start_pending_swap(next);
                    }
                }
            }
        }
    }

    /// Libera el hueco de la cola del recuadro y arranca el siguiente en espera, si lo hay.
    fn finish_swap_slot(&mut self, tile_id: u64) {
        if let Some(next) = self.swaps.scheduler.finish_active(tile_id) {
            self.start_pending_swap(next);
        }
    }

    fn start_pending_swap(&mut self, req: SwapRequest) {
        let Some(idx) = self.tile_index(req.tile_id) else {
            self.finish_swap_slot(req.tile_id);
            return;
        };
        let Some(sl) = self.tools.streamlink.clone() else {
            self.fail_swap_before_start(&req, "Falta Streamlink para cambiar la calidad.");
            return;
        };
        let mut swap = match self.spawn_swap_player(idx, req.clone()) {
            Ok(swap) => swap,
            Err(e) => {
                self.fail_swap_before_start(&req, &e);
                return;
            }
        };
        self.arm_swap_timeout(&mut swap);
        log::info!(
            "iniciando cambio sin negro para {}: {} -> {} (swap={})",
            req.source.login(),
            req.prev_quality,
            req.quality,
            swap.swap_id
        );
        self.launch_swap_stream(sl, swap);
    }

    /// Crea la ventana y el mpv nuevos, silenciados, detrás del reproductor del recuadro.
    fn spawn_swap_player(&mut self, idx: usize, req: SwapRequest) -> Result<PendingSwap, String> {
        let parent = self
            .main_hwnd
            .ok_or("La ventana principal aún no está lista.")?;
        let host = win::create_video_host(parent)
            .map_err(|e| format!("No se pudo preparar el vídeo: {e:#}"))?;
        let swap_id = self.next_swap_id;
        self.next_swap_id += 1;
        let t = &self.tiles[idx];
        let (old_host, old_hidden, old_rect) = (t.host, t.hidden, t.last_rect);
        let cfg = MpvSpawnCfg {
            host,
            volume: t.props().volume,
            muted: true,
            slot: self.free_log_slot(),
            disk_cache: self.tile_wants_disk_cache(idx),
            rewind_minutes: rewind_for(&self.cfg, Some(&req.source)),
            video_enabled: self
                .power
                .tile_should_enable_video(self.cfg.audio_only_when_minimized, t.id),
        };
        let expect_video = cfg.video_enabled && req.quality != super::modes::AUDIO_ONLY;
        let mut swap = PendingSwap::new_for_state(swap_id, req, expect_video, Instant::now());
        (swap.log_slot, swap.disk_cache) = (cfg.slot, cfg.disk_cache);
        swap.light = self.cfg.light_mosaic && idx != self.focused && self.tiles.len() > 1;
        swap.run_probe = !swap.req.keep_probe;
        swap.props = Arc::new(Mutex::new(Props {
            volume: cfg.volume,
            mute: true,
            vid_on: cfg.video_enabled,
            ..Default::default()
        }));
        let route = Arc::new(Mutex::new(MpvRoute::Swap {
            tile_id: swap.req.tile_id,
            swap_id,
        }));
        match self.spawn_mpv_routed(cfg, Arc::clone(&swap.props), Arc::clone(&route)) {
            Ok(m) => swap.mpv = Some(m),
            Err(e) => {
                win::destroy(host);
                return Err(e);
            }
        }
        (swap.host, swap.route) = (host, Some(route));
        if !old_hidden && let Some(rect) = old_rect {
            win::place_behind(host, old_host, rect);
            (swap.host_rect, swap.host_hidden) = (Some(rect), false);
        }
        Ok(swap)
    }

    /// Temporizador de 15 s que despierta la interfaz aunque no haya actividad de ratón.
    fn arm_swap_timeout(&self, swap: &mut PendingSwap) {
        let (bridge, tile, swap_id) = (self.bridge.clone(), swap.req.tile_id, swap.swap_id);
        swap.tasks.push(self.bridge.rt.spawn(async move {
            tokio::time::sleep(SWAP_TIMEOUT).await;
            bridge.send(Event::PlayerSwapTimeout { tile, swap_id });
        }));
    }

    /// Pide el flujo nuevo a Streamlink (servidor local, o URL directa en el mosaico ligero).
    fn launch_swap_stream(&mut self, sl: PathBuf, mut swap: PendingSwap) {
        let Source::Live { login } = swap.req.source.clone() else {
            let req = swap.req.clone();
            drop(swap);
            self.fail_swap_before_start(&req, "Fuente no compatible con cambio sin negro.");
            return;
        };
        let swap_id = swap.swap_id;
        let target = StreamTaskTarget {
            tile_id: swap.req.tile_id,
            epoch: swap_id,
            swap_id: Some(swap_id),
        };
        let url = streamlink::channel_url(&login);
        let fallbacks = streamlink::quality_fallbacks(&swap.req.quality);
        if !swap.light {
            let handles = self.spawn_live_server_tasks(sl, target, url, fallbacks, swap.run_probe);
            swap.tasks.extend(handles);
            self.swaps.active.push(swap);
            return;
        }
        let opts = self.stream_opts();
        let key = DirectCacheKey {
            url: url.clone(),
            codecs: opts.codecs,
            low_latency: opts.low_latency,
        };
        if let Some(cached) = self.direct_cache.get(&key, &fallbacks, Instant::now()) {
            log::info!(
                "cambio sin negro (mosaico ligero): reutilizando URL en caché para {login} ({})",
                swap.req.quality
            );
            self.swaps.active.push(swap);
            self.handle_swap_direct(swap_id, Ok(cached), false);
        } else {
            swap.tasks
                .push(self.spawn_direct_task(sl, target, url, fallbacks, None));
            self.swaps.active.push(swap);
        }
    }

    fn fail_swap_before_start(&mut self, req: &SwapRequest, err: &str) {
        self.restore_tile_snapshot_from(req);
        self.notice(format!("{}: {err}", swap_failed_prefix(req)));
        self.finish_swap_slot(req.tile_id);
    }

    fn restore_tile_snapshot_from(&mut self, req: &SwapRequest) {
        if let Some(idx) = self.tile_index(req.tile_id) {
            let t = &mut self.tiles[idx];
            t.manual_quality = req.prev.manual_quality.clone();
            t.battery_prev = req.prev.battery_prev.clone();
            t.listen_prev = req.prev.listen_prev.clone();
        }
    }

    /// Cancela cualquier cambio activo o encolado del recuadro `tile_id` (cerrar, cambiar canal, aparcar).
    pub(super) fn cancel_tile_swap(&mut self, tile_id: u64) {
        if let Some(mut active) = self.swaps.remove_active_by_tile(tile_id) {
            active.on_error();
            drop(active);
        }
        let (_, promoted) = self.swaps.scheduler.cancel_tile(tile_id);
        if let Some(next) = promoted {
            self.start_pending_swap(next);
        }
    }

    /// Activa o apaga el vídeo del reproductor nuevo (ahorro al minimizar o modo solo). Si con
    /// eso ya tiene su primer fotograma, conmuta en el acto.
    pub(super) fn set_swap_video_enabled(&mut self, tile_id: u64, on: bool) {
        let Some(swap) = self.swaps.active_for_tile_mut(tile_id) else {
            return;
        };
        if swap.set_video_enabled(on) {
            let swap_id = swap.swap_id;
            self.commit_swap(swap_id);
        }
    }

    pub(super) fn handle_player_swap(&mut self, _tile_id: u64, swap_id: u64, ev: PlayerEv) {
        if self.swaps.active_by_id_mut(swap_id).is_none() {
            return;
        }
        match ev {
            PlayerEv::Probed { result, .. } => {
                if let Some(swap) = self.swaps.active_by_id_mut(swap_id)
                    && let Ok(p) = result
                {
                    swap.probe_result = Some(p);
                }
            }
            PlayerEv::Server { result, .. } => self.handle_swap_server(swap_id, result),
            PlayerEv::Direct { result, .. } => self.handle_swap_direct(swap_id, result, true),
            PlayerEv::Mpv { ev, .. } => self.handle_swap_mpv(swap_id, ev),
            PlayerEv::DiskCacheUpdated { .. } | PlayerEv::ClipSaved(_) => {}
        }
    }

    fn handle_swap_server(&mut self, swap_id: u64, result: Result<streamlink::LiveServer, String>) {
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        if swap.stage != SwapStage::ResolvingStream {
            return;
        }
        let disk_cache = swap.disk_cache;
        let rewind = rewind_for(&self.cfg, Some(&swap.req.source));
        match result {
            Ok(server) => {
                let cache = crate::mpv::cache_config_for_role(disk_cache, rewind);
                if let Some(m) = &swap.mpv {
                    m.apply_cache_config(&cache, &crate::paths::video_cache_dir());
                    m.load(&server.url, &[]);
                }
                swap.server = Some(server.child);
                swap.ads = server.ads;
                swap.on_stream_loaded();
            }
            Err(e) => {
                let msg = if e.contains("No playable streams") || e.contains("could not be found") {
                    let login = swap.req.source.login();
                    format!("{login} dejó de estar en directo; se mantiene la emisión actual.")
                } else {
                    format!("{}: {e}", swap_failed_prefix(&swap.req))
                };
                self.abort_swap(swap_id, Some(msg));
            }
        }
    }

    fn handle_swap_direct(
        &mut self,
        swap_id: u64,
        result: Result<streamlink::DirectProbe, ProbeError>,
        store_in_cache: bool,
    ) {
        let stream_opts = self.stream_opts();
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        if swap.stage != SwapStage::ResolvingStream {
            return;
        }
        match result {
            Ok(direct) => {
                let cache_entry = if store_in_cache
                    && !direct.urls.is_empty()
                    && let Source::Live { login } = &swap.req.source
                {
                    Some((
                        DirectCacheKey {
                            url: streamlink::channel_url(login),
                            codecs: stream_opts.codecs,
                            low_latency: stream_opts.low_latency,
                        },
                        direct.probe.clone(),
                        direct.urls,
                    ))
                } else {
                    None
                };
                swap.probe_result = Some(direct.probe);
                let rewind = rewind_for(&self.cfg, Some(&swap.req.source));
                let cache = crate::mpv::cache_config_for_role(swap.disk_cache, rewind);
                if let Some(m) = &swap.mpv {
                    m.apply_cache_config(&cache, &crate::paths::video_cache_dir());
                    m.load(&direct.url, &[]);
                }
                swap.on_stream_loaded();
                if let Some((key, probe, urls)) = cache_entry {
                    self.direct_cache.insert(key, probe, urls, Instant::now());
                }
            }
            Err(err) => self.fail_swap(swap_id, err),
        }
    }

    fn handle_swap_mpv(&mut self, swap_id: u64, ev: MpvEvent) {
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        let ready = match ev {
            MpvEvent::Prop(name, v) if name == "video-params" => swap.on_video_params_json(&v),
            MpvEvent::Event(name, _) if name == "playback-restart" => swap.on_playback_restart(),
            MpvEvent::Event(name, msg) if name == "end-file" => {
                if swap.stage != SwapStage::Ready
                    && let Some(detail) = end_file_error(&msg)
                {
                    self.fail_swap(swap_id, detail);
                }
                return;
            }
            MpvEvent::Closed | MpvEvent::StartupExited(_) => {
                self.fail_swap(swap_id, "el reproductor nuevo falló.");
                return;
            }
            _ => false,
        };
        if ready {
            self.commit_swap(swap_id);
        }
    }

    /// Aborta el cambio `swap_id` con el aviso «No se pudo cambiar la calidad de {login}: …».
    fn fail_swap(&mut self, swap_id: u64, detail: impl std::fmt::Display) {
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        let msg = format!("{}: {detail}", swap_failed_prefix(&swap.req));
        self.abort_swap(swap_id, Some(msg));
    }

    pub(super) fn handle_player_swap_timeout(&mut self, _tile_id: u64, swap_id: u64) {
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        if swap.is_timed_out(Instant::now()) {
            let msg = swap_timeout_notice(&swap.req);
            self.abort_swap(swap_id, Some(msg));
        }
    }

    pub(super) fn swap_tick(&mut self, now: Instant) {
        let timed_out: Vec<(u64, String)> = self
            .swaps
            .active
            .iter()
            .filter(|s| s.is_timed_out(now))
            .map(|s| (s.swap_id, swap_timeout_notice(&s.req)))
            .collect();
        for (swap_id, msg) in timed_out {
            self.abort_swap(swap_id, Some(msg));
        }
    }

    pub(super) fn abort_swap(&mut self, swap_id: u64, notice: Option<String>) {
        let Some(mut swap) = self.swaps.remove_active_by_id(swap_id) else {
            return;
        };
        let tile_id = swap.req.tile_id;
        let login = swap.req.source.login().to_string();
        swap.on_error();
        self.restore_tile_snapshot_from(&swap.req);
        if swap.light {
            // La URL directa pudo caducar: que el siguiente intento no la reutilice.
            self.direct_cache
                .invalidate_url(&streamlink::channel_url(&login));
        }
        log::warn!("cambio de calidad abortado para {login} (swap={swap_id})");
        drop(swap);
        if let Some(msg) = notice {
            self.notice(msg);
        }
        self.finish_swap_slot(tile_id);
    }

    fn commit_swap(&mut self, swap_id: u64) {
        let Some(mut swap) = self.swaps.remove_active_by_id(swap_id) else {
            return;
        };
        let tile_id = swap.req.tile_id;
        let Some(idx) = self.tile_index(tile_id) else {
            drop(swap);
            self.finish_swap_slot(tile_id);
            return;
        };
        self.hand_over_playback(idx, &swap);
        self.install_swap_player(idx, &mut swap);
        drop(swap);
        log::info!(
            "cambio sin negro completado para {} -> {} (swap={swap_id})",
            self.tiles[idx].label(),
            self.tiles[idx].quality
        );
        self.finish_swap_slot(tile_id);
        self.sync_disk_caches();
    }

    /// Pasa volumen, silencio, pausa y vídeo al mpv nuevo. Silencia antes el viejo para que no
    /// suenen los dos a la vez hasta que se cierra.
    fn hand_over_playback(&self, idx: usize, swap: &PendingSwap) {
        let t = &self.tiles[idx];
        let old = t.props();
        let vol = swap.target_volume.unwrap_or(old.volume);
        let role_mute = self.tiles.len() > 1 && idx != self.focused && !t.extra_audio;
        let mute = swap.target_mute.unwrap_or(role_mute || old.mute);
        let pause = swap.target_pause.unwrap_or(old.pause);
        let video_enabled = self
            .power
            .tile_should_enable_video(self.cfg.audio_only_when_minimized, t.id);
        if let Some(m) = t.mpv() {
            m.set("mute", true);
        }
        if let Some(m) = &swap.mpv {
            m.set("volume", vol);
            m.set("mute", mute);
            if pause {
                m.set("pause", true);
            }
            m.set("vid", if video_enabled { "auto" } else { "no" });
        }
        if let Ok(mut p) = swap.props.lock() {
            p.volume = vol;
            p.mute = mute;
            p.pause = pause;
            p.vid_on = video_enabled;
        }
    }

    /// Pone el reproductor nuevo en el recuadro (ventana encima, eventos, calidad y metadatos)
    /// y cierra el viejo. La elección del usuario ya está en el recuadro: no se toca.
    fn install_swap_player(&mut self, idx: usize, swap: &mut PendingSwap) {
        let (new_host, new_mpv, new_server, new_props) = swap.take_commit_resources();
        let old_host_before = self.tiles[idx].host;
        let bound_overlay = self.overlay_hwnd_for_host(old_host_before);
        let t = &mut self.tiles[idx];
        t.epoch += 1;
        t.mpv_gen += 1;
        t.disk_cache_pending = None;
        swap.route_to_tile(t.id, t.mpv_gen);
        if !t.hidden
            && let Some(rect) = swap.host_rect.or(t.last_rect)
            && new_host != 0
        {
            if let Some(ov_hwnd) = bound_overlay {
                win::place_behind(new_host, ov_hwnd, rect);
            } else {
                win::place_above(new_host, rect);
            }
        } else if t.hidden && new_host != 0 && !swap.host_hidden {
            win::hide(new_host);
        }
        t.quality = swap.req.quality.clone();
        t.disk_cache = swap.disk_cache;
        t.log_slot = swap.log_slot;
        if let Some(probe) = swap.probe_result.take() {
            t.qualities = probe.qualities;
            t.meta = Meta {
                title: probe.title,
                category: probe.category,
                author: probe.author,
            };
        }
        t.status = TileStatus::Playing;
        t.last_rect = swap.host_rect.or(t.last_rect);
        t.set_cut_state(swap.cut.clone());
        t.props = new_props;
        let old_host = std::mem::replace(&mut t.host, new_host);
        let old_mpv = std::mem::replace(&mut t.mpv, new_mpv);
        if let Some(mut s) = std::mem::replace(&mut t.server, new_server) {
            let _ = s.start_kill();
        }
        t.ad.watch = std::mem::take(&mut swap.ads);
        drop(old_mpv);
        if bound_overlay.is_some() {
            self.rebind_overlay_host(old_host, new_host);
        }
        if old_host != 0 {
            win::destroy(old_host);
        }
    }
}

/// Detalle de un `end-file` del mpv nuevo que hace fallar el cambio (error o fin del flujo);
/// `None` en los demás motivos (`stop`, `quit`, `redirect`…).
fn end_file_error(msg: &Value) -> Option<String> {
    let reason = msg.get("reason").and_then(Value::as_str)?;
    let detail = msg.get("file_error").and_then(Value::as_str);
    matches!(reason, "error" | "eof")
        .then(|| detail.unwrap_or("el nuevo flujo se cerró").to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::chat_pause::test_support::test_app;
    use super::super::swap_queue::tests::req;
    use super::super::tile::tests::new_for_test;
    use super::*;

    /// Deja un cambio activo para el recuadro, como lo dejaría `apply_quality_change`.
    fn push_active_swap(app: &mut App, swap_id: u64, r: SwapRequest) {
        assert!(matches!(
            app.swaps.scheduler.enqueue(r.clone()),
            QueueDecision::StartNow { .. }
        ));
        app.swaps
            .active
            .push(PendingSwap::new_for_state(swap_id, r, true, Instant::now()));
    }

    /// Solicitud de cambio de `quality` a `target` para el directo `login`.
    fn live_request(tile_id: u64, login: &str, quality: &str, target: &str) -> SwapRequest {
        SwapRequest {
            source: Source::Live {
                login: login.into(),
            },
            ..req(tile_id, quality, target)
        }
    }

    #[test]
    fn first_frame_video_requires_non_zero_params_and_playback_restart_in_any_order() {
        // Orden 1: video-params > 0 y luego playback-restart.
        let mut s1 = FirstFrameSignal::new(true);
        assert!(!s1.is_ready());
        s1.on_video_params(Some((0, 0)));
        assert!(!s1.is_ready(), "0x0 no debe marcar listo");
        s1.on_playback_restart();
        assert!(
            !s1.is_ready(),
            "con 0x0 + playback-restart aún no está listo"
        );
        s1.on_video_params(Some((1280, 720)));
        assert!(
            s1.is_ready(),
            "video-params > 0 + playback-restart => listo"
        );

        // Orden 2: playback-restart primero y luego video-params > 0.
        let mut s2 = FirstFrameSignal::new(true);
        s2.on_playback_restart();
        assert!(!s2.is_ready(), "sólo playback-restart no basta con vídeo");
        s2.on_video_params(Some((1920, 1080)));
        assert!(s2.is_ready());
    }

    #[test]
    fn first_frame_audio_only_needs_only_playback_restart() {
        let mut s = FirstFrameSignal::new(false);
        assert!(!s.is_ready());
        s.on_playback_restart();
        assert!(s.is_ready());
    }

    #[test]
    fn pending_swap_transitions_timeout_and_error() {
        let t0 = Instant::now();
        let mut swap = PendingSwap::new_for_state(1, req(10, "best", "480p"), true, t0);
        assert_eq!(swap.stage, SwapStage::ResolvingStream);

        // Antes de cargar flujo no dispara primer fotograma ni expira.
        assert!(!swap.on_playback_restart());
        assert!(!swap.is_timed_out(t0 + Duration::from_secs(14)));
        assert!(swap.is_timed_out(t0 + SWAP_TIMEOUT));

        swap.on_stream_loaded();
        assert_eq!(swap.stage, SwapStage::WaitingFirstFrame);
        assert!(!swap.on_video_params_json(&json!({"w": 0, "h": 0})));
        assert!(!swap.on_video_params_json(&json!({"w": 854, "h": 480})));
        assert!(swap.on_playback_restart());
        assert_eq!(swap.stage, SwapStage::Ready);
        assert!(
            swap.is_timed_out(t0 + SWAP_TIMEOUT),
            "un cambio en Ready que no conmutó también caduca"
        );

        // Si ocurre un error pasa a Aborted.
        let mut err_swap = PendingSwap::new_for_state(2, req(11, "best", "480p"), true, t0);
        err_swap.on_stream_loaded();
        err_swap.on_error();
        assert_eq!(err_swap.stage, SwapStage::Aborted);
        assert!(!err_swap.is_timed_out(t0 + SWAP_TIMEOUT));
    }

    #[test]
    fn drop_cleans_child_server_and_aborts_tasks() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let child = rt.block_on(async {
            tokio::process::Command::new("cmd")
                .args(["/C", "ping -n 30 127.0.0.1 >nul"])
                .spawn()
                .expect("lanzar proceso hijo")
        });
        let pid = child.id().expect("pid");
        let handle = rt.spawn(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let mut swap = PendingSwap::new_for_state(9, req(9, "best", "480p"), true, Instant::now());
        swap.server = Some(child);
        swap.tasks.push(handle);
        drop(swap);

        let exited = rt.block_on(async {
            for _ in 0..20 {
                let check = std::process::Command::new("tasklist")
                    .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                    .output()
                    .ok();
                if let Some(out) = check {
                    let s = String::from_utf8_lossy(&out.stdout);
                    if !s.contains(&pid.to_string()) {
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            false
        });
        assert!(exited, "Drop de PendingSwap debe matar el proceso hijo");
    }

    #[test]
    fn app_swap_failure_and_timeout_keep_old_tile_intact_and_restore_snapshot() {
        let mut app = test_app();
        let mut t = new_for_test(1, "ibai");
        t.quality = "1080p60".into();
        t.manual_quality = Some("720p60".into()); // Selección tentativa en curso.
        app.tiles.push(t);

        let r = live_request(1, "ibai", "1080p60", "720p60");
        assert!(matches!(
            app.swaps.scheduler.enqueue(r.clone()),
            QueueDecision::StartNow { .. }
        ));
        let swap = PendingSwap::new_for_state(
            55,
            r,
            true,
            Instant::now() - SWAP_TIMEOUT - Duration::from_secs(1),
        );
        app.swaps.active.push(swap);

        // Al vencer el tiempo límite de 15 s se limpia el nuevo, se restaura el viejo y sale aviso.
        app.swap_tick(Instant::now());
        assert!(app.swaps.active.is_empty());
        assert_eq!(app.tiles[0].quality, "1080p60");
        assert_eq!(app.tiles[0].manual_quality, None);
        assert_eq!(app.tiles[0].status, TileStatus::Playing);
        assert!(
            app.notices
                .back()
                .is_some_and(|(_, msg)| msg.contains("15 s") && msg.contains("ibai")),
            "debe mostrar un aviso corto en español al agotar el tiempo"
        );
    }

    #[test]
    fn app_swap_cancels_on_close_channel_change_retry_and_park() {
        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.tiles.push(new_for_test(1, "ibai"));
        let mut gaules = new_for_test(2, "gaules");
        gaules.quality = "480p".into();
        app.tiles.push(gaules);

        // El 2 sube a la preferida: sigue valiendo cuando quede solo al cerrar el 1.
        push_active_swap(&mut app, 10, req(1, "best", "480p"));
        push_active_swap(&mut app, 11, req(2, "480p", "best"));
        assert_eq!(app.swaps.active.len(), 2);

        // Cerrar el recuadro 0 (tile_id=1) cancela su cambio activo.
        app.close_tile(0);
        assert_eq!(app.swaps.active.len(), 1);
        assert_eq!(app.swaps.active[0].req.tile_id, 2);

        // Aparcar a la bandeja cancela los cambios restantes.
        app.park_players();
        assert!(app.swaps.active.is_empty());
        assert_eq!(app.swaps.scheduler.queued_len(), 0);
    }

    #[test]
    fn app_user_changes_during_swap_are_recorded_for_new_player() {
        let mut app = test_app();
        app.tiles.push(new_for_test(1, "ibai"));
        app.tiles.push(new_for_test(2, "gaules"));
        app.focused = 0;

        push_active_swap(&mut app, 20, req(2, "best", "480p"));

        // Cambiar volumen, foco y vídeo durante el swap actualiza el PendingSwap de tile 2.
        app.set_volume(1, 115.0);
        assert_eq!(app.swaps.active[0].target_volume, Some(115.0));
        assert_eq!(app.swaps.active[0].target_mute, Some(false));

        app.focus_tile(0);
        assert_eq!(app.swaps.active[0].target_mute, Some(true));

        let ctx = app.bridge.ctx.clone();
        app.player_key(Some(1), "space", &ctx);
        assert_eq!(app.swaps.active[0].target_pause, Some(true));
    }

    #[test]
    fn swap_that_becomes_ready_by_turning_video_off_commits_at_once() {
        let mut app = test_app();
        let mut t = new_for_test(1, "ibai");
        t.quality = "1080p60".into();
        app.tiles.push(t);
        push_active_swap(&mut app, 30, req(1, "1080p60", "720p60"));

        // Llega `playback-restart` antes que `video-params`: con vídeo aún no está listo.
        app.swaps.active[0].on_stream_loaded();
        assert!(!app.swaps.active[0].on_playback_restart());

        // Al minimizar con «sólo audio» (o entrar en modo solo) se apaga su vídeo: ya está
        // listo y debe conmutar, sin quedarse en `Ready` ocupando un hueco de la cola.
        app.set_swap_video_enabled(1, false);
        assert!(app.swaps.active.is_empty());
        assert_eq!(app.swaps.scheduler.active_len(), 0);
        assert_eq!(app.tiles[0].quality, "720p60");
        assert_eq!(app.tiles[0].status, TileStatus::Playing);
    }

    #[test]
    fn menu_there_and_back_during_swap_keeps_the_last_choice_as_manual() {
        let mut app = test_app();
        let mut t = new_for_test(1, "ibai");
        t.quality = "1080p60".into();
        app.tiles.push(t);

        // Eligió 720p60 en el menú: el recuadro guarda la elección y el cambio está en curso.
        let snap = TileSwapSnapshot::of(&app.tiles[0]);
        app.tiles[0].manual_quality = Some("720p60".into());
        push_active_swap(
            &mut app,
            40,
            SwapRequest {
                prev: snap,
                ..live_request(1, "ibai", "1080p60", "720p60")
            },
        );
        assert_eq!(app.pending_swap_quality(1).as_deref(), Some("720p60"));

        // Antes de conmutar vuelve a elegir 1080p60, la que suena.
        app.set_manual_quality(0, "1080p60");
        assert!(
            app.swaps.active.is_empty(),
            "debe cancelar el cambio a 720p60"
        );
        assert_eq!(app.pending_swap_quality(1), None);
        assert_eq!(app.tiles[0].quality, "1080p60");
        assert_eq!(app.tiles[0].status, TileStatus::Playing, "sin recargar");
        assert_eq!(
            app.tiles[0].manual_quality.as_deref(),
            Some("1080p60"),
            "queda la última elección, también como manual"
        );
    }

    #[test]
    fn going_back_to_the_old_roles_during_the_swaps_cancels_them() {
        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();
        let mut shrunk = new_for_test(1, "ibai");
        shrunk.quality = "best".into();
        let mut grown = new_for_test(2, "gaules");
        grown.quality = "480p".into();
        app.tiles.push(shrunk);
        app.tiles.push(grown);

        // El principal pasó a ser el segundo (best -> 480p y 480p -> best): cambios en curso.
        push_active_swap(&mut app, 50, live_request(1, "ibai", "best", "480p"));
        push_active_swap(&mut app, 51, live_request(2, "gaules", "480p", "best"));

        // Antes de conmutar, el primero vuelve a ser el principal (grande arriba).
        app.cfg.mosaic_featured = true;
        app.apply_roles();

        assert!(app.swaps.active.is_empty(), "ambos cambios sobran");
        assert_eq!(app.swaps.scheduler.active_len(), 0);
        assert_eq!(app.tiles[0].quality, "best");
        assert_eq!(app.tiles[1].quality, "480p");
        assert!(
            app.tiles
                .iter()
                .all(|t| t.status == TileStatus::Playing && t.battery_prev.is_none()),
            "sin recargar ni dejar batería pendiente"
        );
    }

    #[test]
    fn audio_only_pressed_twice_during_swap_goes_back_to_video() {
        let mut app = test_app();
        let mut t = new_for_test(1, "ibai");
        t.quality = "1080p60".into();
        app.tiles.push(t);

        // Primera pulsación: guarda la calidad para volver y el cambio a sólo audio está en curso.
        let snap = TileSwapSnapshot::of(&app.tiles[0]);
        app.tiles[0].listen_prev = Some("1080p60".into());
        push_active_swap(
            &mut app,
            60,
            SwapRequest {
                prev: snap,
                ..live_request(1, "ibai", "1080p60", super::super::modes::AUDIO_ONLY)
            },
        );

        // Segunda pulsación antes de conmutar: vuelve al vídeo.
        app.toggle_listen(0);
        assert!(
            app.swaps.active.is_empty(),
            "debe cancelar el cambio a sólo audio"
        );
        assert_eq!(app.pending_swap_quality(1), None);
        assert_eq!(app.tiles[0].quality, "1080p60");
        assert_eq!(app.tiles[0].status, TileStatus::Playing, "sin recargar");
    }

    #[test]
    fn battery_cap_only_applies_to_automatic_requests() {
        let mut app = test_app();
        app.power.on_battery = true;
        assert_eq!(
            app.requested_quality("1080p60".into(), Some(None)),
            ("1080p60".to_string(), None),
            "una elección manual se respeta con batería"
        );
        assert_eq!(
            app.requested_quality("1080p60".into(), None),
            ("720p60".to_string(), Some("1080p60".to_string())),
            "una petición automática se limita a 720p60"
        );

        // Por la cola: con dos cambios en curso, el tercero espera y se sustituye a mano.
        for id in 1..=3 {
            let mut t = new_for_test(id, &format!("canal{id}"));
            t.quality = "480p".into();
            app.tiles.push(t);
        }
        push_active_swap(&mut app, 70, req(1, "480p", "360p"));
        push_active_swap(&mut app, 71, req(2, "480p", "360p"));
        assert_eq!(
            app.swaps.scheduler.enqueue(req(3, "480p", "360p")),
            QueueDecision::Queued
        );
        app.set_manual_quality(2, "1080p60");
        assert_eq!(app.pending_swap_quality(3).as_deref(), Some("1080p60"));
        assert_eq!(app.tiles[2].manual_quality.as_deref(), Some("1080p60"));
        assert_eq!(app.tiles[2].battery_prev, None);
    }

    #[test]
    fn swap_log_slot_does_not_collide_with_tiles_or_other_swaps() {
        let mut app = test_app();
        for id in 1..=2 {
            let mut t = new_for_test(id, "ibai");
            t.log_slot = (id - 1) as usize;
            app.tiles.push(t);
        }
        let mut swap = PendingSwap::new_for_state(80, req(1, "best", "480p"), true, Instant::now());
        swap.log_slot = app.free_log_slot();
        assert_eq!(swap.log_slot, 2);
        app.swaps.active.push(swap);
        assert_eq!(app.free_log_slot(), 3);
    }
}
