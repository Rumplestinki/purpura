//! Mosaico: varios directos a la vez.
//!
//! - Calidad según el foco: el que tiene el sonido y el chat va a la calidad preferida y los
//!   demás a la de «los demás», que se elige en Ajustes o en la fila de calidad.
//! - Sonido de más de un directo a la vez (🔊 en la cabecera de cada uno).
//! - Ver uno solo en grande (▢) y volver al mosaico (⊞ o Esc); los demás siguen sin imagen.
//! - Hasta 6 directos, repartidos en filas según la forma de la ventana, o con el principal
//!   grande arriba y los demás en una fila debajo.
//! - Recorte de las ventanas de vídeo bajo los menús y avisos de egui que caen encima (si no,
//!   la ventana nativa de mpv los taparía).

use std::time::Duration;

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

/// Calidad que toca al cambiar de puesto (`None`: dejarla). `current` es la calidad pedida
/// (antes del tope por batería). El modo escucha (sólo audio) se respeta.
pub(super) fn role_quality(
    current: &str,
    main: bool,
    preferred: &str,
    secondary: &str,
) -> Option<String> {
    if current == modes::AUDIO_ONLY {
        return None;
    }
    let want = if main { preferred } else { secondary };
    (current != want).then(|| want.to_string())
}

/// Decide si un directo debe recargarse al cambiar de papel y con qué calidad.
/// Recarga si cambia la calidad del papel, o si pasa a principal teniendo la caché en disco
/// desactivada (p. ej. misma calidad o `audio_only`) para activar el retroceso en disco.
pub(super) fn role_reload_quality(
    current_quality: &str,
    wants_high_quality: bool,
    preferred: &str,
    secondary: &str,
    current_disk_cache: bool,
    want_disk_cache: bool,
) -> Option<String> {
    if let Some(next) = role_quality(current_quality, wants_high_quality, preferred, secondary) {
        return Some(next);
    }
    (want_disk_cache && !current_disk_cache).then(|| current_quality.to_string())
}

/// Qué se pulsó en la cabecera o el estado de un reproductor del mosaico.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        t.set_muted(!t.extra_audio);
    }

    /// Ajusta la calidad de un reproductor del mosaico a su puesto (el 0 es el principal).
    /// ¿Va `idx` a tu calidad preferida? El que tiene el foco y, con el principal grande
    /// arriba, también ese (ocupa casi todo el área: a 480p se vería borroso).
    pub(super) fn wants_high_quality(&self, idx: usize) -> bool {
        idx == self.focused || (self.cfg.mosaic_featured && idx == 0 && self.tiles.len() > 1)
    }

    /// Calidad que toca a `idx` según su papel.
    pub(super) fn role_quality_of(&self, idx: usize) -> String {
        if self.wants_high_quality(idx) {
            self.cfg.preferred_quality.clone()
        } else {
            self.cfg.secondary_quality.clone()
        }
    }

    /// Recarga cada directo que no esté en la calidad de su papel (con foco o no).
    pub(super) fn apply_roles(&mut self) {
        for idx in 0..self.tiles.len() {
            self.requality_for_role(idx);
        }
    }

    pub(super) fn requality_for_role(&mut self, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        let Some(source @ Source::Live { .. }) = t.source.clone() else {
            return;
        };
        let current = t.battery_prev.clone().unwrap_or_else(|| t.quality.clone());
        let want = role_reload_quality(
            &current,
            self.wants_high_quality(idx),
            &self.cfg.preferred_quality,
            &self.cfg.secondary_quality,
            t.disk_cache,
            self.tile_wants_disk_cache(idx),
        );
        if let Some(q) = want {
            self.start_capped(idx, source, q, None);
        }
    }

    /// Mosaico con el principal grande arriba (o todos del mismo tamaño); se recuerda.
    fn set_featured(&mut self, on: bool) {
        self.cfg.mosaic_featured = on;
        self.mark_dirty();
        // El grande de arriba también va a la calidad preferida.
        self.apply_roles();
    }

    /// Nueva calidad para «los demás» del mosaico: se guarda y se aplica ya.
    pub(super) fn set_secondary_quality(&mut self, quality: &str) {
        self.cfg.secondary_quality = quality.to_string();
        self.mark_dirty();
        self.apply_roles();
    }

    /// Recorta las ventanas de vídeo bajo los menús, avisos y descripciones de egui que hay
    /// encima, para que se vean. Se llama después de dibujar todo.
    pub(super) fn cut_video_under_popups(&mut self, ctx: &egui::Context) {
        if self.tiles.is_empty() {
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
    }

    pub(super) fn tile_action(&mut self, i: usize, what: TileAction) {
        match what {
            TileAction::Focus => self.focus_tile(i),
            TileAction::Close => self.close_tile(i),
            TileAction::Solo => self.show_only(i),
            TileAction::BackToMosaic => self.back_to_mosaic(),
            TileAction::ToggleAudio => self.toggle_extra_audio(i),
            TileAction::Retry => self.retry(i),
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
        let focus_tip = "Dar a este directo el sonido, el chat y tu calidad preferida";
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
        if self.wants_high_quality(i) {
            widgets::tag(ui, &info.quality, style::TEXT_DIM, style::surface()).on_hover_text(
                "Con el sonido y el chat: tu calidad preferida y retroceso en directo (se \
                 cambia en ⚙)",
            );
            return;
        }
        let button = egui::Button::new(
            RichText::new(format!("{} ▾", info.quality))
                .size(11.0)
                .family(style::bold())
                .color(style::TEXT_DIM),
        )
        .fill(style::surface())
        .stroke(egui::Stroke::NONE)
        .corner_radius(style::R_TAG)
        .min_size(egui::vec2(0.0, 20.0));
        let (r, _) = egui::containers::menu::MenuButton::from_button(button)
            .ui(ui, |ui| self.quality_menu(ui, i, action));
        r.on_hover_text("Calidad de este directo: pulsa para verlo en calidad alta");
    }

    /// Menú de la calidad de un directo pequeño del mosaico.
    fn quality_menu(&self, ui: &mut egui::Ui, i: usize, action: &mut Option<(usize, TileAction)>) {
        ui.set_width(250.0);
        if ui.button("⬆ Ver este en calidad alta").clicked() {
            *action = Some((i, TileAction::Focus));
            ui.close();
        }
        ui.add(
            egui::Label::new(
                widgets::dim(
                    "Le da el sonido, el chat y tu calidad preferida (con retroceso en \
                     directo); el que los tiene ahora baja a la calidad de los demás.",
                )
                .size(11.0),
            )
            .wrap(),
        );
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
    fn promoting_and_demoting_change_quality_by_role() {
        // Pasa a principal: de la calidad de los demás a la preferida.
        assert_eq!(
            role_quality("480p", true, "best", "480p"),
            Some("best".into())
        );
        // Deja de ser principal: baja a la de los demás.
        assert_eq!(
            role_quality("best", false, "best", "480p"),
            Some("480p".into())
        );
        // Ya está en la que toca, o en modo escucha: no se recarga.
        assert_eq!(role_quality("480p", false, "best", "480p"), None);
        assert_eq!(role_quality("audio_only", true, "best", "480p"), None);
    }

    #[test]
    fn role_reload_forces_reload_only_when_promoted_without_disk_cache() {
        // Misma calidad pero promovido desde secundario sin caché en disco: recarga para activar retroceso.
        assert_eq!(
            role_reload_quality("best", true, "best", "best", false, true),
            Some("best".into())
        );
        // Modo escucha promovido a principal sin caché en disco: recarga conservando audio_only.
        assert_eq!(
            role_reload_quality("audio_only", true, "best", "480p", false, true),
            Some("audio_only".into())
        );
        // Misma calidad y misma caché en disco: no recarga.
        assert_eq!(
            role_reload_quality("best", true, "best", "best", true, true),
            None
        );
        // Degradado con misma calidad: no fuerza recarga innecesaria.
        assert_eq!(
            role_reload_quality("best", false, "best", "best", true, false),
            None
        );
        // Cambio normal de calidad: recarga con la nueva calidad.
        assert_eq!(
            role_reload_quality("480p", true, "best", "480p", false, true),
            Some("best".into())
        );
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
}
