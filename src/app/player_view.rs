//! Dibujo de las vistas del reproductor: vista principal, pantalla completa, modo flotante, estado e información.

use eframe::egui::{self, Color32, RichText, Sense};

use super::ad_notice::paint_centered;
use super::mosaic::TileAction;
use super::stream_info_bar::INFO_MARGIN;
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
        let overlay = self.overlay_controls_active(focused);
        let about_fits = layout::about_height_for(full.height(), !overlay);
        let login = self.tile_login(focused);
        let parts = layout::WatchParts {
            // En modo cine no hay franja de información: todo el sitio es para el vídeo.
            theater: self.theater_active(),
            fixed_controls: !overlay,
            about: about_fits.filter(|_| self.cfg.about_open && !login.is_empty()),
            aspect: self.single_video_aspect(),
        };
        let split = layout::WatchSplit::compute(full.width(), full.height(), parts);
        let area = egui::Rect::from_min_size(full.min, egui::vec2(full.width(), split.video));
        self.draw_below_video(ui, area, split, focused, about_fits.is_some(), &login);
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

    /// Bajo `area` (la zona del vídeo) y con los altos de `split`: la barra fija de controles,
    /// la franja de información y «Acerca de».
    fn draw_below_video(
        &mut self,
        ui: &mut egui::Ui,
        area: egui::Rect,
        split: layout::WatchSplit,
        focused: usize,
        about_fits: bool,
        login: &str,
    ) {
        let row = |top: f32, h: f32| {
            egui::Rect::from_min_size(egui::pos2(area.left(), top), egui::vec2(area.width(), h))
        };
        let controls = row(area.bottom(), split.controls);
        let info = row(controls.bottom(), split.info);
        let about = row(info.bottom(), split.about);
        if split.controls > 0.0 {
            self.strip(
                ui,
                controls,
                style::panel(),
                egui::vec2(8.0, 4.0),
                |a, ui| a.draw_controls(ui, focused),
            );
        }
        if split.info > 0.0 {
            self.strip(ui, info, style::panel(), INFO_MARGIN, |a, ui| {
                a.draw_info(ui, focused, about_fits)
            });
        }
        if split.about > 0.0 {
            self.strip(ui, about, style::bg(), egui::vec2(16.0, 12.0), |a, ui| {
                a.draw_about_strip(ui, login)
            });
            let stroke = egui::Stroke::new(1.0, style::border());
            ui.painter().hline(about.x_range(), about.top(), stroke);
        }
    }

    /// Canal del recuadro `idx` (vacío si no hay nada).
    fn tile_login(&self, idx: usize) -> String {
        self.tiles
            .get(idx)
            .and_then(|t| t.source.as_ref())
            .map(|s| s.login().to_string())
            .unwrap_or_default()
    }

    /// Proporción (ancho/alto) del vídeo cuando hay uno solo, 16:9 mientras no se sabe;
    /// `None` en el mosaico.
    fn single_video_aspect(&self) -> Option<f32> {
        let [t] = self.tiles.as_slice() else {
            return None;
        };
        let video = t.props().video.filter(|(w, h)| *w > 0 && *h > 0);
        Some(video.map_or(16.0 / 9.0, |(w, h)| w as f32 / h as f32))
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
                        if ui
                            .small_button(if p.mute {
                                "🔇\u{FE0E}"
                            } else {
                                "🔊\u{FE0E}"
                            })
                            .clicked()
                        {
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
                    let status = t.ad_notice().unwrap_or_else(|| status_text(t));
                    paint_centered(ui.painter(), area, &status, 14.0, style::TEXT_DIM);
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
                let text = t
                    .ad_notice()
                    .unwrap_or_else(|| format!("Conectando con {}…", t.label()));
                child.label(widgets::dim(text));
            }
            TileStatus::Playing => {
                if t.props().video.is_none() || !t.props().vid_on {
                    child.label(RichText::new("🎧\u{FE0E}").size(32.0));
                    child.label(widgets::dim("Sólo audio"));
                    if let Some(ad) = t.ad_notice() {
                        child.label(widgets::dim(ad));
                    }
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
