//! Ahorro de energía: sin vídeo cuando la ventana está minimizada (el audio sigue) y calidad
//! limitada a 720p mientras el equipo va con batería.

use std::time::{Duration, Instant};

use eframe::egui;

use super::App;
use super::tile::Source;
use crate::streamlink::quality_rank;

/// Cada cuánto se mira si el equipo está enchufado.
const POWER_CHECK: Duration = Duration::from_secs(20);
/// Calidad máxima con batería.
pub const BATTERY_MAX_QUALITY: &str = "720p60";

#[derive(Default)]
pub struct PowerState {
    /// El vídeo está apagado ahora mismo por ahorro.
    video_off: bool,
    /// Directo que se veía solo en grande la última vez (los demás, sin imagen).
    solo: Option<u64>,
    video_off_tiles: usize,
    last_power_check: Option<Instant>,
    pub on_battery: bool,
}

impl PowerState {
    /// Decide si un reproductor recién creado o relanzado debe arrancar con el vídeo activo.
    pub(super) fn tile_should_enable_video(
        &self,
        audio_only_when_minimized: bool,
        tile_id: u64,
    ) -> bool {
        let video_off = audio_only_when_minimized && self.video_off;
        tile_video_enabled(video_off, self.solo, tile_id)
    }
}

/// `true` cuando el vídeo debe apagarse por ahorro: sólo con la ventana minimizada y la opción
/// activada.
fn video_should_be_off(audio_only_when_minimized: bool, minimized: bool) -> bool {
    audio_only_when_minimized && minimized
}

/// Decide si el reproductor `tile_id` debe tener vídeo activo según ahorro al minimizar y modo solo.
pub(super) fn tile_video_enabled(video_off: bool, solo_id: Option<u64>, tile_id: u64) -> bool {
    let hidden_by_solo = solo_id.is_some_and(|id| id != tile_id);
    !(video_off || hidden_by_solo)
}

/// Calidad a usar con batería en lugar de `wanted`, si hay que bajarla.
pub fn battery_cap(wanted: &str) -> Option<String> {
    let w = wanted.trim();
    if w.is_empty() || w == "best" {
        return Some(BATTERY_MAX_QUALITY.into());
    }
    let rank = quality_rank(w);
    // «audio_only», «worst» y nombres desconocidos se dejan como están.
    (rank.0 > 0 && rank > quality_rank(BATTERY_MAX_QUALITY)).then(|| BATTERY_MAX_QUALITY.into())
}

impl App {
    pub(super) fn power_tick(&mut self, ctx: &egui::Context) {
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let want_off = video_should_be_off(self.cfg.audio_only_when_minimized, minimized);
        // Viendo uno solo en grande, los demás del mosaico no necesitan imagen.
        let solo = self.solo_idx().map(|i| self.tiles[i].id);
        let p = &mut self.power;
        let tiles_changed = p.video_off_tiles != self.tiles.len();
        let mut swap_video = Vec::new();
        if want_off != p.video_off
            || solo != p.solo
            || ((want_off || solo.is_some()) && tiles_changed)
        {
            for t in &self.tiles {
                let on = tile_video_enabled(want_off, solo, t.id);
                t.set_video_enabled(on);
                swap_video.push((t.id, on));
            }
            p.video_off = want_off;
            p.solo = solo;
        }
        p.video_off_tiles = self.tiles.len();
        // También el reproductor nuevo de un cambio en curso; si con eso ya está listo, conmuta.
        for (tile_id, on) in swap_video {
            self.set_swap_video_enabled(tile_id, on);
        }
        self.battery_tick();
    }

    fn battery_tick(&mut self) {
        // Con la ventana cerrada a la bandeja no se recarga nada (los demás están detenidos).
        if self.hidden {
            return;
        }
        let due = self
            .power
            .last_power_check
            .is_none_or(|t| t.elapsed() >= POWER_CHECK);
        if !due {
            return;
        }
        self.power.last_power_check = Some(Instant::now());
        let on_battery = self.cfg.battery_saver && crate::desktop::on_battery() == Some(true);
        if on_battery == self.power.on_battery {
            return;
        }
        self.power.on_battery = on_battery;
        let mut changed = false;
        for idx in 0..self.tiles.len() {
            changed |= if on_battery {
                self.cap_tile(idx)
            } else {
                self.restore_tile(idx)
            };
        }
        if changed {
            self.notice(if on_battery {
                "Con batería: calidad limitada a 720p para ahorrar."
            } else {
                "Equipo enchufado: calidad restaurada."
            });
        }
    }

    fn cap_tile(&mut self, idx: usize) -> bool {
        let t = &self.tiles[idx];
        if !matches!(t.source, Some(Source::Live { .. } | Source::Vod { .. })) {
            return false;
        }
        // Con un cambio pendiente, la calidad actual es la suya (la que suena es la vieja).
        let prev = self
            .pending_swap_quality(t.id)
            .unwrap_or_else(|| t.quality.clone());
        let Some(lower) = battery_cap(&prev) else {
            return false;
        };
        let snap = super::player_swap::TileSwapSnapshot::of(t);
        self.tiles[idx].battery_prev = Some(prev.clone());
        self.restart_with_quality_snapshot(idx, &lower, snap, Some(Some(prev)));
        true
    }

    fn restore_tile(&mut self, idx: usize) -> bool {
        let snap = super::player_swap::TileSwapSnapshot::of(&self.tiles[idx]);
        let Some(prev) = self.tiles[idx].battery_prev.take() else {
            return false;
        };
        self.restart_with_quality_snapshot(idx, &prev, snap, Some(None));
        true
    }

    /// Calidad efectiva teniendo en cuenta si el equipo funciona con batería.
    pub(super) fn effective_quality_for_battery(&self, quality: &str) -> String {
        self.power
            .on_battery
            .then(|| battery_cap(quality))
            .flatten()
            .unwrap_or_else(|| quality.to_string())
    }

    /// Arranca una fuente con la calidad preferida, limitada si se va con batería.
    pub(super) fn start_capped(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        start: Option<f64>,
    ) {
        self.start_capped_inner(idx, source, quality, start, false);
    }

    /// Como `start_capped`, permitiendo omitir `probe --json` al cambiar de calidad del mismo canal.
    pub(super) fn start_capped_inner(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        start: Option<f64>,
        keep_probe: bool,
    ) {
        let lower = self
            .power
            .on_battery
            .then(|| battery_cap(&quality))
            .flatten();
        match lower {
            Some(q) => {
                self.start_source_inner(idx, source, q, start, keep_probe);
                self.tiles[idx].battery_prev = Some(quality);
            }
            None => {
                self.start_source_inner(idx, source, quality, start, keep_probe);
                self.tiles[idx].battery_prev = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_caps_only_qualities_above_720p60() {
        assert_eq!(battery_cap("best").as_deref(), Some("720p60"));
        assert_eq!(battery_cap("").as_deref(), Some("720p60"));
        assert_eq!(battery_cap("1080p60").as_deref(), Some("720p60"));
        assert_eq!(battery_cap("936p60").as_deref(), Some("720p60"));
        for keep in [
            "720p60",
            "720p30",
            "720p",
            "480p",
            "160p",
            "audio_only",
            "worst",
        ] {
            assert_eq!(battery_cap(keep), None, "{keep}");
        }
    }

    #[test]
    fn video_off_requires_minimized_window_with_option_enabled() {
        for (audio_only_when_minimized, minimized, want) in [
            (true, true, true),
            (false, true, false),
            (true, false, false),
            (false, false, false),
        ] {
            assert_eq!(
                video_should_be_off(audio_only_when_minimized, minimized),
                want,
                "audio_only_when_minimized={audio_only_when_minimized}, minimized={minimized}"
            );
        }
    }

    #[test]
    fn new_or_relaunched_tile_respects_minimized_video_off_and_solo_state() {
        /// Identificador del reproductor visible en modo solo.
        const SOLO_TILE_ID: u64 = 1;
        /// Identificador de otro reproductor oculto mientras hay un solo activo.
        const OTHER_TILE_ID: u64 = 2;

        let mut power = PowerState {
            video_off: true,
            solo: None,
            ..Default::default()
        };
        assert!(
            !power.tile_should_enable_video(true, SOLO_TILE_ID),
            "al minimizar con ahorro activo un mpv nuevo o relanzado debe arrancar sin vídeo"
        );
        assert!(
            power.tile_should_enable_video(false, SOLO_TILE_ID),
            "si se desactivó el ahorro al minimizar debe arrancar con vídeo"
        );

        power.video_off = false;
        assert!(
            power.tile_should_enable_video(true, SOLO_TILE_ID),
            "con la ventana restaurada el vídeo debe arrancar activo"
        );

        power.solo = Some(SOLO_TILE_ID);
        assert!(power.tile_should_enable_video(true, SOLO_TILE_ID));
        assert!(
            !power.tile_should_enable_video(true, OTHER_TILE_ID),
            "un reproductor oculto por modo solo debe arrancar sin vídeo"
        );
    }
}
