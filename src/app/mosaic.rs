//! Mosaico: varios directos a la vez.
//!
//! - Calidad automática por papel: con el principal grande arriba, ese a la calidad preferida
//!   y los demás a «Calidad de los demás»; en cuadrícula no hay principal y todos van a «Calidad
//!   de los demás». Cada recuadro puede fijar la suya a mano desde su cabecera.
//! - Sonido de más de un directo a la vez (🔊 en la cabecera de cada uno).
//! - Ver uno solo en grande (▢) y volver al mosaico (⊞ o Esc); los demás siguen sin imagen.
//! - Hasta 6 directos, repartidos en filas según la forma de la ventana, o con el principal
//!   grande arriba y los demás en una fila debajo.
//! - Recorte de las ventanas de vídeo bajo los menús y avisos de egui que caen encima (si no,
//!   la ventana nativa de mpv los taparía).

use std::time::Duration;

use eframe::egui::{self, Color32, RichText, Sense};

use super::quality_menu::{self, MenuPlace, QualityMenu, QualityMenuAction};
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

/// Calidad que le toca a un recuadro: la manual si la tiene; si no, la preferida si es el
/// principal (`main`) y la de «Calidad de los demás» si no. `None` si ya suena esa. El modo
/// escucha (`audio_only`) no se cambia aquí.
pub(super) fn role_quality(
    current: &str,
    main: bool,
    preferred: &str,
    secondary: &str,
    manual: Option<&str>,
) -> Option<String> {
    if current == modes::AUDIO_ONLY {
        return None;
    }
    let want = manual.unwrap_or(if main { preferred } else { secondary });
    (current != want).then(|| want.to_string())
}

/// Recuerda qué directo era el principal para que, cuando cambie (otro grande arriba, pasar a
/// cuadrícula o volver de ella, «ver solo este», quedarse uno solo), suba el nuevo y baje el
/// anterior una sola vez. En cuadrícula no hay principal: cambiar de seleccionado no lo cambia.
#[derive(Debug, Default)]
pub(super) struct RoleWatch {
    /// Principal visto la última vez; `Some(None)`: había mosaico en cuadrícula, sin principal.
    last: Option<Option<u64>>,
}

impl RoleWatch {
    pub(super) fn clear(&mut self) {
        self.last = None;
    }

    /// Anota el principal de ahora; `true` si había otro antes.
    pub(super) fn changed(&mut self, main: Option<u64>) -> bool {
        self.last.replace(main).is_some_and(|before| before != main)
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
    /// Volver a la calidad automática (la de su papel) en este recuadro.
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
        self.apply_roles();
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

    /// El directo principal: el único, el que se ve solo en grande o, con el principal grande
    /// arriba, ése (el primero). En cuadrícula no hay principal.
    pub(super) fn main_tile_idx(&self) -> Option<usize> {
        match self.tiles.len() {
            0 => None,
            1 => Some(0),
            _ => self
                .solo_idx()
                .or_else(|| self.cfg.mosaic_featured.then_some(0)),
        }
    }

    /// En el mosaico (más de un directo y ninguno solo en grande) la calidad se elige en la
    /// cabecera de cada recuadro, no en la barra de controles.
    pub(super) fn quality_in_tile_header(&self) -> bool {
        self.tiles.len() > 1 && self.solo_idx().is_none()
    }

    /// Recuadro cuyo menú de calidad lleva «Calidad de los demás», uno solo en el mosaico: el
    /// principal (grande arriba) o, en cuadrícula, el seleccionado (el del borde morado).
    pub(super) fn others_menu_tile(&self) -> Option<usize> {
        if !self.quality_in_tile_header() {
            return None;
        }
        Some(if self.cfg.mosaic_featured {
            0
        } else {
            self.focused.min(self.tiles.len() - 1)
        })
    }

    /// Calidad que corresponde al recuadro `idx`: la manual si la tiene; si no, la preferida si
    /// es el principal y la de «Calidad de los demás» si no.
    pub(super) fn role_quality_of(&self, idx: usize) -> String {
        let Some(t) = self.tiles.get(idx) else {
            return self.cfg.preferred_quality.clone();
        };
        if let Some(manual) = &t.manual_quality {
            return manual.clone();
        }
        if self.main_tile_idx() == Some(idx) {
            self.cfg.preferred_quality.clone()
        } else {
            self.cfg.secondary_quality.clone()
        }
    }

    fn main_tile_id(&self) -> Option<u64> {
        self.main_tile_idx().map(|i| self.tiles[i].id)
    }

    /// Lleva cada recuadro a la calidad de su papel; sólo recarga los que cambian, sin negro.
    pub(super) fn apply_roles(&mut self) {
        let _ = self.roles.changed(self.main_tile_id());
        let reloads = (0..self.tiles.len())
            .filter(|&idx| self.requality_for_role(idx))
            .count();
        log::info!("calidad por papeles aplicada ({reloads} recargas)");
    }

    /// Si el principal cambió desde la última vez, sube el nuevo y baja el anterior.
    fn sync_roles(&mut self) {
        if self.roles.changed(self.main_tile_id()) {
            self.apply_roles();
        }
    }

    pub(super) fn requality_for_role(&mut self, idx: usize) -> bool {
        let Some(t) = self.tiles.get(idx) else {
            return false;
        };
        let snap = super::player_swap::TileSwapSnapshot::of(t);
        self.requality_with_snapshot(idx, snap)
    }

    pub(super) fn requality_with_snapshot(
        &mut self,
        idx: usize,
        snap: super::player_swap::TileSwapSnapshot,
    ) -> bool {
        let Some(t) = self.tiles.get(idx).filter(|t| !t.pending_start) else {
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
        let Some(want) = self.role_target(idx, &current, &playing) else {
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
        log::info!("calidad por papel para {login}: {playing} -> {want}");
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

    /// Calidad que le toca al recuadro `idx` por su papel (o la manual); `None` si no hay que
    /// cambiar nada.
    fn role_target(&self, idx: usize, current: &str, playing: &str) -> Option<String> {
        let t = self.tiles.get(idx)?;
        if playing == modes::AUDIO_ONLY {
            return None;
        }
        role_quality(
            current,
            self.main_tile_idx() == Some(idx),
            &self.cfg.preferred_quality,
            &self.cfg.secondary_quality,
            t.manual_quality.as_deref(),
        )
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

    /// Limpia la calidad manual del recuadro `idx` («Automática») y aplica la de su papel (en
    /// fuentes no directas vuelve a la calidad preferida respetando el tope de batería).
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
        self.requality_with_snapshot(idx, snap);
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

    /// Nueva «Calidad de los demás» del mosaico: se guarda (como en Ajustes) y se aplica ya a
    /// los recuadros en «Automática».
    pub(super) fn set_secondary_quality(&mut self, quality: &str) {
        self.cfg.secondary_quality = quality.to_string();
        self.mark_dirty();
        self.apply_roles();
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
            if Self::shows_video(&self.tiles[i]) {
                self.place(i, video, ppp);
            } else {
                // Mientras carga (p. ej. al cambiar de calidad) no hay ventana de vídeo: los
                // clics los recibe esta zona y cuentan igual (así el segundo clic de un doble
                // clic no se pierde). Los botones del estado, que se dibujan después, quedan por
                // encima; sus textos no se seleccionan.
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
        self.sync_roles();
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
                "🔊\u{FE0E}",
                style::accent(),
                "Sonido principal: también su chat y sus controles",
            )
        } else if self.audible(i) {
            ("🔊\u{FE0E}", style::TEXT, "Dejar de escuchar este directo")
        } else {
            (
                "🔇\u{FE0E}",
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
                ui.label(widgets::dim(format!("🔊\u{FE0E} +{audible}")).size(12.0))
                    .on_hover_text(format!(
                        "{audible} de los otros {others} directos también suenan; se \
                         silencian desde su 🔊\u{FE0E} al volver al mosaico"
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
        self.header_quality(ui, i, &info.quality, action);
    }

    /// Botón de calidad de la cabecera de un recuadro, con el menú vertical de calidad de ese
    /// directo (y, en un solo recuadro del mosaico, «Calidad de los demás»).
    fn header_quality(
        &self,
        ui: &mut egui::Ui,
        i: usize,
        label: &str,
        action: &mut Option<(usize, TileAction)>,
    ) {
        let t = &self.tiles[i];
        let is_live = matches!(t.source, Some(Source::Live { .. }));
        let manual = t.manual_quality.as_deref().filter(|_| is_live);
        let resp = ui
            .add(
                header_quality_button(label, manual.is_some())
                    .selected(quality_menu::is_open(ui.ctx(), i)),
            )
            .on_hover_text(header_quality_tip(is_live, manual.is_some()));
        let others =
            (self.others_menu_tile() == Some(i)).then_some(self.cfg.secondary_quality.as_str());
        let menu = QualityMenu {
            tile_idx: i,
            qualities: &t.qualities,
            current: &t.quality,
            manual: t.manual_quality.as_deref(),
            is_live,
            place: MenuPlace::Tile,
            others,
        };
        let picked = match quality_menu::draw(&resp, menu).action {
            Some(QualityMenuAction::Auto) => TileAction::AutoQuality,
            Some(QualityMenuAction::Set(q)) => TileAction::ManualQuality(q),
            Some(QualityMenuAction::SetOthers(q)) => TileAction::SecondaryQuality(q),
            None => return,
        };
        *action = Some((i, picked));
    }
}

/// Botón «1080p60 ▾» de la cabecera; en color de acento si la calidad está fijada a mano.
fn header_quality_button(label: &str, manual: bool) -> egui::Button<'static> {
    let color = if manual {
        style::accent_soft()
    } else {
        style::TEXT_DIM
    };
    egui::Button::new(
        RichText::new(format!("{label} ▾"))
            .size(11.0)
            .family(style::bold())
            .color(color),
    )
    .fill(style::surface())
    .stroke(egui::Stroke::NONE)
    .corner_radius(style::R_TAG)
    .min_size(egui::vec2(0.0, 20.0))
}

fn header_quality_tip(is_live: bool, manual: bool) -> &'static str {
    if !is_live {
        "Calidad del vídeo: pulsa para cambiar"
    } else if manual {
        "Calidad fijada para este directo: pulsa para cambiarla o volver a Automática"
    } else {
        "Calidad automática: pulsa para fijar otra"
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
            Some(s) if s.game_name.is_empty() => Some(format!(
                "👤\u{FE0E} {}",
                helix::compact_number(s.viewer_count)
            )),
            Some(s) => Some(format!(
                "{} · 👤\u{FE0E} {}",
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
                controls::seen_quality_label(&t.quality, &t.qualities)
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
    use crate::app::chat_pause::test_support::test_app;
    use crate::app::tile::tests::new_for_test as test_live_tile;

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
    fn role_quality_gives_preferred_only_to_the_main_and_respects_manual_and_audio_only() {
        assert_eq!(
            role_quality("480p", true, "best", "480p", None),
            Some("best".into())
        );
        assert_eq!(
            role_quality("best", false, "best", "480p", None),
            Some("480p".into())
        );
        assert_eq!(role_quality("480p", false, "best", "480p", None), None);
        // La manual manda, sea o no el principal.
        assert_eq!(
            role_quality("480p", false, "best", "480p", Some("720p60")),
            Some("720p60".into())
        );
        assert_eq!(
            role_quality("720p60", true, "best", "480p", Some("720p60")),
            None
        );
        // El modo escucha no se toca.
        assert_eq!(role_quality("audio_only", true, "best", "480p", None), None);
    }

    /// App con `n` directos en marcha con vídeo, todos a `quality`, y las calidades de siempre.
    fn mosaic_app(n: u64, quality: &str) -> App {
        let mut app = test_app();
        app.cfg.preferred_quality = "best".into();
        app.cfg.secondary_quality = "480p".into();
        for id in 1..=n {
            let mut t = test_live_tile(id, &format!("canal{id}"));
            t.quality = quality.into();
            if let Ok(mut p) = t.props.lock() {
                p.video = Some((1920, 1080));
                p.vid_on = true;
            }
            app.tiles.push(t);
        }
        app
    }

    /// Un fotograma del mosaico a 1600×900 con `events`; devuelve los textos pintados.
    fn draw_frame(app: &mut App, time: f64, events: Vec<egui::Event>) -> Vec<String> {
        let ctx = app.bridge.ctx.clone();
        let size = egui::vec2(1584.0, 861.0);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(time),
            events,
            ..Default::default()
        };
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(1584.0, 700.0));
        let mut out = ctx.run_ui(input, |ui| app.draw_tiles(ui, area));
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect()
    }

    /// Recuadros que han pedido recargarse. En las pruebas no hay Streamlink: cada recarga deja
    /// el recuadro en error sin cambiar su calidad.
    fn reloaded(app: &App) -> Vec<bool> {
        app.tiles
            .iter()
            .map(|t| matches!(t.status, TileStatus::Error(_)))
            .collect()
    }

    /// Da por terminadas las recargas: cada recuadro recargado suena ya a la de su papel.
    fn finish_reloads(app: &mut App) {
        for idx in 0..app.tiles.len() {
            let want = app.role_quality_of(idx);
            let t = &mut app.tiles[idx];
            if matches!(t.status, TileStatus::Error(_)) {
                t.quality = want;
                t.status = TileStatus::Playing;
            }
        }
    }

    #[test]
    fn in_grid_there_is_no_main_and_every_tile_goes_to_the_others_quality() {
        let mut app = mosaic_app(4, "480p");
        app.focused = 2;
        assert_eq!(app.main_tile_idx(), None);
        for idx in 0..4 {
            assert_eq!(app.role_quality_of(idx), "480p", "recuadro {idx}");
        }
        assert_eq!(app.others_menu_tile(), Some(2), "el seleccionado");

        // Con el principal grande arriba, ése (el primero) a la preferida.
        app.cfg.mosaic_featured = true;
        assert_eq!(app.main_tile_idx(), Some(0));
        assert_eq!(app.role_quality_of(0), "best");
        assert_eq!(app.role_quality_of(2), "480p");
        assert_eq!(app.others_menu_tile(), Some(0), "el principal");

        // Una manual manda sobre su papel.
        app.tiles[0].manual_quality = Some("720p60".into());
        assert_eq!(app.role_quality_of(0), "720p60");

        // «Ver solo este»: ese a la preferida y nada de «Calidad de los demás».
        app.cfg.mosaic_featured = false;
        app.tiles[0].manual_quality = None;
        app.solo = Some(app.tiles[3].id);
        assert_eq!(app.main_tile_idx(), Some(3));
        assert_eq!(app.role_quality_of(3), "best");
        assert_eq!(app.others_menu_tile(), None);

        // Un solo directo: a la preferida.
        let single = mosaic_app(1, "best");
        assert_eq!(single.main_tile_idx(), Some(0));
        assert_eq!(single.role_quality_of(0), "best");
        assert_eq!(single.others_menu_tile(), None);
    }

    #[test]
    fn changing_the_selected_tile_in_grid_reloads_nothing() {
        let mut app = mosaic_app(4, "480p");
        let _ = draw_frame(&mut app, 0.0, vec![]);
        app.focus_tile(2);
        let _ = draw_frame(&mut app, 0.1, vec![]);
        app.focus_tile(1);
        let _ = draw_frame(&mut app, 0.2, vec![]);
        assert_eq!(reloaded(&app), [false; 4], "ningún recuadro se recarga");
        assert!(app.tiles.iter().all(|t| t.quality == "480p"));
        assert!(app.swaps.active.is_empty() && app.swaps.scheduler.queued_len() == 0);
    }

    #[test]
    fn a_new_main_goes_up_and_the_old_one_down_once_and_the_rest_stay() {
        let mut app = mosaic_app(4, "480p");
        app.cfg.mosaic_featured = true;
        app.tiles[0].quality = "best".into();
        let _ = draw_frame(&mut app, 0.0, vec![]);
        assert_eq!(reloaded(&app), [false; 4]);

        // «Poner en principal» el tercero: pasa al primer puesto y el anterior al suyo.
        app.make_main(2);
        let _ = draw_frame(&mut app, 0.1, vec![]);
        assert_eq!(reloaded(&app), [true, false, true, false], "sólo esos dos");
        assert_eq!(app.role_quality_of(0), "best", "el nuevo principal sube");
        assert_eq!(app.role_quality_of(2), "480p", "el anterior baja");

        // Hechas las recargas, otro fotograma sin cambios no vuelve a recargar nada.
        finish_reloads(&mut app);
        let _ = draw_frame(&mut app, 0.2, vec![]);
        assert_eq!(reloaded(&app), [false; 4]);
    }

    #[test]
    fn switching_between_grid_and_featured_moves_only_the_first_tile() {
        let mut app = mosaic_app(3, "480p");
        let _ = draw_frame(&mut app, 0.0, vec![]);
        app.tile_action(0, TileAction::Feature);
        let _ = draw_frame(&mut app, 0.1, vec![]);
        assert!(app.cfg.mosaic_featured);
        assert_eq!(reloaded(&app), [true, false, false]);
        assert_eq!(app.role_quality_of(0), "best");

        finish_reloads(&mut app);
        app.tile_action(0, TileAction::Feature);
        let _ = draw_frame(&mut app, 0.2, vec![]);
        assert!(!app.cfg.mosaic_featured);
        assert_eq!(reloaded(&app), [true, false, false]);
        assert_eq!(
            app.role_quality_of(0),
            "480p",
            "en cuadrícula vuelve a la de los demás"
        );
    }

    #[test]
    fn others_quality_is_saved_and_applies_at_once_to_automatic_tiles_only() {
        let mut app = mosaic_app(3, "480p");
        app.tiles[1].manual_quality = Some("720p60".into());
        app.tiles[1].quality = "720p60".into();
        app.cfg_dirty = false;
        app.tile_action(2, TileAction::SecondaryQuality("360p"));
        assert_eq!(app.cfg.secondary_quality, "360p");
        assert!(app.cfg_dirty, "se guarda como en Ajustes");
        assert_eq!(reloaded(&app), [true, false, true], "la manual se queda");
        assert_eq!(app.role_quality_of(0), "360p");
        assert_eq!(app.role_quality_of(1), "720p60");
    }

    #[test]
    fn closing_down_to_one_tile_or_entering_solo_goes_to_the_preferred_quality() {
        let mut app = mosaic_app(2, "480p");
        app.close_tile(1);
        assert_eq!(app.tiles.len(), 1);
        assert_eq!(reloaded(&app), [true]);
        assert_eq!(app.role_quality_of(0), "best");

        // Respeta la manual y el modo escucha al pasar de 2 a 1, sin recargar.
        let mut manual = mosaic_app(2, "720p60");
        manual.tiles[0].manual_quality = Some("720p60".into());
        manual.close_tile(1);
        assert_eq!(manual.tiles[0].quality, "720p60");
        assert_eq!(manual.tiles[0].status, TileStatus::Playing);
        let mut audio = mosaic_app(2, modes::AUDIO_ONLY);
        audio.close_tile(1);
        assert_eq!(audio.tiles[0].quality, modes::AUDIO_ONLY);
        assert_eq!(audio.tiles[0].status, TileStatus::Playing);

        // «Ver solo este» sube el que se ve; al volver a la cuadrícula baja otra vez.
        let mut solo = mosaic_app(2, "480p");
        solo.show_only(1);
        assert_eq!(solo.solo_idx(), Some(0));
        assert_eq!(reloaded(&solo), [true, false]);
        assert_eq!(solo.role_quality_of(0), "best");
        finish_reloads(&mut solo);
        let _ = draw_frame(&mut solo, 0.0, vec![]);
        solo.back_to_mosaic();
        let _ = draw_frame(&mut solo, 0.1, vec![]);
        assert_eq!(reloaded(&solo), [true, false]);
        assert_eq!(solo.role_quality_of(0), "480p");
    }

    #[test]
    fn manual_auto_and_battery_cap_work_with_roles() {
        let mut app = mosaic_app(1, "720p60");
        app.cfg.secondary_quality = "720p60".into();
        app.power.on_battery = true;

        // Con batería, subir de 720p60 a `best` se queda en 720p60: 0 recargas y guarda `battery_prev`.
        assert!(!app.requality_for_role(0));
        assert_eq!(app.tiles[0].quality, "720p60");
        assert_eq!(app.tiles[0].battery_prev.as_deref(), Some("best"));

        // Fijar 480p a mano: ya suena, así que la regla no la cambia.
        app.set_manual_quality(0, "480p");
        assert_eq!(app.tiles[0].manual_quality.as_deref(), Some("480p"));
        app.tiles[0].quality = "480p".into();
        app.tiles[0].battery_prev = None;
        assert!(!app.requality_for_role(0));

        // Volver a Automática: `best` vuelve a limitarse a 720p60.
        app.set_auto_quality(0);
        assert_eq!(app.tiles[0].manual_quality, None);
        assert_eq!(app.tiles[0].battery_prev.as_deref(), Some("best"));
    }

    #[test]
    fn multichannel_startup_starts_every_tile_at_the_others_quality_without_reload() {
        let mut app = mosaic_app(2, "best");
        for t in &mut app.tiles {
            t.pending_start = true;
            t.epoch = 0;
        }
        let _ = draw_frame(&mut app, 0.0, vec![]);
        assert!(
            app.tiles.iter().all(|t| !t.pending_start),
            "draw_tiles debe lanzar los recuadros pendientes en la primera pasada"
        );
        assert_eq!(app.tiles[0].quality, "480p");
        assert_eq!(app.tiles[1].quality, "480p");

        // Reaplicar los papeles después no recarga nada.
        app.apply_roles();
        let _ = draw_frame(&mut app, 0.1, vec![]);
        assert!(app.tiles.iter().all(|t| t.quality == "480p"));
        assert_eq!(app.swaps.active.len(), 0);
        assert_eq!(app.swaps.scheduler.queued_len(), 0);
    }

    /// Centro del botón de calidad de la cabecera del recuadro `idx` («480p ▾»), buscado en lo
    /// que se pinta, con su menú cerrado.
    fn header_button_center(app: &mut App, time: f64, idx: usize) -> egui::Pos2 {
        let ctx = app.bridge.ctx.clone();
        let size = egui::vec2(1584.0, 861.0);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(time),
            ..Default::default()
        };
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(1584.0, 700.0));
        let mut out = ctx.run_ui(input, |ui| app.draw_tiles(ui, area));
        out.textures_delta.clear();
        let t = &app.tiles[idx];
        let label = format!(
            "{} ▾",
            controls::seen_quality_label(&t.quality, &t.qualities)
        );
        let n = app.tiles.len();
        let cells = if app.cfg.mosaic_featured {
            featured_cells(area, n)
        } else {
            tile_cells(area, n)
        };
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(egui::Shape::Text(t.clone()).visual_bounding_rect())
                }
                _ => None,
            })
            .find(|r| cells[idx].contains(r.center()))
            .map(|r| r.center())
            .expect("botón de calidad en la cabecera")
    }

    fn click(pos: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![egui::Event::PointerMoved(pos), button(true), button(false)]
    }

    /// Abre con un clic el menú de calidad del recuadro `idx` y deja pasar unos fotogramas;
    /// devuelve los textos del último.
    fn open_header_menu(app: &mut App, idx: usize) -> Vec<String> {
        let _ = draw_frame(app, 0.0, vec![]);
        let pos = header_button_center(app, 0.05, idx);
        let _ = draw_frame(app, 0.1, click(pos));
        let mut texts = Vec::new();
        for step in 2..8 {
            texts = draw_frame(app, f64::from(step) * 0.1, vec![]);
            assert!(
                quality_menu::is_open(&app.bridge.ctx, idx),
                "el menú del recuadro {idx} se cerró solo en el fotograma {step}"
            );
        }
        texts
    }

    #[test]
    fn header_menu_stays_open_and_only_one_tile_offers_the_others_quality() {
        // Cuadrícula: sólo el seleccionado (el del borde morado).
        let mut app = mosaic_app(4, "480p");
        app.focused = 2;
        let texts = open_header_menu(&mut app, 2);
        assert!(
            texts.iter().any(|t| t == "CALIDAD DE LOS DEMÁS"),
            "{texts:?}"
        );
        let mut app = mosaic_app(4, "480p");
        app.focused = 2;
        let texts = open_header_menu(&mut app, 1);
        assert!(texts.iter().any(|t| t == "Automática"), "{texts:?}");
        assert!(
            !texts.iter().any(|t| t == "CALIDAD DE LOS DEMÁS"),
            "{texts:?}"
        );

        // Modo principal: sólo el grande, aunque el foco lo tenga otro.
        let mut app = mosaic_app(4, "480p");
        app.cfg.mosaic_featured = true;
        app.tiles[0].quality = "best".into();
        app.focused = 3;
        let texts = open_header_menu(&mut app, 0);
        assert!(
            texts.iter().any(|t| t == "CALIDAD DE LOS DEMÁS"),
            "{texts:?}"
        );
        let mut app = mosaic_app(4, "480p");
        app.cfg.mosaic_featured = true;
        app.tiles[0].quality = "best".into();
        let texts = open_header_menu(&mut app, 3);
        assert!(
            !texts.iter().any(|t| t == "CALIDAD DE LOS DEMÁS"),
            "{texts:?}"
        );
    }

    #[test]
    fn header_menu_of_a_video_offers_the_best_quality_but_not_the_role_rule() {
        let mut app = mosaic_app(2, "480p");
        app.tiles[1].source = Some(Source::Vod {
            id: "v1".into(),
            login: "canal2".into(),
            title: "VOD".into(),
        });
        let texts = open_header_menu(&mut app, 1);
        assert!(texts.iter().any(|t| t == "Automática (mejor)"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "Automática"), "{texts:?}");
    }

    #[test]
    fn header_button_shows_the_quality_that_is_seen_not_the_missing_preferred_one() {
        // Como lofigirl: pide 1080p60 pero el directo sólo da 1080p, y eso es lo que se ve.
        let mut app = mosaic_app(2, "1080p60");
        app.tiles[0].qualities = ["1080p", "720p30", "480p30", "160p30", "audio_only"]
            .map(String::from)
            .to_vec();
        let texts = draw_frame(&mut app, 0.0, vec![]);
        assert!(texts.iter().any(|t| t == "1080p ▾"), "{texts:?}");
        // El otro recuadro sí tiene 1080p60: sin cambios.
        assert!(texts.iter().any(|t| t == "1080p60 ▾"), "{texts:?}");
        assert_eq!(
            texts.iter().filter(|t| t.ends_with(" ▾")).count(),
            2,
            "{texts:?}"
        );
    }
}
