//! Eventos de los reproductores (Streamlink y mpv), temporizador y guardado de posición de VOD.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::App;
use super::tile::{Meta, PlayerEv, Source, Tile, TileStatus};
use crate::mpv::MpvEvent;
use crate::streamlink::{self, DirectCacheKey, ProbeError};
use crate::win;

/// Tope de posiciones guardadas de vídeos (VOD) en `config.json`.
const MAX_VOD_POSITIONS: usize = 200;

impl App {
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
            } => self.handle_direct(idx, epoch, result, start, true),
            PlayerEv::DiskCacheUpdated {
                epoch,
                disk_cache,
                result,
            } => {
                self.handle_disk_cache_updated(idx, epoch, disk_cache, result);
            }
            PlayerEv::ClipSaved(result) => match result {
                Ok(path) => {
                    if let Some(m) = self.tiles[idx].mpv() {
                        m.show_text("Clip guardado");
                    }
                    self.notice(format!("Clip guardado en {}", path.display()));
                }
                Err(e) => self.notice(format!("No se pudo guardar el clip: {e}")),
            },
            PlayerEv::Mpv { mpv_gen, ev } => self.handle_mpv(idx, mpv_gen, ev),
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
        let rewind = self.tile_rewind(idx);
        let tile = &mut self.tiles[idx];
        if tile.epoch != epoch || tile.status == TileStatus::Offline {
            return; // el servidor sobrante se mata al soltarlo
        }
        match result {
            Ok(server) => {
                apply_tile_cache_before_load(tile, want_disk_cache, rewind);
                if let Some(m) = tile.mpv() {
                    m.load(&server.url, &[]);
                }
                tile.server = Some(server.child);
                tile.ad.watch = server.ads;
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

    fn handle_disk_cache_updated(
        &mut self,
        idx: usize,
        epoch: u64,
        disk_cache: bool,
        result: Result<(), String>,
    ) {
        let tile = &mut self.tiles[idx];
        if tile.epoch != epoch {
            return;
        }
        if tile
            .disk_cache_pending
            .is_some_and(|(e, target)| e == epoch && target == disk_cache)
        {
            tile.disk_cache_pending = None;
        }
        match result {
            Ok(()) => {
                tile.disk_cache = disk_cache;
                let action = if disk_cache {
                    "activada"
                } else {
                    "desactivada"
                };
                log::info!(
                    "cache-on-disk {action} en caliente por IPC para {}",
                    tile.label()
                );
                if self.tile_wants_disk_cache(idx) != disk_cache {
                    self.sync_tile_disk_cache(idx);
                }
            }
            Err(e) => {
                // No recargar si falla o expira el IPC: seguir reproduciendo sin interrupción.
                let verb = if disk_cache { "activar" } else { "desactivar" };
                log::warn!(
                    "no se pudo {verb} cache-on-disk en caliente para {} (sin recarga): {e}",
                    tile.label()
                );
            }
        }
    }

    pub(super) fn handle_direct(
        &mut self,
        idx: usize,
        epoch: u64,
        result: Result<streamlink::DirectProbe, ProbeError>,
        start: Option<f64>,
        store_in_cache: bool,
    ) {
        /// Umbral mínimo en segundos para reanudar un vídeo desde la posición guardada.
        const MIN_RESUME_SECS: f64 = 5.0;
        let want_disk_cache = self.tile_wants_disk_cache(idx);
        let rewind = self.tile_rewind(idx);
        let stream_opts = self.stream_opts();
        let tile = &mut self.tiles[idx];
        if should_ignore_direct_result(tile.epoch, epoch, tile.source.as_ref(), &tile.status) {
            return;
        }
        match result {
            Ok(direct) => {
                let cache_entry = if store_in_cache
                    && !direct.urls.is_empty()
                    && let Some(Source::Live { login }) = &tile.source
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
                if should_store_direct_meta(tile.source.as_ref()) {
                    apply_probe_meta(tile, direct.probe);
                }
                let opts: Vec<(&str, String)> = start
                    .filter(|s| *s > MIN_RESUME_SECS)
                    .map(|s| vec![("start", format!("{s:.1}"))])
                    .unwrap_or_default();
                apply_tile_cache_before_load(tile, want_disk_cache, rewind);
                if let Some(m) = tile.mpv() {
                    m.load(&direct.url, &opts);
                }
                if let Some((key, probe, urls)) = cache_entry {
                    self.direct_cache.insert(key, probe, urls, Instant::now());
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

    fn handle_mpv(&mut self, idx: usize, mpv_gen: u64, ev: MpvEvent) {
        if self.tiles[idx].mpv_gen != mpv_gen {
            return;
        }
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
        self.ad_notice_tick();
    }

    pub(super) fn save_vod_position(&mut self, idx: usize) {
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

fn apply_tile_cache_before_load(tile: &mut Tile, want_disk_cache: bool, rewind: Option<u32>) {
    let cache = crate::mpv::cache_config_for_role(want_disk_cache, rewind);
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

#[cfg(test)]
mod tests {
    use super::*;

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
