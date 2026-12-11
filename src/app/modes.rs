//! Modos de vista del reproductor: modo cine (sólo vídeo, controles y chat), ocultar el
//! chat y modo escucha (sólo audio, con el chat ocupando la pantalla).

use eframe::egui::{self, RichText, Sense};

use super::tile::Source;
use super::{App, Page, layout, style, widgets};
use crate::helix;

/// Calidad de Streamlink que sólo trae el audio.
pub(super) const AUDIO_ONLY: &str = "audio_only";
/// Ancho máximo de la columna del modo escucha (en ventanas anchas queda centrada).
const LISTEN_MAX_W: f32 = 960.0;
const LISTEN_CARD_H: f32 = 132.0;
/// Icono del botón que vuelve a mostrar el chat contraído (flecha desde la barra: «|←»).
pub(super) const EXPAND_ICON: &str = "⇤";
/// Sitio que ocupa el botón «⇤» en la franja de información (botón y separación).
const SHOW_CHAT_BUTTON_W: f32 = 38.0;

impl App {
    /// Modo cine activo: sólo en la página del reproductor con algo en marcha.
    pub(super) fn theater_active(&self) -> bool {
        self.cfg.theater && self.page == Page::Watch && !self.tiles.is_empty()
    }

    pub(super) fn toggle_theater(&mut self) {
        if self.page != Page::Watch || self.tiles.is_empty() {
            return;
        }
        self.cfg.theater = !self.cfg.theater;
        self.mark_dirty();
    }

    pub(super) fn toggle_chat(&mut self) {
        self.cfg.chat_hidden = !self.cfg.chat_hidden;
        self.mark_dirty();
    }

    /// Ancho que reserva la franja de información para el botón «⇤» (0 si no se ve).
    pub(super) fn show_chat_button_width(&self) -> f32 {
        if self.show_chat_button_visible() {
            SHOW_CHAT_BUTTON_W
        } else {
            0.0
        }
    }

    /// El chat está contraído (no en otra ventana ni en modo cine) y hay chat que mostrar.
    fn show_chat_button_visible(&self) -> bool {
        self.cfg.chat_hidden
            && !self.chat_window
            && !self.theater_active()
            && self.focused_chat_login().is_some()
    }

    /// Botón «⇤» en el extremo derecho de la franja bajo el vídeo con el chat contraído.
    pub(super) fn show_chat_button(&mut self, ui: &mut egui::Ui) {
        if !self.show_chat_button_visible() {
            return;
        }
        if ui
            .add(widgets::ghost_button(EXPAND_ICON, 15.0))
            .on_hover_text("Mostrar chat (H)")
            .clicked()
        {
            self.toggle_chat();
            ui.ctx().request_repaint();
        }
    }

    /// El reproductor principal está en modo escucha (sólo audio) y no hay mosaico.
    pub(super) fn listening(&self) -> bool {
        self.tiles.len() == 1 && self.tiles[0].quality == AUDIO_ONLY
    }

    /// ¿Se puede pasar `idx` a sólo audio (o volver al vídeo)?
    pub(super) fn can_listen(&self, idx: usize) -> bool {
        self.tiles
            .get(idx)
            .is_some_and(|t| t.quality == AUDIO_ONLY || t.qualities.iter().any(|q| q == AUDIO_ONLY))
    }

    /// Cambia entre sólo audio (se descarga únicamente el sonido) y la calidad anterior.
    pub(super) fn toggle_listen(&mut self, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        let snap = super::player_swap::TileSwapSnapshot::of(t);
        // Con un cambio pendiente, la calidad actual es la suya (la que suena es la vieja).
        let playing = self
            .pending_swap_quality(t.id)
            .unwrap_or_else(|| t.quality.clone());
        if playing == AUDIO_ONLY {
            let back = t
                .listen_prev
                .clone()
                .unwrap_or_else(|| self.cfg.preferred_quality.clone());
            let back = if back == AUDIO_ONLY {
                "best".to_string()
            } else {
                back
            };
            self.tiles[idx].battery_prev = None;
            self.restart_with_quality_snapshot(idx, &back, snap, Some(None));
        } else if self.can_listen(idx) {
            self.tiles[idx].listen_prev = Some(playing);
            self.tiles[idx].battery_prev = None;
            self.restart_with_quality_snapshot(idx, AUDIO_ONLY, snap, Some(None));
        } else {
            self.notice("Este vídeo no tiene versión de sólo audio.");
        }
    }

    /// Modo escucha: tarjeta de lo que suena, controles y el chat en grande.
    pub(super) fn draw_listen(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let idx = 0;
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        ui.painter().rect_filled(full, 0, style::bg());
        let width = full.width().min(LISTEN_MAX_W);
        let column = egui::Rect::from_center_size(
            egui::pos2(full.center().x, full.center().y),
            egui::vec2(width, full.height()),
        );
        let (card, rest) = column.split_top_bottom_at_y(column.top() + LISTEN_CARD_H);
        let (controls, chat) = rest.split_top_bottom_at_y(rest.top() + layout::CONTROLS_H);
        self.strip(ui, card, style::panel(), egui::vec2(20.0, 16.0), |a, ui| {
            a.draw_listen_card(ui, idx)
        });
        self.strip(
            ui,
            controls,
            style::panel(),
            egui::vec2(8.0, 4.0),
            |a, ui| a.draw_controls(ui, idx),
        );
        let stroke = egui::Stroke::new(1.0, style::border());
        ui.painter()
            .hline(column.x_range(), controls.bottom(), stroke);
        if self.cfg.chat_hidden || self.chat_window {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(chat.shrink(16.0)));
            let hint = if self.chat_window {
                "El chat está abierto en otra ventana."
            } else {
                "El chat está oculto. Pulsa 💬\u{FE0E} o la tecla H para mostrarlo."
            };
            widgets::empty_state(&mut child, "🎧\u{FE0E}", "Escuchando", hint);
        } else {
            self.strip(ui, chat, style::panel(), egui::vec2(12.0, 6.0), |a, ui| {
                a.draw_chat_contents(ui)
            });
        }
        self.end_placement();
    }

    fn draw_listen_card(&mut self, ui: &mut egui::Ui, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        let login = t.label();
        let live = matches!(t.source, Some(Source::Live { .. }));
        let info = self.stream_info.get(&login.to_lowercase()).cloned();
        let avatar = self
            .avatars
            .get(&login.to_lowercase())
            .cloned()
            .unwrap_or_default();
        let mut back_to_video = false;
        ui.horizontal(|ui| {
            let r = widgets::avatar_large(ui, &mut self.images, &avatar, &login, 84.0);
            if live {
                ui.painter().circle_stroke(
                    r.rect.center(),
                    44.5,
                    egui::Stroke::new(2.5, style::LIVE),
                );
            }
            ui.add_space(10.0);
            let text_w = (ui.available_width() - 190.0).max(140.0);
            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                ui.horizontal(|ui| {
                    let name = info
                        .as_ref()
                        .map(|s| s.user_name.clone())
                        .unwrap_or_else(|| login.clone());
                    ui.label(widgets::heading(name, 22.0));
                    if live {
                        widgets::live_pill(ui, "EN DIRECTO");
                    }
                });
                if let Some(s) = &info {
                    ui.label(
                        RichText::new(format!(
                            "{} · 👤\u{FE0E} {}",
                            s.game_name,
                            helix::compact_number(s.viewer_count)
                        ))
                        .color(style::accent_soft())
                        .family(style::bold())
                        .size(13.0),
                    );
                    ui.add(egui::Label::new(RichText::new(&s.title).color(style::TEXT)).truncate())
                        .on_hover_text(&s.title);
                }
                ui.label(
                    widgets::faint(
                        "🎧\u{FE0E} Modo escucha: sólo se descarga el audio (menos datos y CPU)",
                    )
                    .size(12.0),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(widgets::accent_button("🎬\u{FE0E}  Volver al vídeo"))
                    .on_hover_text("Tecla A")
                    .clicked()
                {
                    back_to_video = true;
                }
            });
        });
        if back_to_video {
            self.toggle_listen(idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::chat_pause::test_support::test_app;
    use super::super::{Page, tile};

    #[test]
    fn show_chat_button_only_with_chat_collapsed_outside_theater_and_popped_window() {
        let mut app = test_app();
        app.tiles.push(tile::tests::new_for_test(1, "canal"));
        app.page = Page::Watch;
        assert_eq!(app.show_chat_button_width(), 0.0, "chat visible");

        app.toggle_chat();
        assert!(app.show_chat_button_width() > 0.0, "chat contraído");
        app.cfg.theater = true;
        assert_eq!(app.show_chat_button_width(), 0.0, "modo cine");
        app.cfg.theater = false;
        app.chat_window = true;
        assert_eq!(app.show_chat_button_width(), 0.0, "chat en otra ventana");
        app.chat_window = false;

        app.toggle_chat();
        assert_eq!(app.show_chat_button_width(), 0.0, "chat mostrado otra vez");
    }
}
