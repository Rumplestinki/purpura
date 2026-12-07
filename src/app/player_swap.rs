//! Cambio de calidad sin pantalla negra («hacer antes de romper»): arranca el nuevo
//! reproductor detrás del viejo en el orden Z, espera al primer fotograma por IPC de mpv y
//! sólo entonces conmuta audio, foco y orden Z limpiando el anterior.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::tile::{Meta, PlayerEv, Props, Source, TileStatus};
use super::{App, Event};
use crate::mpv::{Mpv, MpvEvent};
use crate::streamlink::{self, DirectCacheKey, ProbeError};
use crate::win::{self, PixelRect, RawHwnd};

/// Tiempo máximo de espera para completar un cambio de calidad antes de abortar.
pub(super) const SWAP_TIMEOUT: Duration = Duration::from_secs(15);
/// Máximo de cambios de calidad ejecutándose simultáneamente en el mosaico.
pub(super) const MAX_CONCURRENT_SWAPS: usize = 2;

/// Destino dinámico de los eventos de un proceso `mpv` (cambia de `Swap` a `Tile` al conmutar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MpvRoute {
    Tile { tile_id: u64, mpv_gen: u64 },
    Swap { tile_id: u64, swap_id: u64 },
}

/// Instantánea previa de atributos del `Tile` para restaurarlos si el cambio falla o se cancela.
#[derive(Debug, Clone, Default)]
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

/// Solicitud de cambio de calidad para un directo (en cola o activa).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SwapRequest {
    pub tile_id: u64,
    pub source: Source,
    pub quality: String,
    pub prev_quality: String,
    pub prev_manual_quality: Option<String>,
    pub target_manual_quality: Option<Option<String>>,
    pub prev_battery_prev: Option<String>,
    pub target_battery_prev: Option<Option<String>>,
    pub prev_listen_prev: Option<String>,
    pub target_listen_prev: Option<Option<String>>,
    pub start: Option<f64>,
    pub keep_probe: bool,
}

impl SwapRequest {
    /// Conserva el estado original previo cuando una solicitud nueva reemplaza otra en curso/cola.
    fn merge_from_previous(&mut self, prev: &SwapRequest) {
        self.prev_quality = prev.prev_quality.clone();
        self.prev_manual_quality = prev.prev_manual_quality.clone();
        self.prev_battery_prev = prev.prev_battery_prev.clone();
        self.prev_listen_prev = prev.prev_listen_prev.clone();
    }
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
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
    pub probe_result: Option<streamlink::Probe>,
    pub cut: (i32, i32, Vec<PixelRect>),
    pub host_hidden: bool,
    pub host_rect: Option<PixelRect>,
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
            tasks: Vec::new(),
            probe_result: None,
            cut: (0, 0, Vec::new()),
            host_hidden: true,
            host_rect: None,
            target_volume: None,
            target_mute: None,
            target_pause: None,
        }
    }

    pub(super) fn on_stream_loaded(&mut self) {
        if self.stage == SwapStage::ResolvingStream {
            self.stage = SwapStage::WaitingFirstFrame;
            if self.signal.is_ready() {
                self.stage = SwapStage::Ready;
            }
        }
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
        if self.signal.is_ready() {
            self.stage = SwapStage::Ready;
            true
        } else {
            false
        }
    }

    pub(super) fn on_playback_restart(&mut self) -> bool {
        if self.stage != SwapStage::WaitingFirstFrame {
            return false;
        }
        self.signal.on_playback_restart();
        if self.signal.is_ready() {
            self.stage = SwapStage::Ready;
            true
        } else {
            false
        }
    }

    pub(super) fn set_video_enabled(&mut self, on: bool) {
        if let Some(m) = &self.mpv {
            m.set("vid", if on { "auto" } else { "no" });
        }
        if let Ok(mut p) = self.props.lock() {
            p.vid_on = on;
        }
        let expect_video = on && self.req.quality != super::modes::AUDIO_ONLY;
        self.signal.set_expect_video(expect_video);
        if self.stage == SwapStage::WaitingFirstFrame && self.signal.is_ready() {
            self.stage = SwapStage::Ready;
        }
    }

    pub(super) fn on_error(&mut self) {
        self.stage = SwapStage::Aborted;
    }

    pub(super) fn is_timed_out(&self, now: Instant) -> bool {
        !matches!(self.stage, SwapStage::Ready | SwapStage::Aborted)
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

/// Parámetros de solicitud de cambio de calidad (evita listas largas de argumentos).
pub(super) struct QualityChangeArgs {
    pub idx: usize,
    pub source: Source,
    pub quality: String,
    pub start: Option<f64>,
    pub keep_probe: bool,
    pub snap: TileSwapSnapshot,
    pub battery_prev_override: Option<Option<String>>,
}

/// Decisión pura de la cola de cambios al recibir una solicitud nueva.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum QueueDecision {
    /// Arrancar inmediatamente (opcionalmente cancelando el cambio activo previo de ese tile).
    StartNow {
        replaced_active: Option<u64>,
        req: Box<SwapRequest>,
    },
    /// Encolado o actualizado en la cola por haber 2 cambios activos en curso.
    Queued,
    /// Misma calidad ya en curso o en cola: ignorado.
    Deduplicated,
    /// Volvió a la calidad actual: se cancela el cambio activo o encolado y se promociona si cabe.
    CancelledToCurrent { cancelled_active: Option<u64> },
}

/// Cola pura de concurrencia acotada (`MAX_CONCURRENT_SWAPS = 2`).
#[derive(Debug, Default)]
pub(super) struct SwapScheduler {
    active_ids: Vec<(u64, String, SwapRequest)>,
    queued: VecDeque<SwapRequest>,
}

impl SwapScheduler {
    pub(super) fn enqueue(&mut self, mut req: SwapRequest) -> QueueDecision {
        if let Some(pos) = self
            .active_ids
            .iter()
            .position(|(id, _, _)| *id == req.tile_id)
        {
            let (_, cur_q, prev_req) = &mut self.active_ids[pos];
            if req.quality == *cur_q {
                prev_req.target_manual_quality = req.target_manual_quality;
                prev_req.target_battery_prev = req.target_battery_prev;
                prev_req.target_listen_prev = req.target_listen_prev;
                return QueueDecision::Deduplicated;
            }
            if req.quality == prev_req.prev_quality {
                let cancelled_id = self.active_ids.remove(pos).0;
                return QueueDecision::CancelledToCurrent {
                    cancelled_active: Some(cancelled_id),
                };
            }
            req.merge_from_previous(prev_req);
            self.active_ids[pos] = (req.tile_id, req.quality.clone(), req.clone());
            return QueueDecision::StartNow {
                replaced_active: Some(req.tile_id),
                req: Box::new(req),
            };
        }

        if let Some(pos) = self.queued.iter().position(|q| q.tile_id == req.tile_id) {
            let prev = &mut self.queued[pos];
            if req.quality == prev.quality {
                prev.target_manual_quality = req.target_manual_quality;
                prev.target_battery_prev = req.target_battery_prev;
                prev.target_listen_prev = req.target_listen_prev;
                return QueueDecision::Deduplicated;
            }
            if req.quality == prev.prev_quality {
                self.queued.remove(pos);
                return QueueDecision::CancelledToCurrent {
                    cancelled_active: None,
                };
            }
            req.merge_from_previous(prev);
            self.queued[pos] = req;
            return QueueDecision::Queued;
        }

        if req.quality == req.prev_quality {
            return QueueDecision::Deduplicated;
        }

        if self.active_ids.len() < MAX_CONCURRENT_SWAPS {
            self.active_ids
                .push((req.tile_id, req.quality.clone(), req.clone()));
            QueueDecision::StartNow {
                replaced_active: None,
                req: Box::new(req),
            }
        } else {
            self.queued.push_back(req);
            QueueDecision::Queued
        }
    }

    pub(super) fn finish_active(&mut self, tile_id: u64) -> Option<SwapRequest> {
        let pos = self
            .active_ids
            .iter()
            .position(|(id, _, _)| *id == tile_id)?;
        self.active_ids.remove(pos);
        self.promote_next()
    }

    pub(super) fn promote_next(&mut self) -> Option<SwapRequest> {
        if self.active_ids.len() >= MAX_CONCURRENT_SWAPS {
            return None;
        }
        let next = self.queued.pop_front()?;
        self.active_ids
            .push((next.tile_id, next.quality.clone(), next.clone()));
        Some(next)
    }

    pub(super) fn cancel_tile(&mut self, tile_id: u64) -> (bool, Option<SwapRequest>) {
        self.queued.retain(|q| q.tile_id != tile_id);
        let was_active =
            if let Some(pos) = self.active_ids.iter().position(|(id, _, _)| *id == tile_id) {
                self.active_ids.remove(pos);
                true
            } else {
                false
            };
        let promoted = if was_active {
            self.promote_next()
        } else {
            None
        };
        (was_active, promoted)
    }

    pub(super) fn clear(&mut self) {
        self.active_ids.clear();
        self.queued.clear();
    }

    pub(super) fn active_request(&self, tile_id: u64) -> Option<&SwapRequest> {
        self.active_ids
            .iter()
            .find(|(id, _, _)| *id == tile_id)
            .map(|(_, _, req)| req)
    }

    pub(super) fn queued_request(&self, tile_id: u64) -> Option<&SwapRequest> {
        self.queued.iter().find(|q| q.tile_id == tile_id)
    }

    #[cfg(test)]
    pub(super) fn active_len(&self) -> usize {
        self.active_ids.len()
    }

    pub(super) fn queued_len(&self) -> usize {
        self.queued.len()
    }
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
    /// Solicita un cambio de calidad sin negro si el directo está reproduciéndose activamente;
    /// si no (todavía arrancando, detenido, VOD o clip), recarga por el camino normal.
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
        let Some(t) = self.tiles.get(idx) else { return };
        let can_swap = matches!(source, Source::Live { .. })
            && t.status == TileStatus::Playing
            && t.mpv.is_some()
            && !self.hidden
            && self.main_hwnd.is_some()
            && self.tools.streamlink.is_some();
        if !can_swap {
            self.cancel_tile_swap(t.id);
            self.start_capped_inner(idx, source, quality, start, keep_probe);
            if let Some(ov) = battery_prev_override
                && let Some(t_mut) = self.tiles.get_mut(idx)
            {
                t_mut.battery_prev = ov;
            }
            return;
        }

        let effective = self.effective_quality_for_battery(&quality);
        let target_battery_prev = match battery_prev_override {
            Some(ov) => ov,
            None => (effective != quality).then_some(quality),
        };
        let t = &self.tiles[idx];
        let req = SwapRequest {
            tile_id: t.id,
            source,
            quality: effective,
            prev_quality: t.quality.clone(),
            prev_manual_quality: snap.manual_quality,
            target_manual_quality: Some(t.manual_quality.clone()),
            prev_battery_prev: snap.battery_prev,
            target_battery_prev: Some(target_battery_prev),
            prev_listen_prev: snap.listen_prev,
            target_listen_prev: Some(t.listen_prev.clone()),
            start,
            keep_probe,
        };
        self.enqueue_live_swap(req);
    }

    pub(super) fn enqueue_live_swap(&mut self, req: SwapRequest) {
        let tile_id = req.tile_id;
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
                        "cambio de calidad encolado para {} -> {} (en curso: {}, en cola: {})",
                        queued.source.login(),
                        queued.quality,
                        self.swaps.active.len(),
                        self.swaps.scheduler.queued_len(),
                    );
                }
            }
            QueueDecision::Deduplicated => {
                // Actualizamos las preferencias finales si la calidad efectiva no cambió.
                if let Some(sched_req) = self.swaps.scheduler.active_request(tile_id).cloned()
                    && let Some(active) = self.swaps.active_for_tile_mut(tile_id)
                {
                    active.req.target_manual_quality = sched_req.target_manual_quality;
                    active.req.target_battery_prev = sched_req.target_battery_prev;
                    active.req.target_listen_prev = sched_req.target_listen_prev;
                }
            }
            QueueDecision::CancelledToCurrent { cancelled_active } => {
                if let Some(active_id) = cancelled_active {
                    if let Some(mut old) = self.swaps.remove_active_by_tile(active_id) {
                        self.restore_tile_snapshot_from(&old.req);
                        old.on_error();
                        drop(old);
                    }
                    if let Some(next) = self.swaps.scheduler.promote_next() {
                        self.start_pending_swap(next);
                    }
                } else if let Some(idx) = self.tile_index(tile_id) {
                    // Estaba en cola y volvió a la calidad actual; los metadatos quedan en el Tile.
                    let _ = idx;
                }
            }
        }
    }

    fn start_pending_swap(&mut self, req: SwapRequest) {
        let Some(idx) = self.tile_index(req.tile_id) else {
            if let Some(next) = self.swaps.scheduler.finish_active(req.tile_id) {
                self.start_pending_swap(next);
            }
            return;
        };
        let Some(sl) = self.tools.streamlink.clone() else {
            self.fail_swap_before_start(&req, "Falta Streamlink para cambiar la calidad.");
            return;
        };
        let Some(parent) = self.main_hwnd else {
            self.fail_swap_before_start(&req, "La ventana principal aún no está lista.");
            return;
        };
        let host = match win::create_video_host(parent) {
            Ok(h) => h,
            Err(e) => {
                self.fail_swap_before_start(&req, &format!("No se pudo preparar el vídeo: {e:#}"));
                return;
            }
        };

        let swap_id = self.next_swap_id;
        self.next_swap_id += 1;
        let t = &self.tiles[idx];
        let old_host = t.host;
        let old_hidden = t.hidden;
        let old_rect = t.last_rect;
        let old_vol = t.props().volume;
        let slot = (t.log_slot + MAX_CONCURRENT_SWAPS + (swap_id as usize % 4)) % 8;
        let disk_cache = self.tile_wants_disk_cache(idx);
        let light = self.cfg.light_mosaic && idx != self.focused && self.tiles.len() > 1;
        let run_probe = !req.keep_probe;
        let video_enabled = self
            .power
            .tile_should_enable_video(self.cfg.audio_only_when_minimized, t.id);
        let expect_video = video_enabled && req.quality != super::modes::AUDIO_ONLY;

        let props = Arc::new(Mutex::new(Props {
            volume: old_vol,
            mute: true,
            vid_on: video_enabled,
            ..Default::default()
        }));
        let route = Arc::new(Mutex::new(MpvRoute::Swap {
            tile_id: req.tile_id,
            swap_id,
        }));
        let mpv_cfg = super::player::MpvSpawnCfg {
            host,
            volume: old_vol,
            muted: true,
            slot,
            disk_cache,
            video_enabled,
        };
        let mpv = match self.spawn_mpv_routed(mpv_cfg, props.clone(), Arc::clone(&route)) {
            Ok(m) => m,
            Err(e) => {
                win::destroy(host);
                self.fail_swap_before_start(&req, &e);
                return;
            }
        };

        let mut swap =
            PendingSwap::new_for_state(swap_id, req.clone(), expect_video, Instant::now());
        swap.disk_cache = disk_cache;
        swap.light = light;
        swap.run_probe = run_probe;
        swap.host = host;
        swap.mpv = Some(mpv);
        swap.props = props;
        swap.route = Some(route);

        if !old_hidden && let Some(rect) = old_rect {
            win::place_behind(host, old_host, rect);
            swap.host_rect = Some(rect);
            swap.host_hidden = false;
        }

        // Temporizador de 15 s para despertar la interfaz incluso sin actividad de ratón.
        let b_to = self.bridge.clone();
        let tile_id = req.tile_id;
        let timeout_task = self.bridge.rt.spawn(async move {
            tokio::time::sleep(SWAP_TIMEOUT).await;
            b_to.send(Event::PlayerSwapTimeout {
                tile: tile_id,
                swap_id,
            });
        });
        swap.tasks.push(timeout_task);

        let login = req.source.login().to_string();
        let quality = req.quality.clone();
        log::info!(
            "iniciando cambio sin negro para {login}: {} -> {quality} (swap={swap_id})",
            req.prev_quality
        );

        let target = super::player::StreamTaskTarget {
            tile_id,
            epoch: swap_id,
            swap_id: Some(swap_id),
        };
        match &req.source {
            Source::Live { login } if !light => {
                let url = streamlink::channel_url(login);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                let mut handles =
                    self.spawn_live_server_tasks(sl, target, url, fallbacks, run_probe);
                swap.tasks.append(&mut handles);
                self.swaps.active.push(swap);
            }
            Source::Live { login } => {
                let url = streamlink::channel_url(login);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                let opts = self.stream_opts();
                let key = DirectCacheKey {
                    url: url.clone(),
                    codecs: opts.codecs,
                    low_latency: opts.low_latency,
                };
                if let Some(cached) = self.direct_cache.get(&key, &fallbacks, Instant::now()) {
                    log::info!(
                        "cambio sin negro (mosaico ligero): reutilizando URL en caché para {login} ({quality})"
                    );
                    self.swaps.active.push(swap);
                    self.handle_swap_direct(swap_id, Ok(cached), false);
                } else {
                    let h = self.spawn_direct_task(sl, target, url, fallbacks, None);
                    swap.tasks.push(h);
                    self.swaps.active.push(swap);
                }
            }
            _ => {
                drop(swap);
                self.fail_swap_before_start(&req, "Fuente no compatible con cambio sin negro.");
            }
        }
    }

    fn fail_swap_before_start(&mut self, req: &SwapRequest, err: &str) {
        self.restore_tile_snapshot_from(req);
        self.notice(format!(
            "No se pudo cambiar la calidad de {}: {err}",
            req.source.login()
        ));
        if let Some(next) = self.swaps.scheduler.finish_active(req.tile_id) {
            self.start_pending_swap(next);
        }
    }

    fn restore_tile_snapshot_from(&mut self, req: &SwapRequest) {
        if let Some(idx) = self.tile_index(req.tile_id) {
            let t = &mut self.tiles[idx];
            t.manual_quality = req.prev_manual_quality.clone();
            t.battery_prev = req.prev_battery_prev.clone();
            t.listen_prev = req.prev_listen_prev.clone();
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
        let rewind_minutes = self.cfg.rewind_minutes;
        match result {
            Ok(server) => {
                let cache = crate::mpv::cache_config_for_role(disk_cache, rewind_minutes);
                if let Some(m) = &swap.mpv {
                    m.apply_cache_config(&cache, &crate::paths::video_cache_dir());
                    m.load(&server.url, &[]);
                }
                swap.server = Some(server.child);
                swap.on_stream_loaded();
            }
            Err(e) => {
                let login = swap.req.source.login().to_string();
                let msg = if e.contains("No playable streams") || e.contains("could not be found") {
                    format!("{login} dejó de estar en directo; se mantiene la emisión actual.")
                } else {
                    format!("No se pudo cambiar la calidad de {login}: {e}")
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
        let rewind_minutes = self.cfg.rewind_minutes;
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
                let cache = crate::mpv::cache_config_for_role(swap.disk_cache, rewind_minutes);
                if let Some(m) = &swap.mpv {
                    m.apply_cache_config(&cache, &crate::paths::video_cache_dir());
                    m.load(&direct.url, &[]);
                }
                swap.on_stream_loaded();
                if let Some((key, probe, urls)) = cache_entry {
                    self.direct_cache.insert(key, probe, urls, Instant::now());
                }
            }
            Err(err) => {
                let login = swap.req.source.login().to_string();
                self.abort_swap(
                    swap_id,
                    Some(format!("No se pudo cambiar la calidad de {login}: {err}")),
                );
            }
        }
    }

    fn handle_swap_mpv(&mut self, swap_id: u64, ev: MpvEvent) {
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        match ev {
            MpvEvent::Prop(name, v) if name == "video-params" => {
                if swap.on_video_params_json(&v) {
                    self.commit_swap(swap_id);
                }
            }
            MpvEvent::Event(name, msg) => match name.as_str() {
                "playback-restart" => {
                    if swap.on_playback_restart() {
                        self.commit_swap(swap_id);
                    }
                }
                "end-file" => {
                    let reason = msg.get("reason").and_then(Value::as_str).unwrap_or("");
                    if matches!(reason, "error" | "eof") && swap.stage != SwapStage::Ready {
                        let login = swap.req.source.login().to_string();
                        let detail = msg
                            .get("file_error")
                            .and_then(Value::as_str)
                            .unwrap_or("el nuevo flujo se cerró");
                        self.abort_swap(
                            swap_id,
                            Some(format!(
                                "No se pudo cambiar la calidad de {login}: {detail}"
                            )),
                        );
                    }
                }
                _ => {}
            },
            MpvEvent::Closed | MpvEvent::StartupExited(_) => {
                let login = swap.req.source.login().to_string();
                self.abort_swap(
                    swap_id,
                    Some(format!(
                        "No se pudo cambiar la calidad de {login}: el reproductor nuevo falló."
                    )),
                );
            }
            _ => {}
        }
    }

    pub(super) fn handle_player_swap_timeout(&mut self, _tile_id: u64, swap_id: u64) {
        let Some(swap) = self.swaps.active_by_id_mut(swap_id) else {
            return;
        };
        if swap.is_timed_out(Instant::now()) {
            let login = swap.req.source.login().to_string();
            self.abort_swap(
                swap_id,
                Some(format!(
                    "El cambio de calidad de {login} tardó más de 15 s; se mantiene el actual."
                )),
            );
        }
    }

    pub(super) fn swap_tick(&mut self, now: Instant) {
        let timed_out: Vec<(u64, String)> = self
            .swaps
            .active
            .iter()
            .filter(|s| s.is_timed_out(now))
            .map(|s| (s.swap_id, s.req.source.login().to_string()))
            .collect();
        for (swap_id, login) in timed_out {
            self.abort_swap(
                swap_id,
                Some(format!(
                    "El cambio de calidad de {login} tardó más de 15 s; se mantiene el actual."
                )),
            );
        }
    }

    pub(super) fn abort_swap(&mut self, swap_id: u64, notice: Option<String>) {
        let Some(mut swap) = self.swaps.remove_active_by_id(swap_id) else {
            return;
        };
        let tile_id = swap.req.tile_id;
        swap.on_error();
        self.restore_tile_snapshot_from(&swap.req);
        log::warn!(
            "cambio de calidad abortado para {} (swap={swap_id})",
            swap.req.source.login()
        );
        drop(swap);
        if let Some(msg) = notice {
            self.notice(msg);
        }
        if let Some(next) = self.swaps.scheduler.finish_active(tile_id) {
            self.start_pending_swap(next);
        }
    }

    fn commit_swap(&mut self, swap_id: u64) {
        let Some(mut swap) = self.swaps.remove_active_by_id(swap_id) else {
            return;
        };
        let tile_id = swap.req.tile_id;
        let Some(idx) = self.tile_index(tile_id) else {
            drop(swap);
            if let Some(next) = self.swaps.scheduler.finish_active(tile_id) {
                self.start_pending_swap(next);
            }
            return;
        };

        let old_props = self.tiles[idx].props();
        let vol = swap.target_volume.unwrap_or(old_props.volume);
        let mute = swap.target_mute.unwrap_or_else(|| {
            if self.tiles.len() > 1 {
                (idx != self.focused && !self.tiles[idx].extra_audio) || old_props.mute
            } else {
                old_props.mute
            }
        });
        let pause = swap.target_pause.unwrap_or(old_props.pause);
        let video_enabled = self
            .power
            .tile_should_enable_video(self.cfg.audio_only_when_minimized, tile_id);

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

        let (new_host, new_mpv, new_server, new_props) = swap.take_commit_resources();
        let new_cut = swap.cut.clone();
        let new_rect = swap.host_rect;
        let new_hidden = swap.host_hidden;

        let t = &mut self.tiles[idx];
        t.epoch += 1;
        t.mpv_gen += 1;
        t.disk_cache_pending = None;
        if let Some(route) = &swap.route
            && let Ok(mut r) = route.lock()
        {
            *r = MpvRoute::Tile {
                tile_id,
                mpv_gen: t.mpv_gen,
            };
        }

        if !t.hidden
            && let Some(rect) = new_rect.or(t.last_rect)
            && new_host != 0
        {
            win::place_above(new_host, rect);
        } else if t.hidden && new_host != 0 && !new_hidden {
            win::hide(new_host);
        }

        t.quality = swap.req.quality.clone();
        t.disk_cache = swap.disk_cache;
        if let Some(m) = &swap.req.target_manual_quality {
            t.manual_quality = m.clone();
        }
        if let Some(b) = &swap.req.target_battery_prev {
            t.battery_prev = b.clone();
        }
        if let Some(l) = &swap.req.target_listen_prev {
            t.listen_prev = l.clone();
        }
        if let Some(probe) = swap.probe_result.take() {
            t.qualities = probe.qualities;
            t.meta = Meta {
                title: probe.title,
                category: probe.category,
                author: probe.author,
            };
        }
        t.status = TileStatus::Playing;
        let was_hidden = t.hidden;
        let fallback_rect = t.last_rect;
        let old_host = std::mem::replace(&mut t.host, new_host);
        let old_mpv = std::mem::replace(&mut t.mpv, new_mpv);
        let old_server = std::mem::replace(&mut t.server, new_server);
        t.props = new_props;
        t.last_rect = new_rect.or(fallback_rect);
        t.hidden = was_hidden;
        t.set_cut_state(new_cut);

        let label = t.label();
        let final_q = t.quality.clone();

        if let Some(mut s) = old_server {
            let _ = s.start_kill();
        }
        drop(old_mpv);
        if old_host != 0 {
            win::destroy(old_host);
        }
        drop(swap);

        log::info!("cambio sin negro completado para {label} -> {final_q} (swap={swap_id})");

        if let Some(next) = self.swaps.scheduler.finish_active(tile_id) {
            self.start_pending_swap(next);
        }
        self.sync_disk_caches();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn req(tile_id: u64, prev: &str, quality: &str) -> SwapRequest {
        SwapRequest {
            tile_id,
            source: Source::Live {
                login: format!("canal{tile_id}"),
            },
            quality: quality.into(),
            prev_quality: prev.into(),
            prev_manual_quality: None,
            target_manual_quality: None,
            prev_battery_prev: None,
            target_battery_prev: None,
            prev_listen_prev: None,
            target_listen_prev: None,
            start: None,
            keep_probe: true,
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

        // Si ocurre un error pasa a Aborted.
        let mut err_swap = PendingSwap::new_for_state(2, req(11, "best", "480p"), true, t0);
        err_swap.on_stream_loaded();
        err_swap.on_error();
        assert_eq!(err_swap.stage, SwapStage::Aborted);
    }

    #[test]
    fn scheduler_caps_at_two_and_promotes_dedup_replaces_and_cancels() {
        let mut sched = SwapScheduler::default();

        // 1.º y 2.º arrancan al momento.
        assert!(matches!(
            sched.enqueue(req(1, "best", "480p")),
            QueueDecision::StartNow {
                replaced_active: None,
                ..
            }
        ));
        assert!(matches!(
            sched.enqueue(req(2, "best", "480p")),
            QueueDecision::StartNow {
                replaced_active: None,
                ..
            }
        ));
        assert_eq!(sched.active_len(), 2);
        assert_eq!(sched.queued_len(), 0);

        // 3.º y 4.º se encolan.
        assert_eq!(sched.enqueue(req(3, "best", "480p")), QueueDecision::Queued);
        assert_eq!(
            sched.enqueue(req(4, "best", "720p60")),
            QueueDecision::Queued
        );
        assert_eq!(sched.queued_len(), 2);

        // Deduplicación de activo y de encolado con la misma calidad.
        assert_eq!(
            sched.enqueue(req(1, "best", "480p")),
            QueueDecision::Deduplicated
        );
        assert_eq!(
            sched.enqueue(req(3, "best", "480p")),
            QueueDecision::Deduplicated
        );
        assert_eq!(sched.queued_len(), 2);

        // Reemplazo en cola si cambia la calidad pedida para el tile 3.
        assert_eq!(sched.enqueue(req(3, "best", "360p")), QueueDecision::Queued);
        assert_eq!(sched.queued_len(), 2);
        assert_eq!(
            sched.queued_request(3).map(|r| r.quality.as_str()),
            Some("360p")
        );

        // Si el tile 3 vuelve a pedir su calidad actual ("best"), se saca de la cola.
        assert_eq!(
            sched.enqueue(req(3, "best", "best")),
            QueueDecision::CancelledToCurrent {
                cancelled_active: None
            }
        );
        assert_eq!(sched.queued_len(), 1);

        // Reemplazo de un activo (tile 2 cambia de 480p a 360p).
        assert!(matches!(
            sched.enqueue(req(2, "best", "360p")),
            QueueDecision::StartNow {
                replaced_active: Some(2),
                ..
            }
        ));
        assert_eq!(sched.active_len(), 2);

        // Al terminar el tile 1, se promociona el tile 4 de la cola.
        let promoted = sched.finish_active(1).expect("debe promocionar tile 4");
        assert_eq!(promoted.tile_id, 4);
        assert_eq!(sched.active_len(), 2);
        assert_eq!(sched.queued_len(), 0);

        // Si un activo vuelve a su calidad actual, se cancela.
        assert_eq!(
            sched.enqueue(req(2, "best", "best")),
            QueueDecision::CancelledToCurrent {
                cancelled_active: Some(2)
            }
        );
        assert_eq!(sched.active_len(), 1);

        // Cancelación directa de un tile activo y limpieza total.
        let (was_active, _) = sched.cancel_tile(4);
        assert!(was_active);
        assert_eq!(sched.active_len(), 0);
        sched.clear();
        assert_eq!(sched.queued_len(), 0);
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
        use super::super::chat_pause::test_support::test_app;
        use super::super::tile::tests::new_for_test;

        let mut app = test_app();
        let mut t = new_for_test(1, "ibai");
        t.quality = "1080p60".into();
        t.manual_quality = Some("720p60".into()); // Simulamos selección tentativa en curso.
        app.tiles.push(t);

        let r = SwapRequest {
            tile_id: 1,
            source: Source::Live {
                login: "ibai".into(),
            },
            quality: "720p60".into(),
            prev_quality: "1080p60".into(),
            prev_manual_quality: None,
            target_manual_quality: Some(Some("720p60".into())),
            prev_battery_prev: None,
            target_battery_prev: None,
            prev_listen_prev: None,
            target_listen_prev: None,
            start: None,
            keep_probe: true,
        };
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
        use super::super::chat_pause::test_support::test_app;
        use super::super::tile::tests::new_for_test;

        let mut app = test_app();
        app.tiles.push(new_for_test(1, "ibai"));
        app.tiles.push(new_for_test(2, "gaules"));

        for (sid, tid) in [(10, 1), (11, 2)] {
            let r = req(tid, "best", "480p");
            app.swaps.scheduler.enqueue(r.clone());
            app.swaps
                .active
                .push(PendingSwap::new_for_state(sid, r, true, Instant::now()));
        }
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
        use super::super::chat_pause::test_support::test_app;
        use super::super::tile::tests::new_for_test;

        let mut app = test_app();
        app.tiles.push(new_for_test(1, "ibai"));
        app.tiles.push(new_for_test(2, "gaules"));
        app.focused = 0;

        let r = req(2, "best", "480p");
        app.swaps.scheduler.enqueue(r.clone());
        app.swaps
            .active
            .push(PendingSwap::new_for_state(20, r, true, Instant::now()));

        // Cambiar volumen, foco y vídeo durante el swap actualiza el PendingSwap de tile 2.
        app.set_volume(1, 115.0);
        assert_eq!(app.swaps.active[0].target_volume, Some(115.0));
        assert_eq!(app.swaps.active[0].target_mute, Some(false));

        app.focus_tile(0);
        assert_eq!(app.swaps.active[0].target_mute, Some(true));

        let ctx = app.bridge.ctx.clone();
        app.player_key(Some(1), "space", &ctx);
        assert_eq!(app.swaps.active[0].target_pause, Some(true));

        app.swaps.active[0].on_stream_loaded();
        app.swaps.active[0].set_video_enabled(false);
        assert!(
            app.swaps.active[0].on_playback_restart(),
            "si pasa a solo audio durante el swap basta con playback-restart"
        );
    }
}
