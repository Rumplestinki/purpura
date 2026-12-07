//! Dibujo de las vistas del reproductor: vista principal, pantalla completa, modo flotante, estado e información.

use eframe::egui::{self, Color32, RichText, Sense};

use super::mosaic::TileAction;
use super::tile::{Tile, TileStatus};
use super::{App, layout, style, widgets};

impl App {
    pub(super) fn page_empty_watch(&mut self, ui: &mut egui::Ui) {
        widgets::section_title(ui, "Nada en reproducción");
        ui.label(widgets::dim(
            "Abre un canal desde la barra lateral o la página de inicio.",
        ));
    }

    /// Dibuja `add` dentro de `rect` con fondo propio. Se usa en lugar de paneles anidados
    /// porque egui 0.38 coloca mal los paneles inferiores dentro de otro panel.
    pub(super) fn strip(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        fill: Color32,
        margin: egui::Vec2,
        add: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        ui.painter().rect_filled(rect, 0, fill);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(margin))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(rect);
        add(self, &mut child);
    }

    pub(super) fn draw_watch(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        // En modo cine no hay franja de información: todo el sitio es para el vídeo.
        let theater = self.theater_active();
        let overlay = self.overlay_controls_active(focused);
        let controls_h = if overlay { 0.0 } else { layout::CONTROLS_H };
        let info_h = if theater { 0.0 } else { layout::INFO_H };
        let about_fits = layout::about_height_for(full.height(), !overlay);
        let about_h = about_fits.filter(|_| self.cfg.about_open && !theater);
        let login = self
            .tiles
            .get(focused)
            .and_then(|t| t.source.as_ref())
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        let video_room = full.height() - info_h - controls_h - about_h.unwrap_or(0.0);
        // Un solo vídeo más estrecho que la zona: la información va justo debajo, sin franjas.
        let spare = match (theater, self.tiles.as_slice()) {
            (false, [t]) => {
                let aspect = t
                    .props()
                    .video
                    .filter(|(w, h)| *w > 0 && *h > 0)
                    .map_or(16.0 / 9.0, |(w, h)| w as f32 / h as f32);
                layout::spare_below_video(full.width(), video_room, aspect)
            }
            _ => 0.0,
        };
        let row = |top: f32, h: f32| {
            egui::Rect::from_min_size(egui::pos2(full.left(), top), egui::vec2(full.width(), h))
        };
        let area = row(full.top(), video_room - spare);
        let info_top = if overlay {
            area.bottom()
        } else {
            let controls_rect = row(area.bottom(), layout::CONTROLS_H);
            self.strip(
                ui,
                controls_rect,
                style::panel(),
                egui::vec2(8.0, 4.0),
                |a, ui| a.draw_controls(ui, focused),
            );
            controls_rect.bottom()
        };
        let info_rect = row(info_top, info_h);
        // «Acerca de» aprovecha también el hueco que sobra bajo el vídeo.
        let about_rect = egui::Rect::from_min_max(
            egui::pos2(full.left(), info_rect.bottom()),
            full.right_bottom(),
        );
        if info_h > 0.0 {
            self.strip(
                ui,
                info_rect,
                style::panel(),
                egui::vec2(12.0, 8.0),
                |a, ui| a.draw_info(ui, focused, about_fits.is_some()),
            );
        }
        if about_h.is_some() && !login.is_empty() {
            self.strip(
                ui,
                about_rect,
                style::bg(),
                egui::vec2(16.0, 12.0),
                |a, ui| a.draw_about_strip(ui, &login),
            );
            ui.painter().hline(
                about_rect.x_range(),
                about_rect.top(),
                egui::Stroke::new(1.0, style::border()),
            );
        }
        ui.painter().rect_filled(area, 0, Color32::BLACK);
        self.draw_tiles(ui, area);
        self.end_placement();
        if overlay {
            let ctx = ui.ctx().clone();
            self.sync_video_overlay(&ctx, focused);
        } else {
            self.suspend_video_overlay();
        }
    }

    pub(super) fn draw_fullscreen(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let overlay = self.overlay_controls_active(focused);
        let area = if overlay {
            full
        } else {
            let (area, controls_rect) =
                full.split_top_bottom_at_y(full.bottom() - layout::CONTROLS_H);
            self.strip(
                ui,
                controls_rect,
                Color32::from_rgb(8, 8, 10),
                egui::vec2(8.0, 4.0),
                |a, ui| a.draw_controls(ui, focused),
            );
            area
        };
        ui.painter().rect_filled(area, 0, Color32::BLACK);
        self.draw_tiles(ui, area);
        self.end_placement();
        if overlay {
            let ctx = ui.ctx().clone();
            self.sync_video_overlay(&ctx, focused);
        } else {
            self.suspend_video_overlay();
        }
    }

    pub(super) fn draw_pip(&mut self, ui: &mut egui::Ui) {
        self.suspend_video_overlay();
        self.begin_placement();
        let ctx = ui.ctx().clone();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        egui::Panel::top("pip_bar")
            .exact_size(26.0)
            .frame(
                egui::Frame::new()
                    .fill(style::panel())
                    .inner_margin(egui::Margin::symmetric(6, 2)),
            )
            .show(ui, |ui| {
                let bar = ui.max_rect();
                let drag = ui.interact(bar, egui::Id::unique("pip_drag"), Sense::click_and_drag());
                if drag.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    self.toggle_pip(&ctx);
                }
                ui.horizontal_centered(|ui| {
                    let label = self
                        .tiles
                        .get(focused)
                        .map(|t| t.label())
                        .unwrap_or_default();
                    ui.label(RichText::new(label).family(style::bold()).size(12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("✕")
                            .on_hover_text("Cerrar reproductor")
                            .clicked()
                        {
                            self.toggle_pip(&ctx);
                            self.close_tile(focused);
                        }
                        if ui
                            .small_button("⤢")
                            .on_hover_text("Salir del modo flotante (P)")
                            .clicked()
                        {
                            self.toggle_pip(&ctx);
                        }
                        let p = self
                            .tiles
                            .get(focused)
                            .map(|t| t.props())
                            .unwrap_or_default();
                        if ui.small_button(if p.mute { "🔇" } else { "🔊" }).clicked() {
                            self.player_key(Some(focused), "m", &ctx);
                        }
                        if ui.small_button(if p.pause { "▶" } else { "⏸" }).clicked() {
                            self.player_key(Some(focused), "space", &ctx);
                        }
                    });
                });
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            ui.allocate_rect(area, Sense::hover());
            ui.painter().rect_filled(area, 0, Color32::BLACK);
            if let Some(t) = self.tiles.get(focused) {
                if Self::shows_video(t) {
                    let ppp = ui.ctx().pixels_per_point();
                    self.place(focused, area, ppp);
                } else {
                    let status = status_text(t);
                    ui.painter().text(
                        area.center(),
                        egui::Align2::CENTER_CENTER,
                        status,
                        egui::FontId::proportional(14.0),
                        style::TEXT_DIM,
                    );
                }
            }
        });
        self.end_placement();
    }

    pub(super) fn draw_status(
        &self,
        ui: &mut egui::Ui,
        i: usize,
        rect: egui::Rect,
        action: &mut Option<(usize, TileAction)>,
    ) {
        let t = &self.tiles[i];
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        // Textos no seleccionables: así no se quedan los clics de la zona (en el mosaico, un
        // doble clic sobre un directo que está cargando debe llegar a la zona del vídeo).
        child.style_mut().interaction.selectable_labels = false;
        child.add_space((rect.height() / 2.0 - 40.0).max(4.0));
        match &t.status {
            TileStatus::Starting | TileStatus::Idle => {
                widgets::loading(&mut child);
                child.label(widgets::dim(format!("Conectando con {}…", t.label())));
            }
            TileStatus::Playing => {
                if t.props().video.is_none() || !t.props().vid_on {
                    child.label(RichText::new("🎧").size(32.0));
                    child.label(widgets::dim("Sólo audio"));
                } else {
                    widgets::loading(&mut child);
                }
            }
            TileStatus::Offline => {
                child.label(
                    RichText::new(format!("{} no está en directo", t.label()))
                        .size(16.0)
                        .family(style::bold()),
                );
                child.horizontal(|ui| {
                    ui.add_space((rect.width() / 2.0 - 110.0).max(0.0));
                    if ui.button("Ver canal y vídeos").clicked() {
                        *action = Some((i, TileAction::Channel));
                    }
                    if ui.button("Reintentar").clicked() {
                        *action = Some((i, TileAction::Retry));
                    }
                });
            }
            TileStatus::Ended => {
                child.label(
                    RichText::new("El directo terminó o se cortó")
                        .size(16.0)
                        .family(style::bold()),
                );
                if child.button("Reintentar").clicked() {
                    *action = Some((i, TileAction::Retry));
                }
            }
            TileStatus::Error(e) => {
                child.label(
                    RichText::new("No se pudo reproducir")
                        .size(16.0)
                        .family(style::bold())
                        .color(style::WARN),
                );
                child.add(egui::Label::new(widgets::dim(e.as_str())).wrap());
                if child.button("Reintentar").clicked() {
                    *action = Some((i, TileAction::Retry));
                }
            }
        }
    }
}

fn status_text(t: &Tile) -> String {
    match &t.status {
        TileStatus::Starting | TileStatus::Idle => "Conectando…".into(),
        TileStatus::Playing => "Sólo audio".into(),
        TileStatus::Offline => "No está en directo".into(),
        TileStatus::Ended => "El directo terminó".into(),
        TileStatus::Error(_) => "Error de reproducción".into(),
    }
}
