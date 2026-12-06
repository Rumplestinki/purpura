//! Reproductores: cada "tile" es un mpv incrustado en una ventana hija. Hasta 6 en mosaico.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::tile::{
    MAX_TILES, Meta, PlayerEv, Props, Source, Tile, TileStatus, apply_prop, parse_channel,
    tile_uses_disk_cache,
};
use super::{App, Event, Page};
use crate::helix;
use crate::mpv::{Mpv, MpvEvent, MpvOptions};
use crate::streamlink::{self, StreamOpts};
use crate::win::{self, RawHwnd};

/// Índice del reproductor principal al abrir el primer vídeo o directo.
const PRIMARY_TILE_IDX: usize = 0;
/// Cantidad de reproductores cuando sólo hay uno abierto.
const SINGLE_TILE_COUNT: usize = 1;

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
            self.notice(invalid_channel_notice(input));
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
        if self.tiles[idx].chat_login() != Some(login.as_str()) {
            self.clear_all_chat_pauses();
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
        self.sync_chat_pauses_after_tile_change();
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
        tile.meta = Meta::default();
        let res = (tile.id, tile.epoch);
        super::quality_menu::close(&self.bridge.ctx, idx);
        res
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
        self.sync_chat_pauses_after_tile_change();
    }

    /// Da el foco (audio y chat) a un reproductor del mosaico.
    pub fn focus_tile(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        if self.focused != idx {
            self.clear_all_chat_pauses();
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
}
