//! Mini reproductor flotante: sigue sonando mientras se navega por otras páginas. Se mueve
//! arrastrando la cabecera y se cambia de tamaño con la esquina inferior derecha; la
//! posición y el ancho se guardan.

use eframe::egui::{self, RichText, Sense};

use super::ad_notice::paint_centered;
use super::tile::TileStatus;
use super::{App, Page, style};
use crate::config::{MINI_MAX_W, MINI_MIN_W};

const HEADER_H: f32 = 28.0;
const GAP: f32 = 6.0;
/// Márgenes del marco: el inferior es mayor para que el asa de tamaño no quede bajo el vídeo
/// (la ventana de mpv tapa todo lo que dibuja egui debajo de ella).
const MARGIN: f32 = 10.0;
const MARGIN_BOTTOM: f32 = 16.0;
const GRIP: f32 = 14.0;
/// Separación con los bordes de la ventana y alto de la barra superior.
const EDGE: f32 = 16.0;
const TOP_BAR_H: f32 = 50.0;

impl App {
    pub(super) fn draw_floating_mini(&mut self, ctx: &egui::Context) {
        self.mini_rect = None;
        if self.tiles.is_empty() || self.page == Page::Watch {
            return;
        }
        let Some(tile) = self.tiles.get(self.focused.min(self.tiles.len() - 1)) else {
            return;
        };
        if !mini_shows_tile(&tile.status) {
            return;
        }
        let screen = ctx.content_rect();
        let width = mini_width(self.cfg.mini_width, screen.size());
        let size = outer_size(width);
        let default = egui::pos2(
            screen.right() - size.x - EDGE,
            screen.bottom() - size.y - EDGE,
        );
        let wanted = self
            .cfg
            .mini_pos
            .map_or(default, |p| egui::pos2(p[0], p[1]));
        let pos = clamp_pos(wanted, size, screen);
        let mut moved = egui::Vec2::ZERO;
        let mut grown = 0.0;
        egui::Area::new(egui::Id::unique("floating_mini"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(style::surface())
                    .stroke(egui::Stroke::new(1.0, style::border_hi()))
                    .corner_radius(style::R_CARD)
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin {
                        left: MARGIN as i8,
                        right: MARGIN as i8,
                        top: MARGIN as i8,
                        bottom: MARGIN_BOTTOM as i8,
                    })
                    .show(ui, |ui| {
                        ui.set_width(width);
                        moved = self.draw_mini(ui);
                    });
                grown = resize_grip(ui, frame.response.rect);
            });
        if moved != egui::Vec2::ZERO {
            let p = clamp_pos(pos + moved, size, screen);
            self.cfg.mini_pos = Some([p.x, p.y]);
            self.mark_dirty();
        }
        if grown != 0.0 {
            self.cfg.mini_width = mini_width(width + grown, screen.size());
            self.mark_dirty();
        }
    }

    /// Cabecera (asa para arrastrar, nombre y botones) y el hueco del vídeo. Devuelve cuánto
    /// se ha arrastrado la cabecera en este fotograma.
    fn draw_mini(&mut self, ui: &mut egui::Ui) -> egui::Vec2 {
        let idx = self.focused.min(self.tiles.len() - 1);
        let label = self.tiles[idx].label();
        let paused = self.tiles[idx].props().pause;
        let (mut close, mut back, mut pause) = (false, false, false);
        // La zona de arrastre se registra antes que los botones para que éstos queden encima.
        let header =
            egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), HEADER_H));
        let drag = ui.interact(header, egui::Id::unique("mini_drag"), Sense::drag());
        if drag.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        ui.allocate_ui_with_layout(
            header.size(),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(RichText::new("⠿").color(style::TEXT_FAINT));
                ui.label(RichText::new(&label).family(style::bold()).size(13.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.small_button("✕").on_hover_text("Cerrar").clicked();
                    back = ui
                        .small_button("⤢")
                        .on_hover_text("Volver al reproductor")
                        .clicked();
                    pause = ui.small_button(if paused { "▶" } else { "⏸" }).clicked();
                });
            },
        );
        ui.add_space(GAP);
        let w = ui.available_width();
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(w, (w * 9.0 / 16.0).round()), Sense::click());
        let audio_only =
            mini_is_audio_only(&self.tiles[idx].status, Self::shows_video(&self.tiles[idx]));
        ui.painter().rect_filled(rect, 4, egui::Color32::BLACK);
        let ad = self.tiles[idx].ad_notice();
        if audio_only {
            let center = rect.center();
            ui.painter().text(
                egui::pos2(center.x, center.y + 6.0),
                egui::Align2::CENTER_BOTTOM,
                "🎧\u{FE0E}",
                egui::FontId::proportional(32.0),
                style::TEXT,
            );
            ui.painter().text(
                egui::pos2(center.x, center.y + 12.0),
                egui::Align2::CENTER_TOP,
                "Sólo audio",
                egui::FontId::proportional(14.0),
                style::TEXT_DIM,
            );
            if let Some(ad) = &ad {
                let top = egui::pos2(rect.left(), center.y + 30.0);
                let below = egui::Rect::from_min_max(top, rect.max);
                paint_centered(ui.painter(), below, ad, 11.0, style::TEXT_DIM);
            }
        } else {
            let text = ad.as_deref().unwrap_or("…");
            paint_centered(ui.painter(), rect, text, 14.0, style::TEXT_DIM);
        }
        self.mini_rect = Some(rect);
        if resp.clicked() || drag.double_clicked() {
            back = true;
        }
        if close {
            self.close_tile(idx);
        } else if back {
            self.navigate(Page::Watch);
        } else if pause {
            let ctx = ui.ctx().clone();
            self.player_key(Some(idx), "space", &ctx);
        }
        drag.drag_delta()
    }
}

/// Asa de la esquina inferior derecha. Devuelve cuánto debe crecer el ancho.
fn resize_grip(ui: &mut egui::Ui, frame: egui::Rect) -> f32 {
    let rect = egui::Rect::from_min_max(
        frame.right_bottom() - egui::vec2(GRIP, GRIP),
        frame.right_bottom(),
    );
    let r = ui
        .interact(rect, egui::Id::unique("mini_grip"), Sense::drag())
        .on_hover_text("Arrastra para cambiar el tamaño");
    let active = r.hovered() || r.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
    }
    let color = if active {
        style::accent_soft()
    } else {
        style::TEXT_FAINT
    };
    let stroke = egui::Stroke::new(1.5, color);
    let c = rect.right_bottom() - egui::vec2(4.0, 4.0);
    for k in [4.0, 8.0] {
        ui.painter()
            .line_segment([c - egui::vec2(k, 0.0), c - egui::vec2(0.0, k)], stroke);
    }
    if !r.dragged() {
        return 0.0;
    }
    // Arrastrar en diagonal: manda el eje que más se mueve (el alto se pasa a ancho 16:9).
    let d = r.drag_delta();
    if d.x.abs() >= d.y.abs() * 16.0 / 9.0 {
        d.x
    } else {
        d.y * 16.0 / 9.0
    }
}

/// Ancho del vídeo: el guardado, limitado a lo que cabe en la ventana.
fn mini_width(wanted: f32, screen: egui::Vec2) -> f32 {
    let by_height = (screen.y - TOP_BAR_H - 2.0 * EDGE - chrome_h()) * 16.0 / 9.0;
    let max = MINI_MAX_W
        .min(screen.x * 0.7)
        .min(by_height)
        .max(MINI_MIN_W * 0.75);
    wanted.clamp(MINI_MIN_W.min(max), max).round()
}

/// Alto de todo lo que no es vídeo: cabecera, separación y márgenes.
fn chrome_h() -> f32 {
    HEADER_H + GAP + MARGIN + MARGIN_BOTTOM
}

fn outer_size(width: f32) -> egui::Vec2 {
    egui::vec2(
        width + 2.0 * MARGIN,
        (width * 9.0 / 16.0).round() + chrome_h(),
    )
}

/// Mantiene el mini reproductor dentro de la ventana y por debajo de la barra superior.
fn clamp_pos(pos: egui::Pos2, size: egui::Vec2, screen: egui::Rect) -> egui::Pos2 {
    let min = egui::pos2(screen.left() + 4.0, screen.top() + TOP_BAR_H + 4.0);
    let max = egui::pos2(
        (screen.right() - size.x - 4.0).max(min.x),
        (screen.bottom() - size.y - 4.0).max(min.y),
    );
    egui::pos2(pos.x.clamp(min.x, max.x), pos.y.clamp(min.y, max.y))
}

/// Decide si el mini reproductor flotante debe mostrarse para el estado del directo enfocado.
fn mini_shows_tile(status: &TileStatus) -> bool {
    match status {
        TileStatus::Starting | TileStatus::Playing => true,
        TileStatus::Idle | TileStatus::Offline | TileStatus::Ended | TileStatus::Error(_) => false,
    }
}

/// Decide si el mini reproductor debe mostrar el indicador de sólo audio en vez del vídeo.
fn mini_is_audio_only(status: &TileStatus, shows_video: bool) -> bool {
    match status {
        TileStatus::Playing => !shows_video,
        TileStatus::Idle
        | TileStatus::Starting
        | TileStatus::Offline
        | TileStatus::Ended
        | TileStatus::Error(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_shows_tile_only_when_starting_or_playing() {
        assert!(!mini_shows_tile(&TileStatus::Idle));
        assert!(mini_shows_tile(&TileStatus::Starting));
        assert!(mini_shows_tile(&TileStatus::Playing));
        assert!(!mini_shows_tile(&TileStatus::Offline));
        assert!(!mini_shows_tile(&TileStatus::Ended));
        assert!(!mini_shows_tile(&TileStatus::Error("fallo de red".into())));
    }

    #[test]
    fn mini_is_audio_only_only_when_playing_without_video() {
        let cases = [
            (TileStatus::Idle, false, false),
            (TileStatus::Idle, true, false),
            (TileStatus::Starting, false, false),
            (TileStatus::Starting, true, false),
            (TileStatus::Playing, false, true),
            (TileStatus::Playing, true, false),
            (TileStatus::Offline, false, false),
            (TileStatus::Offline, true, false),
            (TileStatus::Ended, false, false),
            (TileStatus::Ended, true, false),
            (TileStatus::Error("fallo de red".into()), false, false),
            (TileStatus::Error("fallo de red".into()), true, false),
        ];
        for (status, shows_video, want) in cases {
            assert_eq!(
                mini_is_audio_only(&status, shows_video),
                want,
                "status={status:?}, shows_video={shows_video}"
            );
        }
    }

    #[test]
    fn width_respects_saved_value_and_window_limits() {
        let big = egui::vec2(1920.0, 1040.0);
        assert_eq!(mini_width(384.0, big), 384.0);
        assert_eq!(mini_width(5000.0, big), MINI_MAX_W);
        assert_eq!(mini_width(10.0, big), MINI_MIN_W);
        // En una ventana baja manda el alto: el vídeo y su marco caben bajo la barra.
        let low = egui::vec2(1280.0, 420.0);
        let w = mini_width(900.0, low);
        assert!(
            outer_size(w).y <= 420.0 - TOP_BAR_H - 2.0 * EDGE + 1.0,
            "{w}"
        );
    }

    #[test]
    fn position_stays_inside_the_window() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
        let size = outer_size(384.0);
        let p = clamp_pos(egui::pos2(5000.0, -300.0), size, screen);
        assert!(p.x + size.x <= 1280.0 && p.y >= TOP_BAR_H);
        let inside = egui::pos2(300.0, 300.0);
        assert_eq!(clamp_pos(inside, size, screen), inside);
    }
}
