//! Página «Siguiendo»: pestañas Resumen, En directo, Vídeos y Canales.

use eframe::egui::{self, RichText, Sense};

use super::browse::stream_card_click;
use super::widgets::{self, CardClick};
use super::{App, FollowingTab, Page, style};
use crate::helix;

/// Alto de una celda de canal en la rejilla de «Canales».
const CHANNEL_ROW_H: f32 = 64.0;

impl App {
    pub(super) fn page_following(&mut self, ui: &mut egui::Ui) {
        if !self.logged_in() {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    widgets::centered(ui, style::CONTENT_MAX_W, |ui| self.guest_hero(ui));
                });
            return;
        }
        widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
            ui.label(widgets::heading("Siguiendo", 28.0));
            ui.add_space(6.0);
            let mut tabs = widgets::TabGroup::new(egui::Id::unique("following_tabs"));
            ui.horizontal(|ui| {
                for (label, tab) in [
                    ("Resumen", FollowingTab::Summary),
                    ("En directo", FollowingTab::Live),
                    ("Vídeos", FollowingTab::Videos),
                    ("Canales", FollowingTab::Channels),
                ] {
                    if widgets::nav_tab(ui, &mut tabs, label, self.following_tab == tab, 15.0)
                        .clicked()
                    {
                        self.following_tab = tab;
                    }
                }
            });
            tabs.finish(ui);
        });
        ui.add_space(10.0);
        match self.following_tab {
            FollowingTab::Summary => self.following_summary(ui),
            FollowingTab::Live => self.following_live_tab(ui),
            FollowingTab::Videos => self.following_videos_tab(ui),
            FollowingTab::Channels => self.following_channels_tab(ui),
        }
    }

    /// «Resumen»: dos filas de directos con «Mostrar todo» y debajo el resto de secciones.
    fn following_summary(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    self.following_live_header(ui);
                    if self.followed_live.is_empty() {
                        widgets::empty_state(
                            ui,
                            "🌙\u{FE0E}",
                            "Ninguno de tus canales está en directo",
                            "Te avisaremos cuando empiecen. Mientras tanto, mira qué hay en Explorar.",
                        );
                    } else {
                        self.following_live_rows(ui, 2);
                    }
                    self.continue_watching(ui);
                    ui.add_space(18.0);
                    self.draw_following_recommended_section(ui);
                    ui.add_space(18.0);
                    self.draw_following_videos_section(ui);
                    ui.add_space(18.0);
                    self.draw_following_schedule_section(ui);
                    ui.add_space(12.0);
                });
            });
    }

    /// Cabecera de «Canales en directo» con el contador y el botón de actualizar.
    fn following_live_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(widgets::heading("Canales en directo", 22.0));
            widgets::tag(
                ui,
                &self.followed_live.len().to_string(),
                egui::Color32::WHITE,
                style::LIVE,
            );
            ui.label(widgets::dim("de los canales que sigues"));
            if ui
                .add(widgets::ghost_button("⟳", 15.0))
                .on_hover_text("Actualizar")
                .clicked()
            {
                self.poll_followed(true);
                self.refresh_visible_following_extra();
            }
        });
        if let Some(e) = &self.followed_error {
            ui.label(RichText::new(e).color(style::WARN));
        }
        ui.add_space(8.0);
    }

    /// Directos seguidos en una rejilla plegada a `rows` filas con «Mostrar todo».
    fn following_live_rows(&mut self, ui: &mut egui::Ui, rows: usize) {
        let live = self.followed_live.clone();
        let mut expanded = self.following_live_expanded;
        let mut open = None;
        let mut mosaic = None;
        widgets::expandable_grid_rows(
            ui,
            280.0,
            6,
            live.len(),
            usize::MAX,
            rows,
            "Mostrar todo ▾",
            &mut expanded,
            |ui, i, w| {
                let s = &live[i];
                let favorite = self.is_favorite(&s.user_login);
                match stream_card_click(ui, &mut self.images, &self.avatars, s, w, favorite) {
                    CardClick::Open => open = Some(s.user_login.clone()),
                    CardClick::Secondary => mosaic = Some(s.user_login.clone()),
                    CardClick::None => {}
                }
            },
        );
        self.following_live_expanded = expanded;
        self.handle_stream_card_actions(open, mosaic);
    }

    /// Pestaña «En directo»: todos los canales seguidos que están emitiendo.
    fn following_live_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    self.following_live_header(ui);
                    let live = self.followed_live.clone();
                    if live.is_empty() {
                        widgets::empty_state(
                            ui,
                            "🌙\u{FE0E}",
                            "Ninguno de tus canales está en directo",
                            "Te avisaremos cuando empiecen. Mientras tanto, mira qué hay en Explorar.",
                        );
                    } else {
                        self.stream_grid(ui, &live, true);
                    }
                });
            });
    }

    fn following_videos_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    self.draw_following_videos_section(ui);
                });
            });
    }

    /// Pestaña «Canales»: rejilla de seguidos como las tarjetas, virtualizada por filas.
    fn following_channels_tab(&mut self, ui: &mut egui::Ui) {
        if self.followed_ver == 0 {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    widgets::centered(ui, style::CONTENT_MAX_W, widgets::loading);
                });
            return;
        }
        if self.followed.is_empty() {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                        widgets::empty_state(
                            ui,
                            "👥\u{FE0E}",
                            "Aún no sigues a ningún canal",
                            "Los canales que sigas aparecerán aquí.",
                        );
                    });
                });
            return;
        }
        // Mismas columnas que las tarjetas, medidas sobre el ancho del contenido centrado.
        let page_w = ui.available_width();
        let content_w = page_w.min(style::CONTENT_MAX_W);
        let (cols, cell_w) = widgets::grid_geometry(content_w, 280.0, 6);
        let used = cell_w * cols as f32 + widgets::GRID_GAP * cols.saturating_sub(1) as f32;
        // El margen se mide fuera del ScrollArea, con el mismo ancho que la columna centrada.
        let pad = ((page_w - used) / 2.0).max(0.0);
        // Hasta 1000 seguidos: la lista se aparta de la app mientras se dibuja, sin clonarla.
        let list = std::mem::take(&mut self.followed);
        let rows = list.len().div_ceil(cols);
        let mut open = None;
        // Las filas miden exactamente CHANNEL_ROW_H: el ScrollArea cuenta su separación.
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, CHANNEL_ROW_H, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        // Sin separación automática: el margen tiene que ser exacto y el hueco
                        // entre celdas se pone a mano.
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(pad);
                        for c in 0..cols {
                            let i = row * cols + c;
                            if i >= list.len() {
                                break;
                            }
                            if c > 0 {
                                ui.add_space(widgets::GRID_GAP);
                            }
                            // La celda se dibuja con el ancho que pide su contenido: se completa
                            // hasta `cell_w` para que la siguiente empiece en la columna exacta.
                            let start = ui.cursor().min.x;
                            if self.following_channel_cell(ui, &list[i], cell_w) {
                                open = Some(list[i].broadcaster_login.clone());
                            }
                            let used = ui.cursor().min.x - start;
                            if used < cell_w {
                                ui.add_space(cell_w - used);
                            }
                        }
                    });
                }
            });
        self.followed = list;
        if let Some(login) = open {
            self.navigate(Page::Channel(login));
        }
    }

    /// Dibuja una celda de la rejilla de «Canales» y dice si la han pulsado.
    fn following_channel_cell(
        &mut self,
        ui: &mut egui::Ui,
        ch: &helix::FollowedChannel,
        cell_w: f32,
    ) -> bool {
        let is_live = self
            .followed_live
            .iter()
            .any(|s| s.user_id == ch.broadcaster_id);
        let avatar = self
            .avatars
            .get(&ch.broadcaster_id)
            .cloned()
            .unwrap_or_default();
        let cell = ui.allocate_ui_with_layout(
            egui::vec2(cell_w, CHANNEL_ROW_H),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                widgets::avatar(ui, &mut self.images, &avatar, &ch.broadcaster_name, 44.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.horizontal(|ui| {
                        // Nombre y píldora en la misma línea, como en los resultados de búsqueda;
                        // el nombre se recorta antes de la píldora.
                        let pill_w = if is_live { 90.0 } else { 8.0 };
                        let name_max = (ui.available_width() - pill_w).max(40.0);
                        ui.scope(|ui| {
                            ui.set_max_width(name_max);
                            ui.add(
                                egui::Label::new(widgets::heading(&ch.broadcaster_name, 15.0))
                                    .truncate(),
                            );
                        });
                        if is_live {
                            widgets::live_pill(ui, "EN DIRECTO");
                        }
                    });
                    ui.add(
                        egui::Label::new(widgets::faint(&ch.broadcaster_login).size(12.5))
                            .truncate(),
                    );
                });
            },
        );
        let rect = cell.response.rect;
        let resp = ui.interact(
            rect,
            egui::Id::unique(("following_channel", &ch.broadcaster_id)),
            Sense::click(),
        );
        if resp.hovered() {
            ui.painter().rect_stroke(
                rect.shrink(2.0),
                egui::CornerRadius::same(style::R_CARD),
                egui::Stroke::new(1.0, style::border_hi()),
                egui::StrokeKind::Inside,
            );
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}
