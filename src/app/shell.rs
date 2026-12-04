//! Armazón de ventana, dibujo de páginas, avisos flotantes, atajos, pantalla completa y modo flotante.

use eframe::egui;

use super::{App, Page, SavedWindow, layout, style};

/// Duración del fundido del contenido al cambiar de página.
const PAGE_FADE_SECS: f32 = 0.15;

/// Opacidad del contenido de la página: cuando `epoch` cambia arranca en 0 y sube a 1 en
/// `dur` segundos (con `dur == 0` queda en 1 al instante). El primer fotograma no se funde.
fn page_fade(ctx: &egui::Context, epoch: u64, dur: f32) -> f32 {
    let id = egui::Id::unique("page_fade");
    let seen = ctx.data(|d| d.get_temp::<u64>(id));
    if seen != Some(epoch) {
        ctx.data_mut(|d| d.insert_temp(id, epoch));
        if seen.is_some() {
            ctx.animate_value_with_time(id, 0.0, 0.0);
        }
    }
    ctx.animate_value_with_time(id, 1.0, dur)
}

impl App {
    pub(super) fn draw(&mut self, ui: &mut egui::Ui) {
        if self.pip.is_some() {
            self.draw_pip(ui);
            return;
        }
        if self.fullscreen {
            self.draw_fullscreen(ui);
            return;
        }
        let size = ui.available_size();
        self.layout = layout::Layout::compute(
            size.x,
            size.y,
            layout::Prefs {
                sidebar_width: self.cfg.sidebar_width,
                sidebar_collapsed: self.sidebar_collapsed(),
                // Los vídeos grabados y clips no tienen chat: el vídeo se queda ese espacio.
                chat_wanted: !self.cfg.chat_hidden
                    && !self.chat_window
                    && (self.tiles.is_empty() || self.focused_chat_login().is_some()),
                chat_width: self.cfg.chat_width,
                theater: self.theater_active(),
            },
        );
        if self.layout.chrome {
            self.draw_top_bar(ui);
            self.draw_sidebar(ui);
        }
        let watching = self.page == Page::Watch && !self.tiles.is_empty();
        // En modo escucha el chat va en el centro, no en un panel aparte.
        let listening = watching && self.listening();
        if watching && !listening {
            match self.layout.chat {
                layout::ChatPlace::Side { max_width } => self.draw_chat_panel(ui, max_width),
                layout::ChatPlace::Bottom { height } => self.draw_chat_bottom(ui, height),
                layout::ChatPlace::Hidden => {}
            }
        }
        egui::CentralPanel::no_frame()
            .frame(
                egui::Frame::new()
                    .fill(style::bg())
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ui, |ui| {
                if listening {
                    self.draw_listen(ui);
                } else if watching {
                    self.draw_watch(ui);
                } else {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(18, 12))
                        .show(ui, |ui| self.draw_page(ui));
                }
            });
        self.draw_floating_mini(&ui.ctx().clone());
        self.draw_notices(ui.ctx());
        if !watching {
            self.place_tiles_for_mini();
        }
    }

    fn draw_page(&mut self, ui: &mut egui::Ui) {
        // Sólo fundido, sin desplazamiento; nunca en Watch. El mini reproductor flotante se
        // dibuja aparte y no se ve afectado.
        if self.page != Page::Watch {
            let opacity = page_fade(ui.ctx(), self.page_epoch, style::motion(PAGE_FADE_SECS));
            if opacity < 1.0 {
                ui.multiply_opacity(opacity);
            }
        }
        match self.page.clone() {
            Page::Following => self.page_following(ui),
            Page::Explore => self.page_explore(ui),
            Page::Category { id, name } => self.page_category(ui, &id, &name),
            Page::Search(q) => self.page_search(ui, &q),
            Page::Channel(login) => self.page_channel(ui, &login),
            Page::Settings => self.page_settings(ui),
            Page::Watch => self.page_empty_watch(ui),
        }
    }

    fn draw_notices(&self, ctx: &egui::Context) {
        if self.notices.is_empty() {
            return;
        }
        // Dentro del ancho de la barra lateral para no tapar los controles del reproductor.
        let max_w = (self.cfg.sidebar_width - 40.0).max(180.0);
        // Se dibujan en la esquina inferior derecha, sobre la zona del chat/página, nunca sobre
        // el vídeo (que es una ventana nativa y las taparía).
        egui::Area::new(egui::Id::unique("notices"))
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -12.0))
            .interactable(false)
            .show(ctx, |ui| {
                for (_, text) in &self.notices {
                    egui::Frame::new()
                        .fill(style::surface())
                        .stroke(egui::Stroke::new(1.0, style::border_hi()))
                        .corner_radius(style::R_CARD)
                        .shadow(egui::Shadow {
                            offset: [0, 4],
                            blur: 14,
                            spread: 0,
                            color: egui::Color32::from_black_alpha(120),
                        })
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(max_w);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("●").size(10.0).color(style::accent()),
                                );
                                ui.add(
                                    egui::Label::new(egui::RichText::new(text).color(style::TEXT))
                                        .wrap(),
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
            });
    }

    pub(super) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let keys: Vec<egui::Key> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.is_none() => Some(*key),
                    _ => None,
                })
                .collect()
        });
        for key in keys {
            let name = match key {
                egui::Key::Space => "space",
                egui::Key::M => "m",
                egui::Key::F => "f",
                egui::Key::Escape => "esc",
                egui::Key::ArrowLeft => "left",
                egui::Key::ArrowRight => "right",
                egui::Key::ArrowUp => "up",
                egui::Key::ArrowDown => "down",
                egui::Key::C => "c",
                egui::Key::L => "l",
                egui::Key::P => "p",
                egui::Key::T => "t",
                egui::Key::H => "h",
                egui::Key::A => "a",
                egui::Key::I => "i",
                egui::Key::Backspace if self.page != Page::Watch => {
                    self.go_back();
                    continue;
                }
                _ => continue,
            };
            self.player_key(None, name, ctx);
        }
    }

    pub(super) fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if self.pip.is_some() {
            self.toggle_pip(ctx);
        }
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        if self.fullscreen && self.page != Page::Watch {
            self.navigate(Page::Watch);
        }
    }

    pub(super) fn toggle_pip(&mut self, ctx: &egui::Context) {
        if self.tiles.is_empty() && self.pip.is_none() {
            return;
        }
        if self.fullscreen {
            self.fullscreen = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        match self.pip.take() {
            Some(saved) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::Normal,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(saved.size));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(saved.pos));
            }
            None => {
                let (pos, size) = ctx.input(|i| {
                    let v = i.viewport();
                    (
                        v.outer_rect
                            .map(|r| r.min)
                            .unwrap_or(egui::pos2(80.0, 80.0)),
                        v.inner_rect
                            .map(|r| r.size())
                            .unwrap_or(egui::vec2(1280.0, 760.0)),
                    )
                });
                self.pip = Some(SavedWindow { pos, size });
                ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(480.0, 298.0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Un fotograma a `time` segundos: devuelve la opacidad y la espera de repintado pedida.
    fn frame(ctx: &egui::Context, time: f64, epoch: u64, dur: f32) -> (f32, Duration) {
        let input = egui::RawInput {
            time: Some(time),
            ..Default::default()
        };
        let mut opacity = -1.0;
        let mut out = ctx.run_ui(input, |ui| {
            opacity = page_fade(ui.ctx(), epoch, dur);
        });
        out.textures_delta.clear();
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        (opacity, delay)
    }

    #[test]
    fn page_fade_starts_opaque_and_fades_in_only_after_a_page_change() {
        let ctx = egui::Context::default();
        // Arranque: la primera página no se funde (un `Context` nuevo repinta sus dos primeros
        // fotogramas por sí mismo) y luego no programa repintados.
        assert_eq!(frame(&ctx, 0.0, 0, PAGE_FADE_SECS).0, 1.0);
        assert_eq!(frame(&ctx, 0.05, 0, PAGE_FADE_SECS).0, 1.0);
        assert_eq!(frame(&ctx, 0.5, 0, PAGE_FADE_SECS), (1.0, Duration::MAX));

        // Cambio de página: empieza transparente y pide repintado.
        let (opacity, delay) = frame(&ctx, 1.0, 1, PAGE_FADE_SECS);
        assert!(opacity < 0.2, "opacidad inicial {opacity}");
        assert_eq!(delay, Duration::ZERO);

        // A mitad (75 ms) va por la mitad, aún repintando.
        let (opacity, delay) = frame(&ctx, 1.075, 1, PAGE_FADE_SECS);
        assert!(opacity > 0.3 && opacity < 0.9, "opacidad a mitad {opacity}");
        assert_eq!(delay, Duration::ZERO);

        // Pasados 150 ms: opaca. Tras el fotograma de cortesía de egui, nada más.
        assert_eq!(frame(&ctx, 1.16, 1, PAGE_FADE_SECS).0, 1.0);
        assert_eq!(frame(&ctx, 1.17, 1, PAGE_FADE_SECS), (1.0, Duration::MAX));
        assert_eq!(frame(&ctx, 3.0, 1, PAGE_FADE_SECS), (1.0, Duration::MAX));
    }

    #[test]
    fn page_fade_is_instant_without_motion() {
        let ctx = egui::Context::default();
        let dur = style::motion_duration(false, PAGE_FADE_SECS);
        assert_eq!(frame(&ctx, 0.0, 0, dur).0, 1.0);
        assert_eq!(frame(&ctx, 0.05, 0, dur).0, 1.0);
        assert_eq!(frame(&ctx, 0.5, 0, dur), (1.0, Duration::MAX));
        assert_eq!(frame(&ctx, 1.0, 1, dur), (1.0, Duration::MAX));
        assert_eq!(frame(&ctx, 1.01, 2, dur), (1.0, Duration::MAX));
    }
}
