//! Acciones de control del reproductor (gestos, atajos, volumen, saltos, clips) y colocación de ventanas.

use std::time::{Duration, Instant};

use eframe::egui;
use serde_json::json;

use super::mosaic::TileAction;
use super::tile::{PlayerEv, Source, Tile, TileStatus};
use super::{App, Event, Page};
use crate::win;

/// Margen desde el inicio del búfer al saltar en un directo.
pub(super) const CACHE_START_MARGIN_SECS: f64 = 0.5;
/// Margen desde el final del búfer para saltos relativos hacia delante.
pub(super) const CACHE_END_MARGIN_SECS: f64 = 1.0;
/// Margen desde el final del búfer al volver al directo (`go_live` o clic en el borde).
pub(super) const GO_LIVE_MARGIN_SECS: f64 = 1.5;

/// Con el retroceso apagado, pausa a partir de la que al reanudar se recarga el directo; por
/// debajo basta saltar al final del búfer.
const LIVE_RESUME_SEEK_MAX_PAUSE: Duration = Duration::from_secs(30);

/// Cómo volver al directo al reanudar con el retroceso apagado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveResume {
    SeekToEnd,
    Reload,
}

/// Con una pausa corta el final del búfer es el directo; si fue larga, no se sabe cuánto duró o
/// el búfer hacia delante se llenó (mpv dejó de leer), hay que recargar.
fn live_resume_action(paused_for: Option<Duration>, forward_bytes: u64) -> LiveResume {
    let short = paused_for.is_some_and(|d| d < LIVE_RESUME_SEEK_MAX_PAUSE);
    if short && forward_bytes < crate::mpv::FORWARD_FULL_BYTES {
        LiveResume::SeekToEnd
    } else {
        LiveResume::Reload
    }
}

/// Espera tras un clic en el vídeo antes de pausar: algo más que el tiempo de doble clic de
/// Windows, para que un doble clic sólo cambie la pantalla completa.
fn click_delay() -> Duration {
    win::double_click_time() + Duration::from_millis(30)
}

impl App {
    // ------------------------------------------------------------ acciones

    /// Ratón sobre el vídeo: clic pausa o reanuda (o enfoca otro directo del mosaico), doble
    /// clic cambia la pantalla completa, clic derecho pausa y la rueda cambia el volumen.
    pub(super) fn video_gesture(&mut self, idx: usize, g: win::VideoMouse, ctx: &egui::Context) {
        use win::VideoMouse;
        match g {
            VideoMouse::Click => self.video_click(idx, ctx),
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

    fn video_click(&mut self, idx: usize, ctx: &egui::Context) {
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
        let had_popup = egui::Popup::is_any_open(ctx);
        egui::Popup::close_all(ctx);
        if had_popup {
            self.last_click = None;
            self.pending_click = None;
            return;
        }
        // Si el primer clic recargó el vídeo (al darle el foco sube de calidad), el
        // segundo ya no llega como doble clic: se reconoce aquí por el tiempo.
        let id = self.tiles.get(idx).map(|t| t.id);
        if let (Some(id), Some((last, at))) = (id, self.last_click)
            && id == last
            && at.elapsed() <= win::double_click_time()
        {
            return self.video_gesture(idx, win::VideoMouse::DoubleClick, ctx);
        }
        self.last_click = id.map(|id| (id, Instant::now()));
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
        let tile_id = t.id;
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
        if let Some(swap) = self.swaps.active_for_tile_mut(tile_id) {
            swap.target_volume = Some(v);
            swap.target_mute = Some(false);
            if let Some(m) = &swap.mpv {
                m.set("volume", v);
            }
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
                if egui::Popup::is_any_open(ctx) {
                    egui::Popup::close_all(ctx);
                } else if self.fullscreen {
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
        let tile_id = t.id;
        let cur_props = t.props();
        match key {
            "space" => {
                let resuming = cur_props.pause;
                if let Some(m) = t.mpv() {
                    m.command(json!(["cycle", "pause"]));
                }
                if let Some(swap) = self.swaps.active_for_tile_mut(tile_id) {
                    let cur = swap.target_pause.unwrap_or(cur_props.pause);
                    swap.target_pause = Some(!cur);
                }
                self.after_pause_toggle(idx, resuming);
            }
            "m" => {
                if let Some(m) = t.mpv() {
                    m.command(json!(["cycle", "mute"]));
                }
                if let Some(swap) = self.swaps.active_for_tile_mut(tile_id) {
                    let cur = swap.target_mute.unwrap_or(cur_props.mute);
                    swap.target_mute = Some(!cur);
                }
            }
            "left" if t.mpv().is_some() => self.seek_relative(idx, -10.0),
            "right" if t.mpv().is_some() => self.seek_relative(idx, 10.0),
            "up" if t.mpv().is_some() => self.change_volume(idx, 5.0),
            "down" if t.mpv().is_some() => self.change_volume(idx, -5.0),
            "c" if t.mpv().is_some() => self.save_clip(idx, None),
            "l" if t.mpv().is_some() => self.go_live(idx),
            _ => {}
        }
    }

    /// Anota cuándo se pausó y, con el retroceso apagado, devuelve al directo al reanudarlo.
    fn after_pause_toggle(&mut self, idx: usize, resuming: bool) {
        let rewind = self.tile_rewind(idx).is_some();
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        if !resuming {
            t.paused_since = Some(Instant::now());
            return;
        }
        let paused_for = t.paused_since.take().map(|at| at.elapsed());
        if rewind || t.status != TileStatus::Playing {
            return;
        }
        match live_resume_action(paused_for, t.props().forward_bytes) {
            LiveResume::SeekToEnd => self.seek_to_live_edge(idx),
            LiveResume::Reload => self.reload_live(idx),
        }
    }

    /// Un directo con el retroceso apagado: ni se recorre ni guarda clips.
    fn without_rewind(&self, idx: usize) -> bool {
        idx < self.tiles.len() && self.tile_rewind(idx).is_none()
    }

    pub fn seek_relative(&mut self, idx: usize, secs: f64) {
        if self.without_rewind(idx) {
            return;
        }
        let Some(t) = self.tiles.get(idx) else { return };
        let p = t.props();
        if let (Some(m), Some(pos)) = (t.mpv(), p.time_pos) {
            let mut target = pos + secs;
            if let Some((s, e)) = p
                .cache
                .filter(|_| matches!(t.source, Some(Source::Live { .. })))
            {
                let min = s + CACHE_START_MARGIN_SECS;
                target = target.clamp(min, (e - CACHE_END_MARGIN_SECS).max(min));
            }
            m.command(json!(["seek", target, "absolute"]));
        }
    }

    pub fn seek_absolute(&mut self, idx: usize, target: f64) {
        if self.without_rewind(idx) {
            return;
        }
        if let Some(m) = self.tiles.get(idx).and_then(|t| t.mpv()) {
            m.command(json!(["seek", target, "absolute"]));
        }
    }

    pub fn go_live(&mut self, idx: usize) {
        // En pausa y sin retroceso, el final del búfer puede no ser ya el directo.
        if self.without_rewind(idx) && self.tiles[idx].props().pause {
            let ctx = self.bridge.ctx.clone();
            return self.player_key(Some(idx), "space", &ctx);
        }
        if let Some(t) = self.tiles.get_mut(idx) {
            t.paused_since = None;
        }
        self.seek_to_live_edge(idx);
    }

    /// Salta al final del búfer y quita la pausa.
    fn seek_to_live_edge(&mut self, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        if let (Some(m), Some((start, end))) = (t.mpv(), t.props().cache) {
            m.command(json!([
                "seek",
                (end - GO_LIVE_MARGIN_SECS).max(start),
                "absolute"
            ]));
            m.set("pause", false);
        }
    }

    /// Guarda un clip local desde la caché: los últimos N segundos, o alrededor de `around`.
    pub fn save_clip(&mut self, idx: usize, around: Option<f64>) {
        if self.without_rewind(idx) {
            self.notice(crate::config::REWIND_OFF_HINT);
            return;
        }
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
        let tile_id = t.id;
        let host = t.host;
        let r = super::mosaic::pixel_rect(rect, ppp);
        if t.hidden || t.last_rect != Some(r) {
            win::place(host, r);
            t.last_rect = Some(r);
            t.hidden = false;
        }
        t.placed = true;
        if let Some(swap) = self.swaps.active_for_tile_mut(tile_id)
            && swap.host != 0
            && (swap.host_hidden || swap.host_rect != Some(r))
        {
            win::place_behind(swap.host, host, r);
            swap.host_rect = Some(r);
            swap.host_hidden = false;
        }
    }

    pub(super) fn end_placement(&mut self) {
        for t in &mut self.tiles {
            if !t.placed && !t.hidden {
                win::hide(t.host);
                t.hidden = true;
                if let Some(swap) = self.swaps.active_for_tile_mut(t.id)
                    && swap.host != 0
                    && !swap.host_hidden
                {
                    win::hide(swap.host);
                    swap.host_hidden = true;
                }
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
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use eframe::egui;

    use super::{LIVE_RESUME_SEEK_MAX_PAUSE, LiveResume, live_resume_action};

    use crate::app::chat_pause::test_support::test_app;
    use crate::app::tile::Source;
    use crate::app::tile::tests::new_for_test as test_live_tile;
    use crate::win::VideoMouse;

    #[test]
    fn live_resume_seeks_on_short_pauses_and_reloads_on_long_ones_or_a_full_buffer() {
        let full = crate::mpv::FORWARD_FULL_BYTES;
        let just_under = LIVE_RESUME_SEEK_MAX_PAUSE - Duration::from_millis(1);
        assert_eq!(LIVE_RESUME_SEEK_MAX_PAUSE, Duration::from_secs(30));
        assert_eq!(
            live_resume_action(Some(just_under), full - 1),
            LiveResume::SeekToEnd
        );
        assert_eq!(
            live_resume_action(Some(LIVE_RESUME_SEEK_MAX_PAUSE), 0),
            LiveResume::Reload
        );
        // Búfer hacia delante lleno: mpv dejó de leer aunque la pausa fuera corta.
        assert_eq!(
            live_resume_action(Some(Duration::from_secs(1)), full),
            LiveResume::Reload
        );
        // Sin saber desde cuándo estaba en pausa, mejor recargar.
        assert_eq!(live_resume_action(None, 0), LiveResume::Reload);
    }

    #[test]
    fn pausing_remembers_when_and_resuming_forgets_it() {
        let mut app = test_app();
        let ctx = app.bridge.ctx.clone();
        app.cfg.rewind_enabled = true;
        app.tiles.push(test_live_tile(1, "ibai"));

        app.player_key(Some(0), "space", &ctx);
        assert!(app.tiles[0].paused_since.is_some());

        app.tiles[0].props.lock().expect("props").pause = true;
        app.player_key(Some(0), "space", &ctx);
        assert!(app.tiles[0].paused_since.is_none());
    }

    #[test]
    fn rewind_off_gives_no_disk_cache_and_no_clips() {
        let mut app = test_app();
        app.tiles.push(test_live_tile(1, "ibai"));
        assert!(!app.cfg.rewind_enabled);
        assert!(!app.tile_wants_disk_cache(0));
        app.save_clip(0, None);
        assert!(
            app.notices
                .iter()
                .any(|(_, text)| text == crate::config::REWIND_OFF_HINT),
            "guardar un clip sin retroceso avisa de cómo activarlo"
        );
        app.cfg.rewind_enabled = true;
        assert!(app.tile_wants_disk_cache(0));
    }

    #[test]
    fn rewind_off_leaves_videos_and_clips_as_they_were() {
        let sources = [
            Source::Vod {
                id: "123".into(),
                login: "ibai".into(),
                title: "VOD".into(),
            },
            Source::Clip {
                url: "https://clips.twitch.tv/Ejemplo".into(),
                login: "ibai".into(),
                title: "Jugada".into(),
            },
        ];
        for source in sources {
            let mut app = test_app();
            let mut tile = test_live_tile(1, "ibai");
            tile.source = Some(source);
            app.tiles.push(tile);
            assert!(!app.cfg.rewind_enabled);
            assert_eq!(app.tile_rewind(0), Some(app.cfg.rewind_minutes));
            assert!(app.tile_wants_disk_cache(0), "conservan la caché en disco");
            app.save_clip(0, None);
            assert!(
                !app.notices
                    .iter()
                    .any(|(_, text)| text == crate::config::REWIND_OFF_HINT),
                "la tecla C sigue guardando clips"
            );
        }
    }

    #[test]
    fn clicking_video_with_open_menu_closes_menu_without_toggling_pause() {
        let mut app = test_app();
        let ctx = app.bridge.ctx.clone();
        app.tiles.push(test_live_tile(1, "ibai"));
        let popup_id = egui::Id::unique(("menu_calidad", 0usize));
        egui::Popup::open_id(&ctx, popup_id);
        assert!(egui::Popup::is_any_open(&ctx));

        app.video_gesture(0, VideoMouse::Click, &ctx);

        assert!(
            !egui::Popup::is_any_open(&ctx),
            "el clic debe cerrar el menú"
        );
        assert!(
            app.pending_click.is_none(),
            "con el menú abierto, el clic sobre el vídeo no debe programar pausa/reanudación"
        );
    }
}
