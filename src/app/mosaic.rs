//! Mosaico: varios directos a la vez.
//!
//! - Calidad automática según el ancho físico de cada recuadro (`>= 800 px` preferida,
//!   `< 720 px` secundaria, histéresis en `[720, 799] px`) y calidad manual por recuadro.
//! - Sonido de más de un directo a la vez (🔊 en la cabecera de cada uno).
//! - Ver uno solo en grande (▢) y volver al mosaico (⊞ o Esc); los demás siguen sin imagen.
//! - Hasta 6 directos, repartidos en filas según la forma de la ventana, o con el principal
//!   grande arriba y los demás en una fila debajo.
//! - Recorte de las ventanas de vídeo bajo los menús y avisos de egui que caen encima (si no,
//!   la ventana nativa de mpv los taparía).

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Sense};

use super::tile::{Source, TileStatus};
use super::{App, Page, controls, modes, style, widgets};
use crate::helix;
use crate::win::{PixelRect, VideoMouse};

/// Píxeles de sombra alrededor de un menú: también se recortan.
const POPUP_SHADOW: f32 = 6.0;
/// Alto de la cabecera de cada directo del mosaico.
const HEADER_H: f32 = 30.0;
/// Media separación entre los directos del mosaico.
const TILE_GAP: f32 = 3.0;
/// Marco alrededor del vídeo, donde se ve el borde del directo con el foco.
const FRAME: f32 = 2.0;
/// Por debajo de este ancho la cabecera deja sólo lo esencial.
const NARROW_HEADER: f32 = 340.0;
/// Por debajo de este ancho tampoco cabe la calidad.
const TINY_HEADER: f32 = 240.0;
/// Alto máximo de la fila de los pequeños con el principal grande (fracción del área).
const STRIP_MAX: f32 = 0.36;
/// Relación de aspecto del vídeo de Twitch.
const VIDEO_ASPECT: f32 = 16.0 / 9.0;
/// Lo que la tarjeta añade al vídeo: separación, marco y cabecera.
const CARD_PAD: egui::Vec2 =
    egui::vec2(2.0 * (TILE_GAP + FRAME), 2.0 * TILE_GAP + HEADER_H + FRAME);
/// Tamaño de los botones de icono de la cabecera.
const ICON_BTN: egui::Vec2 = egui::vec2(26.0, 24.0);
/// Calidades que se ofrecen para «los demás» del mosaico (son ventanas pequeñas).
pub(super) const SECONDARY_CHOICES: [&str; 5] = ["160p", "360p", "480p", "720p30", "720p60"];

/// Divide el área de vídeo en celdas, una por directo (con su cabecera). Cada tarjeta se
/// ajusta a su vídeo 16:9 y el conjunto queda centrado.
pub fn tile_cells(area: egui::Rect, n: usize) -> Vec<egui::Rect> {
    if n <= 1 {
        return (0..n).map(|_| area).collect();
    }
    let rows = row_split(area.size(), n);
    let mut y = area.top()
        + (area.height()
            - rows
                .iter()
                .map(|&k| video_size(area.size(), rows.len(), k).y + CARD_PAD.y)
                .sum::<f32>())
            / 2.0;
    let mut cells = Vec::with_capacity(n);
    for &k in &rows {
        let card = video_size(area.size(), rows.len(), k) + CARD_PAD;
        let x0 = area.left() + (area.width() - card.x * k as f32) / 2.0;
        cells.extend(
            (0..k).map(|j| egui::Rect::from_min_size(egui::pos2(x0 + j as f32 * card.x, y), card)),
        );
        y += card.y;
    }
    cells
}

/// Celdas con el principal (el primero) grande arriba y los demás en una fila debajo, todo
/// centrado. La fila de abajo ocupa como mucho `STRIP_MAX` del alto.
pub fn featured_cells(area: egui::Rect, n: usize) -> Vec<egui::Rect> {
    if n <= 1 {
        return tile_cells(area, n);
    }
    let k = n - 1;
    let size = area.size();
    let small_h = ((size.x / k as f32 - CARD_PAD.x) / VIDEO_ASPECT)
        .min(size.y * STRIP_MAX - CARD_PAD.y)
        .max(0.0);
    let small = egui::vec2(small_h * VIDEO_ASPECT, small_h) + CARD_PAD;
    let main_h = (size.y - small.y - CARD_PAD.y).max(0.0);
    let main_w = (size.x - CARD_PAD.x).min(main_h * VIDEO_ASPECT).max(0.0);
    let main = egui::vec2(main_w, main_w / VIDEO_ASPECT) + CARD_PAD;
    let top = area.top() + (size.y - main.y - small.y) / 2.0;
    let x0 = area.left() + (size.x - small.x * k as f32) / 2.0;
    std::iter::once(egui::Rect::from_min_size(
        egui::pos2(area.center().x - main.x / 2.0, top),
        main,
    ))
    .chain((0..k).map(|j| {
        egui::Rect::from_min_size(egui::pos2(x0 + j as f32 * small.x, top + main.y), small)
    }))
    .collect()
}

/// Cuántos directos van en cada fila: el reparto en que los vídeos se ven más grandes (suma
/// de sus anchos, que premia que no queden unos diminutos) según la forma del área. Entre
/// repartos casi iguales: menos filas, filas parejas y el principal en la fila con menos.
pub fn row_split(area: egui::Vec2, n: usize) -> Vec<usize> {
    if n <= 1 {
        return vec![n];
    }
    let scored: Vec<(f32, Vec<usize>)> = (0..1u32 << (n - 1))
        .map(|cuts| {
            let rows = split_rows(n, cuts);
            let score = rows
                .iter()
                .map(|&k| k as f32 * video_size(area, rows.len(), k).x)
                .sum();
            (score, rows)
        })
        .collect();
    let best = scored.iter().map(|(s, _)| *s).fold(0.0, f32::max);
    scored
        .into_iter()
        .filter(|(s, _)| *s >= best * 0.97)
        .map(|(_, rows)| rows)
        .min_by_key(|rows| {
            let spread = rows.iter().max().unwrap_or(&0) - rows.iter().min().unwrap_or(&0);
            (rows.len(), spread, rows[0])
        })
        .unwrap_or_else(|| vec![n])
}

/// Reparte `n` directos en filas: cada bit de `cuts` marca un salto de fila tras ese directo.
fn split_rows(n: usize, cuts: u32) -> Vec<usize> {
    let mut rows = Vec::new();
    let mut count = 0;
    for i in 0..n {
        count += 1;
        if i + 1 < n && cuts & (1 << i) != 0 {
            rows.push(count);
            count = 0;
        }
    }
    rows.push(count);
    rows
}

/// Vídeo 16:9 más grande que cabe en cada directo de una fila de `per_row`, con `rows` filas.
fn video_size(area: egui::Vec2, rows: usize, per_row: usize) -> egui::Vec2 {
    let slot = egui::vec2(area.x / per_row as f32, area.y / rows as f32) - CARD_PAD;
    let w = slot.x.min(slot.y * VIDEO_ASPECT).max(0.0);
    egui::vec2(w, w / VIDEO_ASPECT)
}

/// Partes de la celda de un directo del mosaico: tarjeta, cabecera y vídeo. El vídeo deja un
/// marco libre a los lados y abajo para que se vea el borde de la tarjeta.
pub fn tile_parts(cell: egui::Rect) -> (egui::Rect, egui::Rect, egui::Rect) {
    let card = cell.shrink(TILE_GAP);
    let header =
        egui::Rect::from_min_max(card.min, egui::pos2(card.right(), card.top() + HEADER_H));
    let video = egui::Rect::from_min_max(
        egui::pos2(card.left() + FRAME, header.bottom()),
        egui::pos2(card.right() - FRAME, card.bottom() - FRAME),
    );
    (card, header, video)
}

pub(super) fn pixel_rect(rect: egui::Rect, ppp: f32) -> PixelRect {
    PixelRect {
        x: (rect.min.x * ppp).round() as i32,
        y: (rect.min.y * ppp).round() as i32,
        w: (rect.width() * ppp).round() as i32,
        h: (rect.height() * ppp).round() as i32,
    }
}

/// Ancho físico mínimo (px) para usar la calidad preferida automáticamente.
pub(super) const HIGH_QUALITY_MIN_PX: i32 = 800;
/// Ancho físico por debajo del cual (px) se usa la calidad secundaria automáticamente.
pub(super) const LOW_QUALITY_MAX_EXCLUSIVE_PX: i32 = 720;
/// Espera desde el último cambio de tamaño o distribución antes de reevaluar calidades.
pub(super) const SIZE_EVAL_DEBOUNCE: Duration = Duration::from_secs(1);

/// Calidad objetivo para un recuadro según su ancho físico real (`video_px_w`), su selección
/// manual y las preferencias (`preferred`, `secondary`). `None` significa mantener la calidad
/// actual (sin recarga). El modo escucha (`audio_only`) nunca se fuerza por tamaño.
pub(super) fn size_quality(
    current: &str,
    video_px_w: i32,
    preferred: &str,
    secondary: &str,
    manual: Option<&str>,
) -> Option<String> {
    if current == modes::AUDIO_ONLY {
        return None;
    }
    if let Some(m) = manual {
        return (current != m).then(|| m.to_string());
    }
    let want = if video_px_w >= HIGH_QUALITY_MIN_PX {
        preferred
    } else if video_px_w < LOW_QUALITY_MAX_EXCLUSIVE_PX {
        secondary
    } else {
        return None;
    };
    (current != want).then(|| want.to_string())
}

/// Estima el ancho físico en píxeles del vídeo del recuadro `idx` en un mosaico de `n`
/// directos usando el último área de `draw_tiles` y su `pixels_per_point`.
pub(super) fn estimated_tile_video_px_w(
    idx: usize,
    n: usize,
    featured: bool,
    last_area: Option<(egui::Rect, f32)>,
) -> Option<i32> {
    if n < 2 || idx >= n {
        return None;
    }
    let (area, ppp) = last_area?;
    if !ppp.is_finite() || ppp <= 0.0 || area.width() <= 0.0 || area.height() <= 0.0 {
        return None;
    }
    let cells = if featured {
        featured_cells(area, n)
    } else {
        tile_cells(area, n)
    };
    let cell = cells.get(idx).copied()?;
    let (_, _, video) = tile_parts(cell);
    Some(pixel_rect(video, ppp).w)
}

/// Calidad inicial para un recuadro que aún no tiene ancho medido (`video_px_w == None`).
///
/// Con un solo directo (`n <= 1`) devuelve `preferred`. En mosaico (`n >= 2`), si existe el
/// último área de `draw_tiles` y su `ppp`, estima la celda correspondiente y aplica el umbral
/// por tamaño sin histéresis (`>= 800` px físicos → `preferred`; `< 800` → `secondary`). Si
/// todavía no hay área guardada, mantiene el respaldo clásico (`featured && idx == 0`).
pub(super) fn initial_tile_quality(
    idx: usize,
    n: usize,
    featured: bool,
    last_area: Option<(egui::Rect, f32)>,
    preferred: &str,
    secondary: &str,
) -> String {
    if n <= 1 {
        return preferred.to_string();
    }
    if let Some(px_w) = estimated_tile_video_px_w(idx, n, featured, last_area) {
        return if px_w >= HIGH_QUALITY_MIN_PX {
            preferred.to_string()
        } else {
            secondary.to_string()
        };
    }
    if featured && idx == 0 {
        preferred.to_string()
    } else {
        secondary.to_string()
    }
}

/// Resultado de comprobar el temporizador de evaluación de calidad por tamaño.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SizeEvalTick {
    Idle,
    Wait(Duration),
    Evaluate,
}

/// Temporizador con histéresis temporal (debounce de 1 s) para evaluar calidades tras cambios
/// de tamaño o distribución sin provocar recargas mientras se arrastra la ventana.
#[derive(Debug, Default)]
pub(super) struct SizeEvalDebounce {
    last_snapshot: Vec<(u64, i32)>,
    pending_since: Option<Instant>,
    last_featured: bool,
    last_solo: Option<u64>,
}

impl SizeEvalDebounce {
    pub(super) fn clear(&mut self) {
        self.last_snapshot.clear();
        self.pending_since = None;
        self.last_featured = false;
        self.last_solo = None;
    }

    pub(super) fn observe_and_poll(
        &mut self,
        mut snapshot: Vec<(u64, i32)>,
        featured: bool,
        solo: Option<u64>,
        now: Instant,
    ) -> SizeEvalTick {
        snapshot.sort_unstable_by_key(|(id, _)| *id);
        if snapshot != self.last_snapshot
            || featured != self.last_featured
            || solo != self.last_solo
        {
            self.last_snapshot = snapshot;
            self.last_featured = featured;
            self.last_solo = solo;
            self.pending_since = Some(now);
            return SizeEvalTick::Wait(SIZE_EVAL_DEBOUNCE);
        }
        let Some(since) = self.pending_since else {
            return SizeEvalTick::Idle;
        };
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= SIZE_EVAL_DEBOUNCE {
            self.pending_since = None;
            SizeEvalTick::Evaluate
        } else {
            SizeEvalTick::Wait(SIZE_EVAL_DEBOUNCE - elapsed)
        }
    }
}

/// Qué se pulsó en la cabecera o el estado de un reproductor del mosaico.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TileAction {
    Focus,
    Close,
    Solo,
    BackToMosaic,
    ToggleAudio,
    Retry,
    Channel,
    /// Principal grande arriba (en un pequeño: pasarlo a principal; en el principal: activar o
    /// quitar ese modo).
    Feature,
    /// Volver a calidad automática por tamaño en este recuadro.
    AutoQuality,
    /// Fijar calidad manual concreta para este recuadro.
    ManualQuality(String),
    /// Nueva calidad para los demás del mosaico.
    SecondaryQuality(&'static str),
}

impl App {
    /// Reproductor que se ve solo, en grande (si sigue habiendo mosaico).
    pub(super) fn solo_idx(&self) -> Option<usize> {
        let id = self.solo?;
        if self.tiles.len() < 2 {
            return None;
        }
        self.tiles.iter().position(|t| t.id == id)
    }

    /// Ver un directo del mosaico solo y en grande: pasa a principal (sube su calidad y se
    /// queda con el sonido y el chat); los demás siguen, sin imagen.
    pub(super) fn show_only(&mut self, idx: usize) {
        if idx >= self.tiles.len() {
            return;
        }
        if idx == 0 {
            self.focus_tile(0);
        } else {
            self.make_main(idx);
        }
        self.solo = Some(self.tiles[0].id);
        self.size_debounce.clear();
        self.requality_for_size(0);
    }

    pub(super) fn back_to_mosaic(&mut self) {
        self.solo = None;
    }

    /// ¿Se oye este reproductor? El enfocado siempre; los demás si se les dio sonido.
    pub(super) fn audible(&self, idx: usize) -> bool {
        idx == self.focused || self.tiles.get(idx).is_some_and(|t| t.extra_audio)
    }

    /// Escuchar también (o dejar de escuchar) un directo que no es el principal.
    pub(super) fn toggle_extra_audio(&mut self, idx: usize) {
        if idx == self.focused {
            return;
        }
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        t.extra_audio = !t.extra_audio;
        let muted = !t.extra_audio;
        let tile_id = t.id;
        t.set_muted(muted);
        self.swaps.set_tile_target_mute(tile_id, muted);
    }

    /// Calidad que corresponde al recuadro `idx` según su selección manual o su ancho físico.
    /// Se mantiene la firma para compatibilidad con `park.rs`.
    pub(super) fn role_quality_of(&self, idx: usize) -> String {
        let Some(t) = self.tiles.get(idx) else {
            return self.cfg.preferred_quality.clone();
        };
        if let Some(manual) = &t.manual_quality {
            return manual.clone();
        }
        if self.tiles.len() <= 1 || self.solo_idx() == Some(idx) {
            return self.cfg.preferred_quality.clone();
        }
        if let Some(px_w) = t.video_px_w {
            if px_w >= HIGH_QUALITY_MIN_PX {
                return self.cfg.preferred_quality.clone();
            }
            if px_w < LOW_QUALITY_MAX_EXCLUSIVE_PX {
                return self.cfg.secondary_quality.clone();
            }
            let prev = t.battery_prev.as_deref().unwrap_or(&t.quality);
            if prev != modes::AUDIO_ONLY && !prev.is_empty() {
                return prev.to_string();
            }
            if let Some(lp) = &t.listen_prev
                && lp != modes::AUDIO_ONLY
            {
                return lp.clone();
            }
        }
        initial_tile_quality(
            idx,
            self.tiles.len(),
            self.cfg.mosaic_featured,
            self.last_tiles_area,
            &self.cfg.preferred_quality,
            &self.cfg.secondary_quality,
        )
    }

    /// Reevalúa la calidad de todos los recuadros visibles según su tamaño (alias de compatibilidad).
    pub(super) fn apply_roles(&mut self) {
        self.apply_size_qualities();
    }

    /// Reevalúa la calidad de todos los recuadros visibles según su ancho físico real y la regla
    /// con histéresis (`>= 800` preferida, `< 720` secundaria).
    pub(super) fn apply_size_qualities(&mut self) {
        let mut reloads = 0usize;
        for idx in 0..self.tiles.len() {
            if self.requality_for_size(idx) {
                reloads += 1;
            }
        }
        log::info!("evaluación de calidad por tamaño completada ({reloads} recargas)");
    }

    pub(super) fn requality_for_size(&mut self, idx: usize) -> bool {
        let Some(t) = self.tiles.get(idx) else {
            return false;
        };
        let snap = super::player_swap::TileSwapSnapshot::of(t);
        self.requality_for_size_with_snapshot(idx, snap)
    }

    pub(super) fn requality_for_size_with_snapshot(
        &mut self,
        idx: usize,
        snap: super::player_swap::TileSwapSnapshot,
    ) -> bool {
        let Some(t) = self.tiles.get(idx) else {
            return false;
        };
        let Some(source @ Source::Live { .. }) = t.source.clone() else {
            return false;
        };
        // Con un cambio pendiente, la calidad actual es la suya (la que suena es la vieja).
        let playing = self
            .pending_swap_quality(t.id)
            .unwrap_or_else(|| t.quality.clone());
        let current = t.battery_prev.clone().unwrap_or_else(|| playing.clone());
        let Some((want, px_w)) = self.size_target(idx, &current, &playing) else {
            return false;
        };
        let effective = self.effective_quality_for_battery(&want);
        if effective == playing {
            if let Some(t_mut) = self.tiles.get_mut(idx) {
                t_mut.battery_prev = (effective != want).then_some(want);
            }
            return false;
        }
        let login = t.label();
        let keep_probe = !t.qualities.is_empty();
        if let Some(px_w) = px_w {
            log::info!("calidad por tamaño para {login} ({px_w} px): {playing} -> {want}");
        } else {
            log::info!("calidad para {login} (directo único): {playing} -> {want}");
        }
        self.apply_quality_change(super::player_swap::QualityChangeArgs {
            idx,
            source,
            quality: want,
            start: None,
            keep_probe,
            snap,
            battery_prev_override: None,
        });
        true
    }

    /// Calidad que le toca al recuadro `idx` por tamaño (o, a pantalla única, la manual o la
    /// preferida) y el ancho en píxeles que la decide; `None` si no hay que cambiar nada.
    fn size_target(
        &self,
        idx: usize,
        current: &str,
        playing: &str,
    ) -> Option<(String, Option<i32>)> {
        let t = self.tiles.get(idx)?;
        if self.tiles.len() <= 1 || self.solo_idx() == Some(idx) {
            if current == modes::AUDIO_ONLY || playing == modes::AUDIO_ONLY {
                return None;
            }
            let target = t
                .manual_quality
                .as_deref()
                .unwrap_or(&self.cfg.preferred_quality);
            return (current != target).then(|| (target.to_string(), None));
        }
        let px_w = t.video_px_w?;
        let want = size_quality(
            current,
            px_w,
            &self.cfg.preferred_quality,
            &self.cfg.secondary_quality,
            t.manual_quality.as_deref(),
        )?;
        Some((want, Some(px_w)))
    }

    /// Fija una calidad manual concreta en el recuadro `idx`. Si con batería ya suena el tope,
    /// la deja anotada para cuando se enchufe; si no, se aplica tal cual.
    pub(super) fn set_manual_quality(&mut self, idx: usize, quality: &str) {
        let effective = self.effective_quality_for_battery(quality);
        let Some(t) = self.tiles.get(idx) else {
            return;
        };
        // Con un cambio pendiente, la calidad actual es la suya (la que suena es la vieja).
        let playing = self
            .pending_swap_quality(t.id)
            .unwrap_or_else(|| t.quality.clone());
        let t = &mut self.tiles[idx];
        let snap = super::player_swap::TileSwapSnapshot::of(t);
        t.manual_quality = Some(quality.to_string());
        let current = t.battery_prev.as_deref().unwrap_or(&playing);
        if current == quality {
            return;
        }
        if effective == playing {
            t.battery_prev = (effective != quality).then(|| quality.to_string());
            return;
        }
        let login = t.label();
        log::info!("calidad manual fijada para {login}: {quality}");
        t.battery_prev = None;
        self.restart_with_quality_snapshot(idx, quality, snap, Some(None));
    }

    /// Limpia la calidad manual del recuadro `idx` («Automática») y aplica la regla por tamaño
    /// (en fuentes no directas vuelve a la calidad preferida respetando el tope de batería).
    pub(super) fn set_auto_quality(&mut self, idx: usize) {
        let Some(t) = self.tiles.get_mut(idx) else {
            return;
        };
        let snap = super::player_swap::TileSwapSnapshot::of(t);
        t.manual_quality = None;
        if !matches!(t.source, Some(Source::Live { .. })) {
            self.restore_preferred_quality(idx);
            return;
        }
        let (tile_id, sounding) = (t.id, t.quality.clone());
        let was_audio_only =
            self.pending_swap_quality(tile_id).unwrap_or(sounding) == modes::AUDIO_ONLY;
        let login = self.tiles[idx].label();
        log::info!("calidad automática restaurada para {login}");
        if was_audio_only {
            let target = self.role_quality_of(idx);
            if let Some(source @ Source::Live { .. }) = self.tiles[idx].source.clone() {
                let keep_probe = !self.tiles[idx].qualities.is_empty();
                self.apply_quality_change(super::player_swap::QualityChangeArgs {
                    idx,
                    source,
                    quality: target,
                    start: None,
                    keep_probe,
                    snap,
                    battery_prev_override: None,
                });
            } else {
                self.set_quality(idx, &target);
            }
            return;
        }
        self.requality_for_size_with_snapshot(idx, snap);
    }

    /// «Automática» en una fuente no directa: vuelve a la calidad preferida respetando el tope
    /// de batería (un VOD sigue desde donde iba).
    fn restore_preferred_quality(&mut self, idx: usize) {
        let Some(t) = self.tiles.get(idx) else {
            return;
        };
        let Some(source) = t.source.clone() else {
            return;
        };
        let label = t.label();
        let current_q = t.quality.clone();
        let start = match &source {
            Source::Vod { .. } => t.props().time_pos,
            _ => None,
        };
        let target = self.cfg.preferred_quality.clone();
        let effective = self.effective_quality_for_battery(&target);
        log::info!("calidad automática restaurada para {label} -> {target}");
        if effective == current_q {
            self.tiles[idx].battery_prev = (effective != target).then_some(target);
            return;
        }
        self.start_capped_inner(idx, source, target, start, false);
    }

    /// Mosaico con el principal grande arriba (o todos del mismo tamaño); se recuerda.
    fn set_featured(&mut self, on: bool) {
        self.cfg.mosaic_featured = on;
        self.mark_dirty();
    }

    /// Nueva calidad para «los demás» del mosaico: se guarda y se aplica ya por tamaño.
    pub(super) fn set_secondary_quality(&mut self, quality: &str) {
        self.cfg.secondary_quality = quality.to_string();
        self.mark_dirty();
        self.apply_size_qualities();
    }

    /// Recorta las ventanas de vídeo (y la capa de controles) bajo los menús, avisos y
    /// descripciones de egui que hay encima, para que se vean. Se llama después de dibujar todo.
    pub(super) fn cut_video_under_popups(&mut self, ctx: &egui::Context) {
        if self.tiles.is_empty() {
            self.suspend_video_overlay();
            return;
        }
        // El mini reproductor flotante es un `Area` que contiene el propio vídeo.
        let mini = egui::Id::unique("floating_mini");
        let ppp = ctx.pixels_per_point();
        let overlays: Vec<PixelRect> = ctx.memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|l| {
                    matches!(l.order, egui::Order::Foreground | egui::Order::Tooltip)
                        && l.id != mini
                })
                .filter_map(|l| m.area_rect(l.id))
                .map(|r| pixel_rect(r.expand(POPUP_SHADOW), ppp))
                .collect()
        });
        let mut cutting = false;
        for t in &mut self.tiles {
            cutting |= t.update_cut(&overlays);
        }
        for swap in &mut self.swaps.active {
            swap.update_cut(&overlays);
        }
        self.update_video_overlay_cut(ctx, &overlays);
        // Al cerrarse un menú, el recorte se quita en el fotograma siguiente.
        if cutting {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }

    pub(super) fn draw_tiles(&mut self, ui: &mut egui::Ui, area: egui::Rect) {
        let n = self.tiles.len();
        let solo = self.solo_idx();
        let cells: Vec<(usize, egui::Rect)> = match solo {
            Some(s) => vec![(s, area)],
            None if self.cfg.mosaic_featured => {
                featured_cells(area, n).into_iter().enumerate().collect()
            }
            None => tile_cells(area, n).into_iter().enumerate().collect(),
        };
        let ppp = ui.ctx().pixels_per_point();
        self.last_tiles_area = Some((area, ppp));
        let evaluate_mosaic_size = n >= 2 && solo.is_none();
        for t in &mut self.tiles {
            t.video_px_w = None;
        }
        let mut snapshot = Vec::with_capacity(if evaluate_mosaic_size { cells.len() } else { 0 });
        let mut action: Option<(usize, TileAction)> = None;
        let mut gesture: Option<(usize, VideoMouse)> = None;
        for (i, cell) in cells {
            let video = if n > 1 {
                let (card, header, video) = tile_parts(cell);
                let focused = i == self.focused && solo.is_none();
                let stroke = if focused {
                    egui::Stroke::new(FRAME, style::accent())
                } else {
                    egui::Stroke::new(1.0, style::border())
                };
                let painter = ui.painter();
                painter.rect_filled(card, style::R_CONTROL, style::panel());
                painter.rect_stroke(card, style::R_CONTROL, stroke, egui::StrokeKind::Inside);
                self.tile_header(ui, i, header, solo.is_some(), &mut action);
                video
            } else {
                cell
            };
            let px_w = pixel_rect(video, ppp).w;
            self.tiles[i].video_px_w = Some(px_w);
            if evaluate_mosaic_size {
                snapshot.push((self.tiles[i].id, px_w));
            }
            if Self::shows_video(&self.tiles[i]) {
                self.place(i, video, ppp);
            } else {
                // Mientras carga (p. ej. al cambiar de calidad por darle el foco) no hay
                // ventana de vídeo: los clics los recibe esta zona y cuentan igual (así el
                // segundo clic de un doble clic no se pierde). Los botones del estado, que se
                // dibujan después, quedan por encima; sus textos no se seleccionan.
                if n > 1 {
                    let id = ui.scope_id().with(("tile_status", self.tiles[i].id));
                    let r = ui.interact(video, id, Sense::click());
                    if r.double_clicked() {
                        gesture = Some((i, VideoMouse::DoubleClick));
                    } else if r.clicked() {
                        gesture = Some((i, VideoMouse::Click));
                    } else if r.secondary_clicked() {
                        gesture = Some((i, VideoMouse::RightClick));
                    }
                }
                self.draw_status(ui, i, video, &mut action);
            }
        }
        if let Some((i, what)) = action {
            self.tile_action(i, what);
        } else if let Some((i, g)) = gesture {
            let ctx = ui.ctx().clone();
            self.video_gesture(i, g, &ctx);
        }
        self.flush_pending_starts(area);
        if evaluate_mosaic_size && !snapshot.is_empty() {
            match self.size_debounce.observe_and_poll(
                snapshot,
                self.cfg.mosaic_featured,
                self.solo,
                Instant::now(),
            ) {
                SizeEvalTick::Idle => {}
                SizeEvalTick::Wait(wait) => ui.ctx().request_repaint_after(wait),
                SizeEvalTick::Evaluate => self.apply_size_qualities(),
            }
        } else {
            self.size_debounce.clear();
        }
    }

    pub(super) fn tile_action(&mut self, i: usize, what: TileAction) {
        match what {
            TileAction::Focus => self.focus_tile(i),
            TileAction::Close => self.close_tile(i),
            TileAction::Solo => self.show_only(i),
            TileAction::BackToMosaic => self.back_to_mosaic(),
            TileAction::ToggleAudio => self.toggle_extra_audio(i),
            TileAction::Retry => self.retry(i),
            TileAction::AutoQuality => self.set_auto_quality(i),
            TileAction::ManualQuality(q) => self.set_manual_quality(i, &q),
            TileAction::SecondaryQuality(q) => self.set_secondary_quality(q),
            TileAction::Feature if i == 0 => self.set_featured(!self.cfg.mosaic_featured),
            TileAction::Feature => {
                self.make_main(i);
                self.set_featured(true);
            }
            TileAction::Channel => {
                if let Some((login, offline)) = self.tiles.get(i).and_then(|t| {
                    t.source
                        .as_ref()
                        .map(|s| (s.login().to_string(), t.status == TileStatus::Offline))
                }) {
                    if offline {
                        self.close_tile(i);
                    }
                    if self.fullscreen {
                        let ctx = self.bridge.ctx.clone();
                        self.toggle_fullscreen(&ctx);
                    }
                    self.navigate(Page::Channel(login));
                }
            }
        }
    }

    /// Cabecera de un directo del mosaico: a la izquierda sonido, avatar, nombre y categoría;
    /// a la derecha calidad y botones (se dibujan primero para saber cuánto sitio queda).
    fn tile_header(
        &mut self,
        ui: &mut egui::Ui,
        i: usize,
        header: egui::Rect,
        solo: bool,
        action: &mut Option<(usize, TileAction)>,
    ) {
        let info = HeaderInfo::of(self, i);
        let narrow = header.width() < NARROW_HEADER;
        let inner = header.shrink2(egui::vec2(4.0, 3.0));
        let mut right = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        right.spacing_mut().item_spacing.x = 2.0;
        self.header_buttons(&mut right, i, &info, solo, header.width(), action);
        let left_rect = egui::Rect::from_min_max(
            inner.min,
            egui::pos2(
                inner.right() - right.min_rect().width() - 8.0,
                inner.bottom(),
            ),
        );
        let mut left = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(left_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        left.spacing_mut().item_spacing.x = 6.0;
        self.header_identity(&mut left, i, &info, narrow, action);
    }

    /// Sonido, avatar, nombre y categoría de un directo del mosaico.
    fn header_identity(
        &mut self,
        ui: &mut egui::Ui,
        i: usize,
        info: &HeaderInfo,
        narrow: bool,
        action: &mut Option<(usize, TileAction)>,
    ) {
        let focused = i == self.focused;
        let (icon, color, tip) = if focused {
            (
                "🔊",
                style::accent(),
                "Sonido principal: también su chat y sus controles",
            )
        } else if self.audible(i) {
            ("🔊", style::TEXT, "Dejar de escuchar este directo")
        } else {
            (
                "🔇",
                style::TEXT_FAINT,
                "Escuchar también este directo, sin quitar el principal",
            )
        };
        if ui
            .add(icon_button(icon, 14.0, color))
            .on_hover_text(tip)
            .clicked()
            && !focused
        {
            *action = Some((i, TileAction::ToggleAudio));
        }
        let focus_tip = "Dar a este directo el sonido y el chat";
        if !narrow {
            let r = widgets::avatar_no_fade(ui, &mut self.images, &info.avatar, &info.login, 20.0);
            if !focused && r.on_hover_text(focus_tip).clicked() {
                *action = Some((i, TileAction::Focus));
            }
        }
        let name = RichText::new(&info.name)
            .family(style::bold())
            .size(13.0)
            .color(if focused {
                style::accent()
            } else {
                style::TEXT
            });
        let r = ui.add(egui::Label::new(name).sense(Sense::click()).truncate());
        if !focused && r.on_hover_text(focus_tip).clicked() {
            *action = Some((i, TileAction::Focus));
        }
        if let Some(detail) = info.detail.as_deref().filter(|_| !narrow) {
            ui.add(egui::Label::new(widgets::dim(detail).size(12.0)).truncate());
        }
    }

    /// Calidad y botones de la derecha (en orden inverso: el primero queda a la derecha).
    fn header_buttons(
        &self,
        ui: &mut egui::Ui,
        i: usize,
        info: &HeaderInfo,
        solo: bool,
        width: f32,
        action: &mut Option<(usize, TileAction)>,
    ) {
        if ui
            .add(icon_button("✕", 13.0, style::TEXT_DIM))
            .on_hover_text("Quitar del mosaico")
            .clicked()
        {
            *action = Some((i, TileAction::Close));
        }
        if solo {
            let others = self.tiles.len() - 1;
            let back = egui::Button::new(RichText::new("⊞ Volver al mosaico").size(12.5))
                .min_size(egui::vec2(0.0, ICON_BTN.y));
            if ui
                .add(back)
                .on_hover_text(format!(
                    "Ver otra vez los {} directos (Esc)",
                    self.tiles.len()
                ))
                .clicked()
            {
                *action = Some((i, TileAction::BackToMosaic));
            }
            // Los demás no se ven: avisar si alguno sigue sonando.
            let audible = (0..self.tiles.len())
                .filter(|&j| j != i && self.audible(j))
                .count();
            if audible > 0 {
                ui.label(widgets::dim(format!("🔊 +{audible}")).size(12.0))
                    .on_hover_text(format!(
                        "{audible} de los otros {others} directos también suenan; se \
                         silencian desde su 🔊 al volver al mosaico"
                    ));
            }
            return;
        }
        // Sin vídeo (fuera de directo, error) sólo queda quitarlo.
        if !Self::shows_video(&self.tiles[i]) {
            return;
        }
        if painted_button(ui, false, paint_maximize)
            .on_hover_text("Ver sólo este, en grande (Esc vuelve al mosaico)")
            .clicked()
        {
            *action = Some((i, TileAction::Solo));
        }
        let featured = self.cfg.mosaic_featured;
        let tip = match (i, featured) {
            (0, true) => "Volver a verlos todos del mismo tamaño",
            (0, false) => "Ponerlo grande arriba y los demás en una fila debajo",
            _ => {
                "Poner en principal: arriba y más grande que los demás, con el sonido y el chat \
                  (también con clic derecho en el vídeo)"
            }
        };
        if painted_button(ui, i == 0 && featured, paint_featured)
            .on_hover_text(tip)
            .clicked()
        {
            *action = Some((i, TileAction::Feature));
        }
        if info.quality.is_empty() || width < TINY_HEADER {
            return;
        }
        ui.add_space(4.0);
        let is_live = matches!(self.tiles[i].source, Some(Source::Live { .. }));
        let manual = is_live && self.tiles[i].manual_quality.is_some();
        let button = egui::Button::new(
            RichText::new(format!("{} ▾", info.quality))
                .size(11.0)
                .family(style::bold())
                .color(if manual {
                    style::accent_soft()
                } else {
                    style::TEXT_DIM
                }),
        )
        .fill(style::surface())
        .stroke(egui::Stroke::NONE)
        .corner_radius(style::R_TAG)
        .min_size(egui::vec2(0.0, 20.0));
        let (r, _) = egui::containers::menu::MenuButton::from_button(button)
            .ui(ui, |ui| self.quality_menu(ui, i, action));
        let tip = if !is_live {
            "Calidad del vídeo: pulsa para cambiar"
        } else if manual {
            "Calidad fijada manualmente para este directo: pulsa para cambiar o volver a Automática"
        } else {
            "Calidad automática según el tamaño del recuadro: pulsa para fijar otra"
        };
        r.on_hover_text(tip);
    }

    /// Menú de calidad de un recuadro del mosaico: «Automática» (sólo directos), calidad manual o secundaria.
    fn quality_menu(&self, ui: &mut egui::Ui, i: usize, action: &mut Option<(usize, TileAction)>) {
        ui.set_width(240.0);
        let t = &self.tiles[i];
        let is_live = matches!(t.source, Some(Source::Live { .. }));
        if is_live {
            let is_auto = t.manual_quality.is_none();
            if ui.selectable_label(is_auto, "Automática").clicked() {
                *action = Some((i, TileAction::AutoQuality));
                ui.close();
            }
            ui.add(
                egui::Label::new(
                    widgets::dim(
                        "Según el ancho del recuadro (≥ 800 px preferida, < 720 px secundaria).",
                    )
                    .size(11.0),
                )
                .wrap(),
            );
            ui.separator();
        }
        ui.label(widgets::overline("CALIDAD DE ESTE RECUADRO"));
        ui.horizontal_wrapped(|ui| {
            let mut choices: Vec<&str> = vec![super::quality_menu::BEST_QUALITY];
            for q in &t.qualities {
                if q != super::quality_menu::BEST_QUALITY && q != modes::AUDIO_ONLY {
                    choices.push(q.as_str());
                }
            }
            if choices.len() == 1 {
                choices.extend(SECONDARY_CHOICES);
            }
            for q in choices {
                let selected = if is_live {
                    t.manual_quality.as_deref() == Some(q)
                } else {
                    t.manual_quality.as_deref().unwrap_or(&t.quality) == q
                };
                let label = if q == super::quality_menu::BEST_QUALITY {
                    "Mejor"
                } else {
                    q
                };
                if ui.selectable_label(selected, label).clicked() {
                    *action = Some((i, TileAction::ManualQuality(q.to_string())));
                    ui.close();
                }
            }
        });
        ui.separator();
        ui.label(widgets::overline("CALIDAD DE LOS DEMÁS"));
        ui.horizontal_wrapped(|ui| {
            for q in SECONDARY_CHOICES {
                if ui
                    .selectable_label(q == self.cfg.secondary_quality, q)
                    .clicked()
                {
                    *action = Some((i, TileAction::SecondaryQuality(q)));
                    ui.close();
                }
            }
        });
    }
}

/// Lo que muestra la cabecera de un directo, copiado para poder pintar con `&mut App`.
struct HeaderInfo {
    login: String,
    name: String,
    avatar: String,
    /// «Categoría · 👤 espectadores» si se conocen.
    detail: Option<String>,
    quality: String,
}

impl HeaderInfo {
    fn of(app: &App, i: usize) -> Self {
        let t = &app.tiles[i];
        let login = t
            .source
            .as_ref()
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        let live = t.live_login().and_then(|l| app.stream_info.get(l));
        let name = live
            .map(|s| s.user_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| t.label());
        let detail = match live {
            Some(s) if s.game_name.is_empty() => {
                Some(format!("👤 {}", helix::compact_number(s.viewer_count)))
            }
            Some(s) => Some(format!(
                "{} · 👤 {}",
                s.game_name,
                helix::compact_number(s.viewer_count)
            )),
            None => Some(t.meta.category.clone()).filter(|c| !c.is_empty()),
        };
        Self {
            avatar: app.avatars.get(&login).cloned().unwrap_or_default(),
            login,
            name,
            detail,
            quality: if t.quality.is_empty() {
                String::new()
            } else {
                controls::quality_label(&t.quality)
            },
        }
    }
}

/// Botón de icono de texto, sin fondo hasta que se pasa el ratón.
fn icon_button(icon: &str, size: f32, color: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(icon.to_string()).size(size).color(color))
        .frame_when_inactive(false)
        .min_size(ICON_BTN)
}

/// Botón de icono dibujado a mano (para iconos que la fuente no tiene o pinta diminutos).
fn painted_button(
    ui: &mut egui::Ui,
    active: bool,
    paint: impl FnOnce(&egui::Painter, egui::Pos2, Color32),
) -> egui::Response {
    let r = ui.add(
        egui::Button::new("")
            .frame_when_inactive(active)
            .selected(active)
            .min_size(ICON_BTN),
    );
    let color = if active {
        style::accent()
    } else if r.hovered() {
        style::TEXT
    } else {
        style::TEXT_DIM
    };
    paint(ui.painter(), r.rect.center(), color);
    r
}

/// Uno grande arriba y tres pequeños debajo: «poner en principal».
fn paint_featured(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    let big = egui::Rect::from_min_size(c + egui::vec2(-7.0, -6.0), egui::vec2(14.0, 7.5));
    p.rect_stroke(
        big,
        1,
        egui::Stroke::new(1.3, color),
        egui::StrokeKind::Inside,
    );
    let w = (14.0 - 2.0 * 1.5) / 3.0;
    for j in 0..3 {
        let small = egui::Rect::from_min_size(
            c + egui::vec2(-7.0 + j as f32 * (w + 1.5), 3.0),
            egui::vec2(w, 3.5),
        );
        p.rect_filled(small, 0.5, color);
    }
}

/// Ventana maximizada: «ver sólo este».
fn paint_maximize(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    let r = egui::Rect::from_center_size(c, egui::vec2(12.0, 10.0));
    p.rect_stroke(
        r,
        1,
        egui::Stroke::new(1.3, color),
        egui::StrokeKind::Inside,
    );
    p.line_segment(
        [
            r.left_top() + egui::vec2(0.0, 1.5),
            r.right_top() + egui::vec2(0.0, 1.5),
        ],
        egui::Stroke::new(2.0, color),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_for_mosaic() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1180.0, 690.0));
        assert_eq!(tile_cells(area, 1), vec![area]);
        for n in 2..=6 {
            let cells = tile_cells(area, n);
            assert_eq!(cells.len(), n);
            for (a, c) in cells.iter().enumerate() {
                assert!(area.expand(0.5).contains_rect(*c), "{n}: {c:?} fuera");
                for d in &cells[a + 1..] {
                    assert!(c.intersect(*d).area() < 1.0, "{n}: se solapan");
                }
            }
        }
    }

    #[test]
    fn featured_mosaic_puts_the_main_big_on_top() {
        let area = egui::Rect::from_min_size(egui::pos2(70.0, 80.0), egui::vec2(1180.0, 690.0));
        for n in 2..=6 {
            let cells = featured_cells(area, n);
            assert_eq!(cells.len(), n);
            let main = cells[0];
            assert!(
                (main.center().x - area.center().x).abs() < 0.5,
                "{n}: centrado"
            );
            for (a, c) in cells.iter().enumerate() {
                assert!(area.expand(0.5).contains_rect(*c), "{n}: {c:?} fuera");
                for d in &cells[a + 1..] {
                    assert!(c.intersect(*d).area() < 1.0, "{n}: se solapan");
                }
            }
            for small in &cells[1..] {
                assert!(
                    small.top() >= main.bottom() - 0.5,
                    "{n}: debajo del principal"
                );
                assert!(small.width() < main.width(), "{n}: más pequeño");
            }
        }
    }

    #[test]
    fn mosaic_rows_follow_the_window_shape() {
        let wide = egui::vec2(1180.0, 690.0);
        assert_eq!(row_split(wide, 2), vec![2]);
        assert_eq!(row_split(egui::vec2(700.0, 800.0), 2), vec![1, 1]);
        assert_eq!(row_split(wide, 3), vec![1, 2]);
        assert_eq!(row_split(wide, 4), vec![2, 2]);
        assert_eq!(row_split(wide, 5), vec![2, 3]);
        assert_eq!(row_split(wide, 6), vec![3, 3]);
        // Muy ancho y bajo (chat debajo): todos en una fila.
        assert_eq!(row_split(egui::vec2(1800.0, 330.0), 3), vec![3]);
    }

    #[test]
    fn tile_video_sits_below_the_header_inside_the_border() {
        let cell = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(400.0, 300.0));
        let (card, header, video) = tile_parts(cell);
        assert!(cell.contains_rect(card));
        assert_eq!(header.height(), HEADER_H);
        assert_eq!(video.top(), header.bottom());
        // El vídeo nativo taparía el borde: deja el marco libre a los lados y abajo.
        assert_eq!(video.left(), card.left() + FRAME);
        assert_eq!(video.right(), card.right() - FRAME);
        assert_eq!(video.bottom(), card.bottom() - FRAME);
    }

    #[test]
    fn size_quality_applies_thresholds_and_hysteresis() {
        // Por debajo de 720 px físicos -> secundaria.
        assert_eq!(
            size_quality("best", 719, "best", "480p", None),
            Some("480p".into())
        );
        assert_eq!(size_quality("480p", 500, "best", "480p", None), None);

        // Banda de histéresis [720, 799] px físicos -> conserva la calidad actual sin recargar.
        for w in [720, 760, 799] {
            assert_eq!(size_quality("best", w, "best", "480p", None), None, "w={w}");
            assert_eq!(size_quality("480p", w, "best", "480p", None), None, "w={w}");
        }

        // Desde 800 px físicos en adelante -> preferida.
        for w in [800, 801, 1280] {
            assert_eq!(
                size_quality("480p", w, "best", "480p", None),
                Some("best".into()),
                "w={w}"
            );
            assert_eq!(size_quality("best", w, "best", "480p", None), None, "w={w}");
        }
    }

    #[test]
    fn size_quality_respects_manual_and_audio_only() {
        // Manual fijada en recuadro pequeño o grande no se sobreescribe por tamaño.
        assert_eq!(
            size_quality("720p60", 400, "best", "480p", Some("720p60")),
            None
        );
        assert_eq!(
            size_quality("720p60", 1280, "best", "480p", Some("720p60")),
            None
        );
        // Si todavía no está en la calidad manual pedida, la aplica.
        assert_eq!(
            size_quality("480p", 400, "best", "480p", Some("720p60")),
            Some("720p60".into())
        );
        // Al volver a Automática (`None`), reaplica la regla por tamaño.
        assert_eq!(
            size_quality("720p60", 400, "best", "480p", None),
            Some("480p".into())
        );
        // Modo sólo audio nunca fuerza subida/bajada por tamaño.
        assert_eq!(size_quality("audio_only", 1280, "best", "480p", None), None);
        assert_eq!(
            size_quality("audio_only", 400, "best", "480p", Some("1080p60")),
            None
        );
    }

    #[test]
    fn size_eval_debounce_waits_1s_across_repeated_changes_and_stops_repainting() {
        let mut deb = SizeEvalDebounce::default();
        let t0 = Instant::now();

        // Cambios continuos cada 200 ms durante 1.6 s: nunca dispara evaluación mientras cambian.
        for step in 0..8 {
            let tick = deb.observe_and_poll(
                vec![(1, 700 + step * 25)],
                false,
                None,
                t0 + Duration::from_millis(step as u64 * 200),
            );
            assert_eq!(tick, SizeEvalTick::Wait(SIZE_EVAL_DEBOUNCE));
        }

        // Tras soltar en t = 1400 ms, espera el tiempo restante exacto hasta vencer 1 s.
        let last_change = t0 + Duration::from_millis(1400);
        assert_eq!(
            deb.observe_and_poll(
                vec![(1, 875)],
                false,
                None,
                last_change + Duration::from_millis(400)
            ),
            SizeEvalTick::Wait(Duration::from_millis(600))
        );
        assert_eq!(
            deb.observe_and_poll(
                vec![(1, 875)],
                false,
                None,
                last_change + Duration::from_millis(999)
            ),
            SizeEvalTick::Wait(Duration::from_millis(1))
        );

        // Al cumplirse 1 s estable, evalúa exactamente una vez y luego queda en Idle.
        assert_eq!(
            deb.observe_and_poll(
                vec![(1, 875)],
                false,
                None,
                last_change + Duration::from_secs(1)
            ),
            SizeEvalTick::Evaluate
        );
        assert_eq!(
            deb.observe_and_poll(
                vec![(1, 875)],
                false,
                None,
                last_change + Duration::from_millis(1500)
            ),
            SizeEvalTick::Idle
        );
    }

    #[test]
    fn manual_auto_and_battery_cap_work_with_size_rules() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "720p60".into();
        app.power.on_battery = true;

        let mut tile = test_live_tile(1, "gaules");
        tile.quality = "720p60".into();
        tile.video_px_w = Some(1000);
        app.tiles.push(tile);

        // Con batería activa, subir de 720p60 a `best` resuelve a 720p60: 0 recargas y guarda `battery_prev`.
        assert!(!app.requality_for_size(0));
        assert_eq!(app.tiles[0].quality, "720p60");
        assert_eq!(app.tiles[0].battery_prev.as_deref(), Some("best"));

        // Fijar calidad manual en `480p` y luego volver a Automática.
        app.set_manual_quality(0, "480p");
        assert_eq!(app.tiles[0].manual_quality.as_deref(), Some("480p"));
        // Si ya está en `480p` manual, `requality_for_size` no sobreescribe aunque sea >= 800 px.
        app.tiles[0].quality = "480p".into();
        app.tiles[0].battery_prev = None;
        assert!(!app.requality_for_size(0));

        app.set_auto_quality(0);
        assert_eq!(app.tiles[0].manual_quality, None);
        // Con `video_px_w = 1000` y `on_battery = true`, `best` vuelve a limitarse a `720p60`.
        assert_eq!(app.tiles[0].battery_prev.as_deref(), Some("best"));
    }

    #[test]
    fn featured_swap_reloads_only_tiles_whose_target_quality_differs() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();
        app.cfg.mosaic_featured = true;

        let mut big = test_live_tile(1, "ibai");
        big.quality = "best".into();
        big.video_px_w = Some(1000);
        let mut small = test_live_tile(2, "gaules");
        small.quality = "480p".into();
        small.video_px_w = Some(420);
        app.tiles.push(big);
        app.tiles.push(small);

        // Intercambiamos el pequeño al puesto principal (arriba grande) y simulamos sus nuevos anchos.
        app.make_main(1);
        app.tiles[0].video_px_w = Some(1000);
        app.tiles[1].video_px_w = Some(420);

        // Ambos cambiaron respecto a su umbral -> 2 recargas (sube el pequeño y baja el grande).
        assert!(app.requality_for_size(0));
        assert!(app.requality_for_size(1));

        // Si uno ya tenía la calidad objetivo (p. ej. manual o ya en `best`), 0 recargas para ese.
        app.tiles[0].quality = "best".into();
        app.tiles[1].manual_quality = Some("best".into());
        app.tiles[1].quality = "best".into();
        assert!(!app.requality_for_size(0));
        assert!(!app.requality_for_size(1));
    }

    #[test]
    fn single_tile_at_600px_never_downgrades_by_size() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();

        let mut tile = test_live_tile(1, "ibai");
        tile.quality = "best".into();
        tile.video_px_w = Some(600);
        app.tiles.push(tile);

        assert!(!app.requality_for_size(0));
        app.apply_size_qualities();
        assert_eq!(app.tiles[0].epoch, 1);
        assert_eq!(app.tiles[0].quality, "best");
        assert_eq!(app.role_quality_of(0), "best");
    }

    #[test]
    fn closing_second_tile_or_entering_solo_restores_single_quality_without_size_downgrade() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        // Transición 2 -> 1 al cerrar el 2.º directo: intenta volver a preferida aunque mida 600 px.
        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();

        let mut t0 = test_live_tile(1, "ibai");
        t0.quality = "480p".into();
        t0.video_px_w = Some(600);
        let mut t1 = test_live_tile(2, "gaules");
        t1.quality = "480p".into();
        t1.video_px_w = Some(600);
        app.tiles.push(t0);
        app.tiles.push(t1);

        app.close_tile(1);
        assert_eq!(app.tiles.len(), 1);
        assert_eq!(app.role_quality_of(0), "best");
        // En `test_app()` no hay streamlink, por lo que iniciar recarga deja `TileStatus::Error`.
        assert!(matches!(app.tiles[0].status, TileStatus::Error(_)));
        // Con la calidad ya en preferida, no recarga aunque siga a 600 px.
        app.tiles[0].quality = "best".into();
        app.tiles[0].status = TileStatus::Playing;
        assert!(!app.requality_for_size(0));
        assert_eq!(app.tiles[0].status, TileStatus::Playing);

        // Respeta calidad manual y modo sólo audio al pasar de 2 -> 1 (0 recargas).
        let mut app_manual = test_app();
        app_manual.cfg.preferred_quality = "best".into();
        app_manual.cfg.secondary_quality = "480p".into();
        let mut m0 = test_live_tile(1, "ibai");
        m0.quality = "720p60".into();
        m0.manual_quality = Some("720p60".into());
        m0.video_px_w = Some(600);
        app_manual.tiles.push(m0);
        app_manual.tiles.push(test_live_tile(2, "gaules"));
        app_manual.close_tile(1);
        assert_eq!(app_manual.tiles[0].quality, "720p60");
        assert_eq!(app_manual.tiles[0].status, TileStatus::Playing);

        let mut app_audio = test_app();
        let mut a0 = test_live_tile(1, "ibai");
        a0.quality = modes::AUDIO_ONLY.into();
        a0.video_px_w = Some(600);
        app_audio.tiles.push(a0);
        app_audio.tiles.push(test_live_tile(2, "gaules"));
        app_audio.close_tile(1);
        assert_eq!(app_audio.tiles[0].quality, modes::AUDIO_ONLY);
        assert_eq!(app_audio.tiles[0].status, TileStatus::Playing);

        // Entrar en modo solo con 2 directos a 600 px: el visible sube a preferida y no baja.
        let mut app_solo = test_app();
        app_solo.cfg.preferred_quality = "best".into();
        app_solo.cfg.secondary_quality = "480p".into();
        let mut s0 = test_live_tile(1, "ibai");
        s0.quality = "480p".into();
        s0.video_px_w = Some(600);
        let mut s1 = test_live_tile(2, "gaules");
        s1.quality = "480p".into();
        s1.video_px_w = Some(600);
        app_solo.tiles.push(s0);
        app_solo.tiles.push(s1);

        app_solo.show_only(1);
        assert_eq!(app_solo.solo_idx(), Some(0));
        assert_eq!(app_solo.role_quality_of(0), "best");
        assert!(matches!(app_solo.tiles[0].status, TileStatus::Error(_)));
        // Una reevaluación posterior tampoco lo baja aunque `video_px_w` siga en 600 px.
        app_solo.tiles[0].quality = "best".into();
        app_solo.tiles[0].status = TileStatus::Playing;
        app_solo.tiles[0].video_px_w = Some(600);
        assert!(!app_solo.requality_for_size(0));
        assert_eq!(app_solo.tiles[0].quality, "best");
        assert_eq!(app_solo.tiles[0].status, TileStatus::Playing);
    }

    #[test]
    fn initial_tile_quality_estimates_cells_from_last_area_without_hysteresis() {
        // Ventana ancha: en mosaico de 2 iguales cada celda supera 800 px físicos -> preferida.
        let wide = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1900.0, 1000.0));
        assert_eq!(
            initial_tile_quality(0, 2, false, Some((wide, 1.0)), "best", "480p"),
            "best"
        );
        assert_eq!(
            initial_tile_quality(1, 2, false, Some((wide, 1.0)), "best", "480p"),
            "best"
        );

        // Ventana estrecha (< 800 px por celda, incluyendo banda [720, 799] sin histéresis) -> secundaria.
        let narrow = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
        assert_eq!(
            initial_tile_quality(0, 2, false, Some((narrow, 1.0)), "best", "480p"),
            "480p"
        );
        assert_eq!(
            initial_tile_quality(1, 2, false, Some((narrow, 1.0)), "best", "480p"),
            "480p"
        );
        // Banda de histéresis (~750 px por vídeo en 1520 px de ancho) sin histéresis -> secundaria.
        let mid = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1520.0, 900.0));
        assert_eq!(
            initial_tile_quality(1, 2, false, Some((mid, 1.0)), "best", "480p"),
            "480p"
        );

        // Con escala DPI (ppp = 1.5), 1200/2 * 1.5 -> ~885 px físicos >= 800 -> preferida.
        assert_eq!(
            initial_tile_quality(1, 2, false, Some((narrow, 1.5)), "best", "480p"),
            "best"
        );

        // Modo destacado: el principal (0) grande arriba -> preferida; el pequeño (1) abajo -> secundaria.
        assert_eq!(
            initial_tile_quality(0, 2, true, Some((wide, 1.0)), "best", "480p"),
            "best"
        );
        assert_eq!(
            initial_tile_quality(1, 2, true, Some((wide, 1.0)), "best", "480p"),
            "480p"
        );

        // Sin área previa -> respaldo clásico (`featured && idx == 0` preferida, resto secundaria).
        assert_eq!(
            initial_tile_quality(0, 2, false, None, "best", "480p"),
            "480p"
        );
        assert_eq!(
            initial_tile_quality(1, 2, false, None, "best", "480p"),
            "480p"
        );
        assert_eq!(
            initial_tile_quality(0, 2, true, None, "best", "480p"),
            "best"
        );
        assert_eq!(
            initial_tile_quality(1, 2, true, None, "best", "480p"),
            "480p"
        );
    }

    #[test]
    fn role_quality_of_estimates_new_second_tile_from_last_tiles_area() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();
        app.last_tiles_area = Some((
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1900.0, 1000.0)),
            1.0,
        ));
        app.tiles.push(test_live_tile(1, "ibai"));
        app.tiles.push(test_live_tile(2, "gaules"));

        // El 2.º recuadro aún no tiene `video_px_w`, pero ya arranca en `best` por estimación.
        assert_eq!(app.tiles[1].video_px_w, None);
        assert_eq!(app.role_quality_of(1), "best");

        // Al medirse luego en `draw_tiles` (~940 px), `requality_for_size` hace 0 recargas.
        app.tiles[1].quality = "best".into();
        app.tiles[1].video_px_w = Some(940);
        assert!(!app.requality_for_size(1));
    }

    #[test]
    fn egui_rects_become_window_pixels() {
        let r = egui::Rect::from_min_size(egui::pos2(10.0, 20.5), egui::vec2(100.0, 50.0));
        assert_eq!(
            pixel_rect(r, 1.5),
            PixelRect {
                x: 15,
                y: 31,
                w: 150,
                h: 75
            }
        );
    }

    #[test]
    fn set_auto_quality_on_non_live_restores_preferred_quality_respecting_battery_cap() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_tile;

        // 1. Con red eléctrica: un VOD fijado en manual («480p») vuelve a `preferred_quality`.
        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        let mut vod = test_tile(1, "ibai");
        vod.source = Some(Source::Vod {
            id: "v1".into(),
            login: "ibai".into(),
            title: "VOD".into(),
        });
        vod.quality = "480p".into();
        vod.manual_quality = Some("480p".into());
        app.tiles.push(vod);

        app.set_auto_quality(0);
        assert_eq!(app.tiles[0].manual_quality, None);
        assert_eq!(app.tiles[0].battery_prev, None);
        // En `test_app()` no hay streamlink, por lo que intentar recargar deja `Error`.
        assert!(matches!(app.tiles[0].status, TileStatus::Error(_)));

        // 2. Con batería activa: `preferred_quality = "best"` se limita a `720p60` y guarda `battery_prev`.
        let mut bat_app = test_app();
        bat_app.cfg.preferred_quality = "best".into();
        bat_app.power.on_battery = true;
        let mut bat_vod = test_tile(2, "ibai");
        bat_vod.source = Some(Source::Vod {
            id: "v2".into(),
            login: "ibai".into(),
            title: "VOD".into(),
        });
        bat_vod.quality = "480p".into();
        bat_vod.manual_quality = Some("480p".into());
        bat_app.tiles.push(bat_vod);

        bat_app.set_auto_quality(0);
        assert_eq!(bat_app.tiles[0].manual_quality, None);
        assert_eq!(bat_app.tiles[0].battery_prev.as_deref(), Some("best"));
        assert!(matches!(bat_app.tiles[0].status, TileStatus::Error(_)));

        // 3. Si el VOD ya estaba en el tope efectivo de batería (`720p60`), no recarga y conserva estado.
        let mut same_app = test_app();
        same_app.cfg.preferred_quality = "best".into();
        same_app.power.on_battery = true;
        let mut same_vod = test_tile(3, "ibai");
        same_vod.source = Some(Source::Vod {
            id: "v3".into(),
            login: "ibai".into(),
            title: "VOD".into(),
        });
        same_vod.quality = "720p60".into();
        same_vod.manual_quality = Some("720p60".into());
        same_app.tiles.push(same_vod);

        same_app.set_auto_quality(0);
        assert_eq!(same_app.tiles[0].manual_quality, None);
        assert_eq!(same_app.tiles[0].quality, "720p60");
        assert_eq!(same_app.tiles[0].battery_prev.as_deref(), Some("best"));
        assert_eq!(same_app.tiles[0].status, TileStatus::Playing);
        assert_eq!(same_app.tiles[0].epoch, 1);
    }

    #[test]
    fn mosaic_quality_menu_hides_automatic_for_non_live_sources() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_tile;

        let click_at = |is_live: bool, y_offset: f32| -> Option<TileAction> {
            let mut app = test_app();
            let mut tile = test_tile(1, "ibai");
            if !is_live {
                tile.source = Some(Source::Vod {
                    id: "v1".into(),
                    login: "ibai".into(),
                    title: "VOD".into(),
                });
            }
            tile.manual_quality = Some("480p".into());
            app.tiles.push(tile);

            let ctx = egui::Context::default();
            let size = egui::vec2(400.0, 400.0);
            let mut origin = egui::Pos2::ZERO;
            let mut action = None;
            let measure = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                time: Some(0.0),
                ..Default::default()
            };
            let mut out = ctx.run_ui(measure, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    origin = ui.cursor().min;
                    app.quality_menu(ui, 0, &mut action);
                });
            });
            out.textures_delta.clear();
            let pos = egui::pos2(origin.x + 24.0, origin.y + y_offset);
            let click = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                time: Some(0.1),
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            let mut out = ctx.run_ui(click, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    app.quality_menu(ui, 0, &mut action);
                });
            });
            out.textures_delta.clear();
            action.map(|(_, a)| a)
        };

        // En directos, la primera fila («Automática») emite `TileAction::AutoQuality`.
        assert_eq!(click_at(true, 8.0), Some(TileAction::AutoQuality));

        // En VOD, ninguna posición vertical ofrece «Automática» y sí permite elegir «Mejor».
        let vod_actions: Vec<TileAction> = (0..25)
            .filter_map(|step| click_at(false, 4.0 + step as f32 * 6.0))
            .collect();
        assert!(
            !vod_actions.contains(&TileAction::AutoQuality),
            "un VOD no debe ofrecer Automática en el menú del mosaico: {vod_actions:?}"
        );
        assert!(
            vod_actions.contains(&TileAction::ManualQuality("best".into())),
            "un VOD debe seguir permitiendo elegir Mejor: {vod_actions:?}"
        );
    }

    #[test]
    fn multichannel_startup_computes_quality_after_draw_tiles_without_reload() {
        use super::super::chat_pause::test_support::test_app;
        use super::super::tile::tests::new_for_test;

        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();

        // Simulamos un arranque con 2 canales diferido hasta la primera pasada de draw_tiles
        // en una ventana estrecha (cada recuadro < 720 px) y verificamos que al dibujarse por
        // primera vez ambos eligen `480p` sin recargar luego al evaluar por tamaño.
        let mut t0 = new_for_test(1, "canal_a");
        t0.pending_start = true;
        t0.quality = "best".into();
        t0.epoch = 0;
        let mut t1 = new_for_test(2, "canal_b");
        t1.pending_start = true;
        t1.quality = "best".into();
        t1.epoch = 0;
        app.tiles.push(t0);
        app.tiles.push(t1);

        let ctx = egui::Context::default();
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 600.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_tiles(ui, area);
        });
        out.textures_delta.clear();

        assert!(
            !app.tiles[0].pending_start && !app.tiles[1].pending_start,
            "draw_tiles debe lanzar los recuadros pendientes en la primera pasada"
        );
        assert_eq!(app.tiles[0].quality, "480p");
        assert_eq!(app.tiles[1].quality, "480p");

        // Una evaluación posterior por tamaño no debe provocar ninguna recarga.
        app.apply_size_qualities();
        assert_eq!(app.tiles[0].quality, "480p");
        assert_eq!(app.tiles[1].quality, "480p");
        assert_eq!(app.swaps.active.len(), 0);
        assert_eq!(app.swaps.scheduler.queued_len(), 0);
    }
}
