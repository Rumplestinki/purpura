//! Reproductores: cada "tile" es un mpv incrustado en una ventana hija. Hasta 6 en mosaico.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::player_swap::{MpvRoute, QualityChangeArgs, TileSwapSnapshot};
use super::tile::{
    MAX_TILES, Meta, PlayerEv, Props, Source, Tile, TileStatus, apply_prop, parse_channel,
    rewind_for, tile_uses_disk_cache,
};
use super::{App, Event, Page};
use crate::helix;
use crate::mpv::{Mpv, MpvEvent, MpvOptions};
use crate::streamlink::{self, DirectCacheKey, StreamOpts};
use crate::win::{self, RawHwnd};

/// Índice del reproductor principal al abrir el primer vídeo o directo.
const PRIMARY_TILE_IDX: usize = 0;
/// Cantidad de reproductores cuando sólo hay uno abierto.
const SINGLE_TILE_COUNT: usize = 1;

impl App {
    /// Retroceso que vale ahora en el recuadro `idx` (ver [`rewind_for`]).
    pub(super) fn tile_rewind(&self, idx: usize) -> Option<u32> {
        rewind_for(
            &self.cfg,
            self.tiles.get(idx).and_then(|t| t.source.as_ref()),
        )
    }

    pub(super) fn tile_wants_disk_cache(&self, idx: usize) -> bool {
        self.tile_rewind(idx).is_some() && tile_uses_disk_cache(idx, self.focused, self.tiles.len())
    }

    pub(super) fn stream_opts(&self) -> StreamOpts {
        StreamOpts {
            low_latency: self.cfg.low_latency,
            codecs: self.cfg.codecs.clone(),
        }
    }

    fn build_mpv_options(&self, cfg: &MpvSpawnCfg) -> Result<MpvOptions, String> {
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
            wid: Some(cfg.host),
            volume: cfg.volume,
            muted: cfg.muted,
            hwdec: self.cfg.hwdec,
            rewind_minutes: cfg.rewind_minutes,
            disk_cache: cfg.disk_cache,
            input_conf,
            // El registro de mpv es muy detallado: sólo se activa para diagnosticar problemas.
            log_file: std::env::var_os("PURPURA_MPV_LOG")
                .map(|_| crate::paths::logs_dir().join(format!("mpv-{}.log", cfg.slot))),
            // Con nuestra sesión de medios activa, la de mpv sobraría (saldrían dos).
            no_media_controls,
        })
    }

    pub(super) fn spawn_mpv_routed(
        &self,
        cfg: MpvSpawnCfg,
        props: Arc<Mutex<Props>>,
        route: Arc<Mutex<MpvRoute>>,
    ) -> Result<Mpv, String> {
        let opts = self.build_mpv_options(&cfg)?;
        if let Ok(mut p) = props.lock() {
            p.vid_on = cfg.video_enabled;
        }
        let bridge = self.bridge.clone();
        Mpv::spawn_with_video(&self.bridge.rt, &opts, cfg.video_enabled, move |ev| {
            let cur_route = *route.lock().unwrap_or_else(|e| e.into_inner());
            route_mpv_event(&bridge, cur_route, &props, ev);
        })
        .map_err(|e| format!("{e:#}"))
    }

    fn spawn_mpv(
        &self,
        id: u64,
        mpv_gen: u64,
        cfg: MpvSpawnCfg,
        props: Arc<Mutex<Props>>,
    ) -> Result<Mpv, String> {
        let route = Arc::new(Mutex::new(MpvRoute::Tile {
            tile_id: id,
            mpv_gen,
        }));
        self.spawn_mpv_routed(cfg, props, route)
    }

    fn create_tile(&mut self, muted: bool, disk_cache: bool) -> Result<usize, String> {
        if self.tiles.len() >= MAX_TILES {
            return Err(format!(
                "El mosaico admite como máximo {MAX_TILES} directos."
            ));
        }
        let parent = self.main_hwnd.ok_or("La ventana aún no está lista.")?;
        let host = win::create_video_host(parent).map_err(|e| format!("{e:#}"))?;
        // Todavía sin fuente: lo que toque a un vídeo o clip se aplica antes de cargarlo.
        let rewind_minutes = rewind_for(&self.cfg, None);
        let disk_cache = disk_cache && rewind_minutes.is_some();
        let id = self.next_tile_id;
        self.next_tile_id += 1;
        let slot = self.free_log_slot();
        let props = Arc::new(Mutex::new(Props {
            volume: self.cfg.volume,
            mute: muted,
            vid_on: true,
            ..Default::default()
        }));
        let video_enabled = self
            .power
            .tile_should_enable_video(self.cfg.audio_only_when_minimized, id);
        let mpv_cfg = MpvSpawnCfg {
            host,
            volume: self.cfg.volume,
            muted,
            slot,
            disk_cache,
            rewind_minutes,
            video_enabled,
        };
        let mpv = match self.spawn_mpv(id, 0, mpv_cfg, props.clone()) {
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
            self.notice(invalid_channel_notice(input));
            return;
        };
        let Some(idx) = self.target_tile(tile) else {
            return;
        };
        let tile_id = self.tiles[idx].id;
        self.cancel_tile_swap(tile_id);
        let same_channel = self.tiles[idx].live_login() == Some(login.as_str());
        if !same_channel {
            if let Some(old_login) = self.tiles[idx].live_login().map(str::to_string) {
                self.invalidate_direct_cache_if_unused(&old_login, Some(idx));
            }
            let t = &mut self.tiles[idx];
            t.qualities.clear();
            t.manual_quality = None;
            t.meta = Meta::default();
        }
        self.cfg.remember_channel(&login);
        self.mark_dirty();
        self.ensure_chat(&login);
        let quality = self.role_quality_of(idx);
        self.apply_channel_volume(idx, &login);
        if self.tiles[idx].chat_login() != Some(login.as_str()) {
            self.clear_all_chat_pauses();
        }
        self.start_capped(idx, Source::Live { login }, quality, None);
        self.prune_chats();
        if self.page != Page::Watch {
            self.navigate(Page::Watch);
        }
    }

    /// Abre una lista de canales (`--channel a,b`) difiriendo el arranque de Streamlink hasta que
    /// `draw_tiles` conozca el tamaño real de cada recuadro, evitando recargas tras el primer fotograma.
    pub(super) fn open_pending_channels_batch(&mut self, list: &str) {
        let logins = self.new_channel_logins(list);
        if logins.is_empty() {
            return;
        }
        if self.hidden || (logins.len() == 1 && self.tiles.is_empty()) {
            for (i, login) in logins.into_iter().enumerate() {
                if i == 0 && self.tiles.is_empty() {
                    self.open_live(None, &login);
                } else {
                    self.add_to_mosaic(&login);
                }
            }
            return;
        }
        if !self.tiles.is_empty() {
            self.solo = None;
        }
        let mut prepared = 0usize;
        for login in logins {
            let Some(idx) = self.pending_tile_slot() else {
                break;
            };
            self.cfg.remember_channel(&login);
            self.ensure_chat(&login);
            self.apply_channel_volume(idx, &login);
            let t = &mut self.tiles[idx];
            t.source = Some(Source::Live { login });
            t.status = TileStatus::Starting;
            t.qualities.clear();
            t.manual_quality = None;
            t.meta = Meta::default();
            t.pending_start = true;
            prepared += 1;
        }
        if prepared > 0 {
            self.mark_dirty();
            self.clear_all_chat_pauses();
            self.prune_chats();
            if self.page != Page::Watch {
                self.navigate(Page::Watch);
            }
            self.bridge.ctx.request_repaint();
        }
    }

    /// Canales válidos de `list` que aún no están abiertos, sin repetir (avisa de los inválidos).
    fn new_channel_logins(&mut self, list: &str) -> Vec<String> {
        let mut logins: Vec<String> = Vec::new();
        for raw in list.split(',').map(str::trim).filter(|c| !c.is_empty()) {
            let Some(login) = parse_channel(raw) else {
                self.notice(invalid_channel_notice(raw));
                continue;
            };
            let open = self.tiles.iter().any(|t| t.live_login() == Some(&login));
            if !open && !logins.contains(&login) {
                logins.push(login);
            }
        }
        logins
    }

    /// Recuadro para el siguiente canal del lote: el principal si no hay ninguno o uno nuevo
    /// del mosaico, silenciado.
    fn pending_tile_slot(&mut self) -> Option<usize> {
        if self.tiles.is_empty() {
            return self.target_tile(None);
        }
        let next_idx = self.tiles.len();
        let disk_cache = tile_uses_disk_cache(next_idx, self.focused, next_idx + 1);
        self.create_tile(true, disk_cache)
            .map_err(|e| self.notice(e))
            .ok()
    }

    /// Volumen recordado para `login`, en el mpv del recuadro y en sus propiedades.
    fn apply_channel_volume(&mut self, idx: usize, login: &str) {
        let Some(v) = self.cfg.channel_volumes.get(login).copied() else {
            return;
        };
        if let Some(m) = self.tiles[idx].mpv() {
            m.set("volume", v);
        }
        if let Ok(mut p) = self.tiles[idx].props.lock() {
            p.volume = v;
        }
    }

    /// Arranca los directos cuya carga se difirió hasta conocer su área real en `draw_tiles`;
    /// con el área aún vacía esperan al siguiente fotograma.
    pub(super) fn flush_pending_starts(&mut self, area: eframe::egui::Rect) {
        if !area.is_positive() {
            return;
        }
        for idx in 0..self.tiles.len() {
            if !self.tiles[idx].pending_start {
                continue;
            }
            self.tiles[idx].pending_start = false;
            let Some(source) = self.tiles[idx].source.clone() else {
                continue;
            };
            let q = self.role_quality_of(idx);
            let effective = self.effective_quality_for_battery(&q);
            self.tiles[idx].quality = effective;
            self.start_capped(idx, source, q, None);
        }
    }

    /// Abre un directo en un reproductor nuevo del mosaico (silenciado y con la calidad que le corresponda).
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
                let q = self.role_quality_of(idx);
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
        let tile_id = self.tiles[idx].id;
        self.cancel_tile_swap(tile_id);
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
        self.sync_chat_pauses_after_tile_change();
        self.navigate(Page::Watch);
    }

    pub fn open_clip(&mut self, c: &helix::Clip, login: &str) {
        let Some(idx) = self.target_tile(None) else {
            return;
        };
        let tile_id = self.tiles[idx].id;
        self.cancel_tile_swap(tile_id);
        if !streamlink::valid_twitch_url(&c.url) {
            let tile = &mut self.tiles[idx];
            tile.stop_playback();
            tile.source = None;
            tile.status =
                TileStatus::Error("La URL del clip no es una dirección válida de Twitch.".into());
            self.prune_chats();
            self.sync_chat_pauses_after_tile_change();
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
        self.sync_chat_pauses_after_tile_change();
        self.navigate(Page::Watch);
    }

    pub(super) fn start_source(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        start: Option<f64>,
    ) {
        self.start_source_inner(idx, source, quality, start, false);
    }

    pub(super) fn start_source_inner(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        start: Option<f64>,
        keep_probe: bool,
    ) {
        let Some(sl) = self.tools.streamlink.clone() else {
            if let Some(t) = self.tiles.get_mut(idx) {
                t.status = TileStatus::Error(
                    "No se encontró Streamlink. Instálalo con «winget install Streamlink.Streamlink».".into(),
                );
            }
            return;
        };
        if !self.ensure_tile_mpv(idx, &source) {
            return;
        }
        let (tile_id, epoch) =
            self.reset_tile_for_source(idx, source.clone(), quality.clone(), keep_probe);
        let light = self.cfg.light_mosaic && idx != self.focused && self.tiles.len() > 1;
        let run_probe = !keep_probe;
        self.spawn_source_tasks(
            idx,
            SourceLaunch {
                sl,
                tile_id,
                epoch,
                source,
                quality,
                start,
                light,
                run_probe,
            },
        );
    }

    /// Relanza el mpv del recuadro si ya no corre, con la caché que pide `source`.
    fn ensure_tile_mpv(&mut self, idx: usize, source: &Source) -> bool {
        let respawn = self.tiles[idx].mpv.as_mut().is_none_or(|m| !m.is_running());
        if !respawn {
            return true;
        }
        let next_gen = self.tiles[idx].mpv_gen + 1;
        self.tiles[idx].mpv_gen = next_gen;
        let t = &self.tiles[idx];
        let p = t.props();
        let muted = if self.tiles.len() > 1 {
            idx != self.focused && !t.extra_audio
        } else {
            p.mute
        };
        let (host, id, props, volume, slot) = (t.host, t.id, t.props.clone(), p.volume, t.log_slot);
        let rewind_minutes = rewind_for(&self.cfg, Some(source));
        let disk_cache =
            rewind_minutes.is_some() && tile_uses_disk_cache(idx, self.focused, self.tiles.len());
        let video_enabled = self
            .power
            .tile_should_enable_video(self.cfg.audio_only_when_minimized, id);
        let mpv_cfg = MpvSpawnCfg {
            host,
            volume,
            muted,
            slot,
            disk_cache,
            rewind_minutes,
            video_enabled,
        };
        match self.spawn_mpv(id, next_gen, mpv_cfg, props) {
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

    fn reset_tile_for_source(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        keep_probe: bool,
    ) -> (u64, u64) {
        // La fuente va primero: de ella depende la caché que toca.
        self.tiles[idx].source = Some(source);
        let want_disk_cache = self.tile_wants_disk_cache(idx);
        let tile = &mut self.tiles[idx];
        tile.epoch += 1;
        tile.pending_start = false;
        tile.disk_cache_pending = None;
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
            p.forward_bytes = 0;
            p.duration = None;
            p.video = None;
        }
        // La pausa de mpv sigue tras cargar otro flujo: el nuevo lleva en pausa desde ahora.
        tile.paused_since = tile.paused_since.map(|_| Instant::now());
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
        if !keep_probe {
            tile.meta = Meta::default();
        }
        let res = (tile.id, tile.epoch);
        super::quality_menu::close(&self.bridge.ctx, idx);
        res
    }

    fn spawn_source_tasks(&mut self, idx: usize, launch: SourceLaunch) {
        let SourceLaunch {
            sl,
            tile_id,
            epoch,
            source,
            quality,
            start,
            light,
            run_probe,
        } = launch;
        let target = StreamTaskTarget::tile(tile_id, epoch);
        match source {
            Source::Live { login } if !light => {
                log::info!("cargando {login} en calidad {quality} (probe={run_probe})");
                let url = streamlink::channel_url(&login);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                drop(self.spawn_live_server_tasks(sl, target, url, fallbacks, run_probe));
            }
            Source::Live { login } => {
                let url = streamlink::channel_url(&login);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                let opts = self.stream_opts();
                let key = DirectCacheKey {
                    url: url.clone(),
                    codecs: opts.codecs,
                    low_latency: opts.low_latency,
                };
                if let Some(cached) = self.direct_cache.get(&key, &fallbacks, Instant::now()) {
                    log::info!(
                        "mosaico ligero: reutilizando URL en caché para {login} ({quality}) sin lanzar streamlink"
                    );
                    self.handle_direct(idx, epoch, Ok(cached), None, false);
                    return;
                }
                log::info!("cargando {login} en calidad {quality} (modo=ligero)");
                drop(self.spawn_direct_task(sl, target, url, fallbacks, None));
            }
            Source::Vod { id, .. } => {
                let url = streamlink::vod_url(&id);
                let fallbacks = streamlink::quality_fallbacks(&quality);
                drop(self.spawn_direct_task(sl, target, url, fallbacks, start));
            }
            Source::Clip { url, .. } => {
                drop(self.spawn_direct_task(sl, target, url, "best".into(), None));
            }
        }
    }

    pub(super) fn spawn_live_server_tasks(
        &self,
        sl: PathBuf,
        target: StreamTaskTarget,
        url: String,
        fallbacks: String,
        run_probe: bool,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let opts = self.stream_opts();
        let mut handles = Vec::new();
        if run_probe {
            let (b1, sl2, opts2, url2) =
                (self.bridge.clone(), sl.clone(), opts.clone(), url.clone());
            handles.push(self.bridge.rt.spawn(async move {
                let result = streamlink::probe(&sl2, &url2, &opts2).await;
                send_player_or_swap(
                    &b1,
                    target.tile_id,
                    target.swap_id,
                    PlayerEv::Probed {
                        epoch: target.epoch,
                        result,
                    },
                );
            }));
        }
        let b2 = self.bridge.clone();
        handles.push(self.bridge.rt.spawn(async move {
            let result = streamlink::start_live_server(&sl, &url, &fallbacks, &opts)
                .await
                .map_err(|e| format!("{e:#}"));
            send_player_or_swap(
                &b2,
                target.tile_id,
                target.swap_id,
                PlayerEv::Server {
                    epoch: target.epoch,
                    result,
                },
            );
        }));
        handles
    }

    pub(super) fn spawn_direct_task(
        &self,
        sl: PathBuf,
        target: StreamTaskTarget,
        url: String,
        quality: String,
        start: Option<f64>,
    ) -> tokio::task::JoinHandle<()> {
        let opts = self.stream_opts();
        let b = self.bridge.clone();
        self.bridge.rt.spawn(async move {
            let result = streamlink::probe_direct(&sl, &url, &quality, &opts).await;
            send_player_or_swap(
                &b,
                target.tile_id,
                target.swap_id,
                PlayerEv::Direct {
                    epoch: target.epoch,
                    result,
                    start,
                },
            );
        })
    }

    /// Cambio de calidad elegido a mano: se respeta aunque se vaya con batería.
    pub fn set_quality(&mut self, idx: usize, quality: &str) {
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        let snap = TileSwapSnapshot::of(t);
        t.battery_prev = None;
        self.restart_with_quality_snapshot(idx, quality, snap, Some(None));
    }

    pub(super) fn restart_with_quality_snapshot(
        &mut self,
        idx: usize,
        quality: &str,
        snap: TileSwapSnapshot,
        battery_prev_override: Option<Option<String>>,
    ) {
        let Some(t) = self.tiles.get(idx) else { return };
        let Some(source) = t.source.clone() else {
            return;
        };
        let start = match source {
            Source::Vod { .. } => t.props().time_pos,
            _ => None,
        };
        let keep_probe = should_skip_probe(&source, &t.qualities);
        self.apply_quality_change(QualityChangeArgs {
            idx,
            source,
            quality: quality.to_string(),
            start,
            keep_probe,
            snap,
            battery_prev_override,
        });
    }

    pub fn retry(&mut self, idx: usize) {
        if let Some(t) = self.tiles.get(idx)
            && let Some(source) = t.source.clone()
        {
            let tile_id = t.id;
            let q = t.quality.clone();
            self.cancel_tile_swap(tile_id);
            if let Source::Live { login } = &source {
                self.direct_cache
                    .invalidate_url(&streamlink::channel_url(login));
            }
            self.start_source(idx, source, q, None);
        }
    }

    fn invalidate_direct_cache_if_unused(&mut self, login: &str, exclude_idx: Option<usize>) {
        let still_open = self.tiles.iter().enumerate().any(|(i, t)| {
            Some(i) != exclude_idx
                && t.live_login()
                    .is_some_and(|l| l.eq_ignore_ascii_case(login))
        });
        if !still_open {
            self.direct_cache
                .invalidate_url(&streamlink::channel_url(login));
        }
    }

    pub fn close_tile(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        let closed_id = self.tiles[idx].id;
        self.cancel_tile_swap(closed_id);
        self.save_vod_position(idx);
        if self.solo == Some(closed_id) {
            self.solo = None;
        }
        let closed_login = self.tiles[idx].live_login().map(str::to_string);
        let had_sound = self.tiles.get(self.focused).map(|t| t.id);
        self.tiles.remove(idx);
        if let Some(login) = closed_login {
            self.invalidate_direct_cache_if_unused(&login, None);
        }
        self.unmute_sole_tile(had_sound);
        if self.tiles.is_empty() {
            self.focused = 0;
            self.roles.clear();
            self.direct_cache.clear();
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
            if self.tiles.len() == 1 {
                self.apply_roles();
            }
        }
        self.prune_chats();
        self.sync_chat_pauses_after_tile_change();
    }

    /// Si sólo queda uno que estaba silenciado por ser secundario, vuelve a sonar (si era el
    /// principal, se respeta su silencio). También su cambio de calidad en curso, si lo hay.
    fn unmute_sole_tile(&mut self, had_sound: Option<u64>) {
        if let [last] = self.tiles.as_slice()
            && Some(last.id) != had_sound
            && !last.extra_audio
        {
            last.set_muted(false);
            self.swaps.set_tile_target_mute(last.id, false);
        }
    }

    /// Da el foco (audio y chat) a un reproductor del mosaico sin recargar la reproducción.
    pub fn focus_tile(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        let changed = self.focused != idx;
        if changed {
            self.clear_all_chat_pauses();
        }
        self.focused = idx;
        if self.tiles.len() > 1 {
            let mut mutes = Vec::with_capacity(self.tiles.len());
            for (i, t) in self.tiles.iter().enumerate() {
                let muted = i != idx && !t.extra_audio;
                t.set_muted(muted);
                mutes.push((t.id, muted));
            }
            for (id, muted) in mutes {
                self.swaps.set_tile_target_mute(id, muted);
            }
        }
        if changed {
            let login = self.tiles[idx].label();
            log::info!("foco cambiado a recuadro {idx} ({login}): sin recarga");
        }
        self.sync_disk_caches();
    }

    /// Sincroniza `cache-on-disk` en caliente por IPC en todos los recuadros según el foco actual,
    /// activándola en el enfocado y desactivándola en cualquier secundario que la tuviera activa.
    pub(super) fn sync_disk_caches(&mut self) {
        for i in 0..self.tiles.len() {
            self.sync_tile_disk_cache(i);
        }
    }

    /// Ajusta `cache-on-disk` en caliente por IPC para el recuadro `idx` si su estado actual
    /// difiere del de su papel (`tile_wants_disk_cache`), sin recargar nunca el directo.
    pub(super) fn sync_tile_disk_cache(&mut self, idx: usize) {
        let want = self.tile_wants_disk_cache(idx);
        let Some(t) = self.tiles.get(idx) else {
            return;
        };
        if t.disk_cache == want || t.disk_cache_pending.is_some_and(|(e, _)| e == t.epoch) {
            return;
        }
        self.send_tile_cache(idx);
    }

    /// Manda por IPC al mpv del recuadro `idx` la caché que le toca ahora.
    fn send_tile_cache(&mut self, idx: usize) {
        let want = self.tile_wants_disk_cache(idx);
        let cache = crate::mpv::cache_config_for_role(want, self.tile_rewind(idx));
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        let Some(handle) = t.mpv().map(|m| m.handle()) else {
            return;
        };
        let (tile_id, epoch) = (t.id, t.epoch);
        t.disk_cache_pending = Some((epoch, want));
        let b = self.bridge.clone();
        self.bridge.spawn(async move {
            let result = handle
                .set_disk_cache(cache)
                .await
                .map_err(|e| format!("{e:#}"));
            b.send(Event::Player {
                tile: tile_id,
                ev: PlayerEv::DiskCacheUpdated {
                    epoch,
                    disk_cache: want,
                    result,
                },
            });
        });
    }

    /// El retroceso del directo se encendió o apagó con directos abiertos: la caché nueva vale
    /// al momento, también en los reproductores de un cambio de calidad en curso.
    pub(super) fn apply_rewind_setting(&mut self) {
        for idx in 0..self.tiles.len() {
            self.send_tile_cache(idx);
            let (tile_id, want) = (self.tiles[idx].id, self.tile_wants_disk_cache(idx));
            let rewind = self.tile_rewind(idx);
            if let Some(swap) = self.swaps.active_for_tile_mut(tile_id) {
                swap.disk_cache = want;
                if let Some(m) = &swap.mpv {
                    let cache = crate::mpv::cache_config_for_role(want, rewind);
                    m.apply_cache_config(&cache, &crate::paths::video_cache_dir());
                }
            }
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
    }
}

/// Parámetros de lanzamiento de un proceso `mpv` (reproductor o `PendingSwap`).
pub(super) struct MpvSpawnCfg {
    pub host: RawHwnd,
    pub volume: f64,
    pub muted: bool,
    pub slot: usize,
    pub disk_cache: bool,
    /// Retroceso que vale para lo que va a reproducir (`None` = apagado).
    pub rewind_minutes: Option<u32>,
    pub video_enabled: bool,
}

/// Destino de las tareas asíncronas de Streamlink (`Tile` o `PendingSwap`).
#[derive(Debug, Clone, Copy)]
pub(super) struct StreamTaskTarget {
    pub tile_id: u64,
    pub epoch: u64,
    pub swap_id: Option<u64>,
}

impl StreamTaskTarget {
    /// Destino del reproductor normal del recuadro (sin cambio en curso).
    pub(super) fn tile(tile_id: u64, epoch: u64) -> Self {
        Self {
            tile_id,
            epoch,
            swap_id: None,
        }
    }
}

/// Envía un evento al reproductor normal o al `PendingSwap` activo según corresponda.
fn send_player_or_swap(bridge: &super::Bridge, tile_id: u64, swap_id: Option<u64>, ev: PlayerEv) {
    match swap_id {
        Some(swap_id) => bridge.send(Event::PlayerSwap {
            tile: tile_id,
            swap_id,
            ev,
        }),
        None => bridge.send(Event::Player { tile: tile_id, ev }),
    }
}

/// Lleva un evento de mpv a su destino actual. Las propiedades se aplican aquí: en un recuadro
/// repintan si importan y a un cambio en curso sólo se le pasa `video-params` (primer fotograma).
fn route_mpv_event(bridge: &super::Bridge, route: MpvRoute, props: &Mutex<Props>, ev: MpvEvent) {
    let (tile_id, swap_id, mpv_gen) = match route {
        MpvRoute::Tile { tile_id, mpv_gen } => (tile_id, None, mpv_gen),
        MpvRoute::Swap { tile_id, swap_id } => (tile_id, Some(swap_id), 0),
    };
    let ev = match ev {
        MpvEvent::Prop(name, v) => {
            let important = props
                .lock()
                .map(|mut p| apply_prop(&mut p, &name, &v))
                .unwrap_or(false);
            if swap_id.is_none() && important {
                bridge.ctx.request_repaint();
            }
            if swap_id.is_none() || name != "video-params" {
                return;
            }
            MpvEvent::Prop(name, v)
        }
        other => other,
    };
    send_player_or_swap(bridge, tile_id, swap_id, PlayerEv::Mpv { mpv_gen, ev });
}

struct SourceLaunch {
    sl: PathBuf,
    tile_id: u64,
    epoch: u64,
    source: Source,
    quality: String,
    start: Option<f64>,
    light: bool,
    run_probe: bool,
}

/// Omite el `probe --json` redundante al cambiar de calidad sobre un mismo directo ya sondeado.
pub(super) fn should_skip_probe(source: &Source, qualities: &[String]) -> bool {
    matches!(source, Source::Live { .. }) && !qualities.is_empty()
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

/// Aviso al intentar abrir un canal con texto vacío o no válido.
fn invalid_channel_notice(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        "Escribe el nombre de un canal.".to_string()
    } else {
        format!("«{trimmed}» no es un nombre de canal válido.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_channel_notice_distinguishes_empty_from_malformed() {
        assert_eq!(invalid_channel_notice(""), "Escribe el nombre de un canal.");
        assert_eq!(
            invalid_channel_notice("   \t\n"),
            "Escribe el nombre de un canal."
        );
        assert_eq!(
            invalid_channel_notice("hola mundo!"),
            "«hola mundo!» no es un nombre de canal válido."
        );
        assert_eq!(
            invalid_channel_notice("  hola mundo!  "),
            "«hola mundo!» no es un nombre de canal válido."
        );
    }

    #[test]
    fn consecutive_role_passes_trigger_only_one_reload() {
        /// Número de recargas esperadas tras dos pasadas seguidas de `apply_roles`.
        const EXPECTED_RELOADS: usize = 1;

        for (initial_quality, main, preferred, secondary, expected_quality) in [
            ("480p", true, "best", "480p", "best"),
            ("best", false, "best", "480p", "480p"),
        ] {
            let mut quality = initial_quality.to_string();
            let mut disk_cache = false;
            let want_disk_cache = true;
            let mut reloads = 0usize;

            for _ in 0..2 {
                if let Some(next_q) =
                    super::super::mosaic::role_quality(&quality, main, preferred, secondary, None)
                {
                    apply_source_role_state(&mut quality, &mut disk_cache, next_q, want_disk_cache);
                    reloads += 1;
                }
            }

            assert_eq!(
                reloads, EXPECTED_RELOADS,
                "dos pasadas seguidas tras cambiar de papel ({initial_quality}, principal: {main}) deben lanzar un solo Streamlink"
            );
            assert_eq!(quality, expected_quality);
            assert!(
                disk_cache,
                "la caché pedida debe quedar fijada al iniciar la recarga"
            );
        }
    }

    #[test]
    fn focus_tile_never_reloads_and_hot_disk_cache_updates_only_on_confirmation() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        let mut app = test_app();
        app.cfg.rewind_enabled = true;
        let mut t0 = test_live_tile(1, "ibai");
        t0.quality = "best".into();
        t0.disk_cache = true;
        let mut t1 = test_live_tile(2, "gaules");
        t1.quality = "480p".into();
        t1.disk_cache = false;
        app.tiles.push(t0);
        app.tiles.push(t1);
        app.focused = 0;

        // Cambiar el foco repetidamente no incrementa la época (0 recargas) ni cambia calidades.
        for target in [1, 0, 1, 0, 1] {
            app.focus_tile(target);
            assert_eq!(app.focused, target);
            assert_eq!(app.tiles[0].epoch, 1);
            assert_eq!(app.tiles[1].epoch, 1);
            assert_eq!(app.tiles[0].quality, "best");
            assert_eq!(app.tiles[1].quality, "480p");
        }
        assert!(
            app.tiles[0].disk_cache,
            "tile 0 no debe marcar disk_cache = false antes de confirmación IPC"
        );
        assert!(
            !app.tiles[1].disk_cache,
            "tile 1 no debe marcar disk_cache = true antes de confirmación IPC"
        );

        // Si el IPC falla o expira al activar o desactivar, no recarga y conserva el estado previo.
        app.handle_player(
            1,
            PlayerEv::DiskCacheUpdated {
                epoch: 1,
                disk_cache: false,
                result: Err("mpv no respondió".into()),
            },
        );
        app.handle_player(
            2,
            PlayerEv::DiskCacheUpdated {
                epoch: 1,
                disk_cache: true,
                result: Err("mpv no respondió".into()),
            },
        );
        assert_eq!(app.tiles[0].epoch, 1);
        assert_eq!(app.tiles[1].epoch, 1);
        assert!(app.tiles[0].disk_cache);
        assert!(!app.tiles[1].disk_cache);

        // Una confirmación de época obsoleta se ignora en ambos sentidos.
        app.handle_player(
            1,
            PlayerEv::DiskCacheUpdated {
                epoch: 0,
                disk_cache: false,
                result: Ok(()),
            },
        );
        app.handle_player(
            2,
            PlayerEv::DiskCacheUpdated {
                epoch: 0,
                disk_cache: true,
                result: Ok(()),
            },
        );
        assert!(app.tiles[0].disk_cache);
        assert!(!app.tiles[1].disk_cache);

        // Al confirmarse con la época vigente, desactiva tile 0 y activa tile 1 sin recargar.
        app.handle_player(
            1,
            PlayerEv::DiskCacheUpdated {
                epoch: 1,
                disk_cache: false,
                result: Ok(()),
            },
        );
        app.handle_player(
            2,
            PlayerEv::DiskCacheUpdated {
                epoch: 1,
                disk_cache: true,
                result: Ok(()),
            },
        );
        assert_eq!(app.tiles[0].epoch, 1);
        assert_eq!(app.tiles[1].epoch, 1);
        assert!(!app.tiles[0].disk_cache);
        assert!(app.tiles[1].disk_cache);
    }

    #[test]
    fn should_skip_probe_only_when_live_already_has_qualities() {
        let live = Source::Live {
            login: "ibai".into(),
        };
        let vod = Source::Vod {
            id: "123".into(),
            login: "ibai".into(),
            title: "VOD".into(),
        };
        assert!(!should_skip_probe(&live, &[]));
        assert!(should_skip_probe(&live, &["1080p60".into()]));
        assert!(!should_skip_probe(&vod, &["1080p60".into()]));
    }
}
