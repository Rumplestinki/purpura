//! Ahorro de energía: sin vídeo cuando nadie lo ve (ventana minimizada o tapada por otras
//! aplicaciones; el audio sigue) y calidad limitada a 720p mientras el equipo va con batería.

use std::time::{Duration, Instant};

use eframe::egui;

use super::App;
use super::player::Source;
use crate::streamlink::quality_rank;

/// Cada cuánto se mira si otra ventana tapa el vídeo.
const COVER_CHECK: Duration = Duration::from_secs(2);
/// Tiempo tapado antes de apagar el vídeo (para no parpadear al cambiar de ventana).
const COVER_GRACE: Duration = Duration::from_secs(3);
/// Cada cuánto se mira si el equipo está enchufado.
const POWER_CHECK: Duration = Duration::from_secs(20);
/// Calidad máxima con batería.
pub const BATTERY_MAX_QUALITY: &str = "720p60";

#[derive(Default)]
pub struct PowerState {
    last_cover_check: Option<Instant>,
    covered_since: Option<Instant>,
    /// El vídeo está apagado ahora mismo por ahorro.
    video_off: bool,
    /// Directo que se veía solo en grande la última vez (los demás, sin imagen).
    solo: Option<u64>,
    video_off_tiles: usize,
    last_power_check: Option<Instant>,
    pub on_battery: bool,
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
        let covered = self.cover_tick(minimized);
        let want_off = self.cfg.audio_only_when_minimized && (minimized || covered);
        // Viendo uno solo en grande, los demás del mosaico no necesitan imagen.
        let solo = self.solo_idx().map(|i| self.tiles[i].id);
        let p = &mut self.power;
        let tiles_changed = p.video_off_tiles != self.tiles.len();
        if want_off != p.video_off
            || solo != p.solo
            || ((want_off || solo.is_some()) && tiles_changed)
        {
            for t in &self.tiles {
                let hidden = solo.is_some_and(|id| id != t.id);
                t.set_video_enabled(!(want_off || hidden));
            }
            p.video_off = want_off;
            p.solo = solo;
        }
        p.video_off_tiles = self.tiles.len();
        self.battery_tick();
    }

    /// `true` cuando el vídeo lleva un rato tapado del todo por otras ventanas.
    fn cover_tick(&mut self, minimized: bool) -> bool {
        if self.tiles.is_empty() || minimized || self.hidden {
            self.power.covered_since = None;
            return false;
        }
        let due = self
            .power
            .last_cover_check
            .is_none_or(|t| t.elapsed() >= COVER_CHECK);
        if due {
            self.power.last_cover_check = Some(Instant::now());
            let covered = self
                .tiles
                .iter()
                .all(|t| crate::desktop::video_covered(t.host()));
            self.power.covered_since = match (covered, self.power.covered_since) {
                (true, Some(since)) => Some(since),
                (true, None) => Some(Instant::now()),
                (false, _) => None,
            };
        }
        self.power
            .covered_since
            .is_some_and(|since| since.elapsed() >= COVER_GRACE)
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
        let Some(lower) = battery_cap(&t.quality) else {
            return false;
        };
        let prev = t.quality.clone();
        self.restart_with_quality(idx, &lower);
        self.tiles[idx].battery_prev = Some(prev);
        true
    }

    fn restore_tile(&mut self, idx: usize) -> bool {
        let Some(prev) = self.tiles[idx].battery_prev.take() else {
            return false;
        };
        self.restart_with_quality(idx, &prev);
        true
    }

    /// Arranca una fuente con la calidad preferida, limitada si se va con batería.
    pub(super) fn start_capped(
        &mut self,
        idx: usize,
        source: Source,
        quality: String,
        start: Option<f64>,
    ) {
        let lower = self
            .power
            .on_battery
            .then(|| battery_cap(&quality))
            .flatten();
        match lower {
            Some(q) => {
                self.start_source(idx, source, q, start);
                self.tiles[idx].battery_prev = Some(quality);
            }
            None => {
                self.start_source(idx, source, quality, start);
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
}
