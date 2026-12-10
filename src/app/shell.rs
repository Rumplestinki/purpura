//! Armazón de ventana, dibujo de páginas, avisos flotantes, atajos, pantalla completa y modo flotante.

use std::time::{Duration, Instant};

use eframe::egui;

use super::{App, NOTICE_TTL, Page, SavedWindow, layout, style};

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

/// Entrada de cada aviso flotante (opacidad y subida de `NOTICE_RISE_PX`).
const NOTICE_ENTER_SECS: f32 = 0.18;
/// Salida de cada aviso: sus últimos 250 ms antes de `NOTICE_TTL`.
const NOTICE_EXIT_SECS: f32 = 0.25;
/// Recorrido vertical de la entrada: el aviso sube hasta su sitio desde 12 px más abajo.
const NOTICE_RISE_PX: f32 = 12.0;

/// Cuándo hay que volver a pintar los avisos.
#[derive(Debug, Clone, Copy, PartialEq)]
enum NoticeRepaint {
    /// En plena entrada o salida: en el siguiente fotograma.
    Now,
    /// Tramo estable: una sola vez, cuando empiece la salida.
    After(Duration),
    /// Nada que animar (movimiento apagado o aviso ya caducado).
    Never,
}

/// Estado de un aviso en un instante de su vida.
#[derive(Debug, Clone, Copy, PartialEq)]
struct NoticeFrame {
    opacity: f32,
    offset_y: f32,
    repaint: NoticeRepaint,
}

/// Línea de tiempo pura de un aviso: entrada en `enter` segundos, estable y salida en los
/// últimos `exit` segundos de `ttl`. Con `enter == exit == 0` (movimiento apagado) es
/// instantáneo y no pide repintados; su retirada la hace el `tick` al caducar.
fn notice_timeline(elapsed: Duration, ttl: Duration, enter: f32, exit: f32) -> NoticeFrame {
    let hidden = NoticeFrame {
        opacity: 0.0,
        offset_y: 0.0,
        repaint: NoticeRepaint::Never,
    };
    if elapsed >= ttl {
        return hidden;
    }
    let t = elapsed.as_secs_f32();
    if t < enter {
        let eased = egui::emath::easing::quadratic_out(t / enter);
        return NoticeFrame {
            opacity: eased,
            offset_y: NOTICE_RISE_PX * (1.0 - eased),
            repaint: NoticeRepaint::Now,
        };
    }
    let exit_start = ttl.saturating_sub(Duration::from_secs_f32(exit));
    if exit > 0.0 && elapsed >= exit_start {
        return NoticeFrame {
            opacity: ((ttl - elapsed).as_secs_f32() / exit).clamp(0.0, 1.0),
            offset_y: 0.0,
            repaint: NoticeRepaint::Now,
        };
    }
    NoticeFrame {
        opacity: 1.0,
        offset_y: 0.0,
        repaint: if exit > 0.0 {
            NoticeRepaint::After(exit_start - elapsed)
        } else {
            NoticeRepaint::Never
        },
    }
}

/// Tarjeta de un aviso flotante.
fn notice_card(ui: &mut egui::Ui, text: &str, max_w: f32) {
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
                ui.label(egui::RichText::new("●").size(10.0).color(style::accent()));
                ui.add(egui::Label::new(egui::RichText::new(text).color(style::TEXT)).wrap());
            });
        });
}

/// Une los repintados de varios avisos: uno animándose manda; si no, la espera más corta.
fn merge_notice_repaint(a: NoticeRepaint, b: NoticeRepaint) -> NoticeRepaint {
    match (a, b) {
        (NoticeRepaint::Now, _) | (_, NoticeRepaint::Now) => NoticeRepaint::Now,
        (NoticeRepaint::After(x), NoticeRepaint::After(y)) => NoticeRepaint::After(x.min(y)),
        (NoticeRepaint::After(x), NoticeRepaint::Never)
        | (NoticeRepaint::Never, NoticeRepaint::After(x)) => NoticeRepaint::After(x),
        (NoticeRepaint::Never, NoticeRepaint::Never) => NoticeRepaint::Never,
    }
}

impl App {
    pub(super) fn draw(&mut self, ui: &mut egui::Ui) {
        if self.draw_first_run(ui) {
            return;
        }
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
        self.draw_deps_card(ui);
        match self.page.clone() {
            Page::Home => self.page_home(ui),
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
        let now = Instant::now();
        let (enter, exit) = (
            style::motion(NOTICE_ENTER_SECS),
            style::motion(NOTICE_EXIT_SECS),
        );
        let mut repaint = NoticeRepaint::Never;
        // Se dibujan en la esquina inferior derecha, sobre la zona del chat/página, nunca sobre
        // el vídeo (que es una ventana nativa y las taparía). Cada aviso lleva su propia
        // animación; el `Area` compartido no se funde, así un aviso nuevo no reinicia los demás.
        egui::Area::new(egui::Id::unique("notices"))
            .order(egui::Order::Middle)
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -12.0))
            .interactable(false)
            .fade_in(false)
            .show(ctx, |ui| {
                for (born, text) in &self.notices {
                    let elapsed = now.saturating_duration_since(*born);
                    let frame = notice_timeline(elapsed, NOTICE_TTL, enter, exit);
                    repaint = merge_notice_repaint(repaint, frame.repaint);
                    // Sólo se mueve lo pintado: el hueco del aviso en la pila no cambia.
                    let shift =
                        egui::emath::TSTransform::from_translation(egui::vec2(0.0, frame.offset_y));
                    ui.with_visual_transform(shift, |ui| {
                        if frame.opacity < 1.0 {
                            ui.multiply_opacity(frame.opacity);
                        }
                        notice_card(ui, text, max_w);
                    });
                    ui.add_space(4.0);
                }
            });
        match repaint {
            NoticeRepaint::Now => ctx.request_repaint(),
            NoticeRepaint::After(wait) => ctx.request_repaint_after(wait),
            NoticeRepaint::Never => {}
        }
    }

    pub(super) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        self.mouse_back(ctx);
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

    /// El botón «atrás» del ratón hace lo mismo que Retroceso (fuera de Watch), también con el
    /// cursor en un cuadro de texto, como en el navegador.
    fn mouse_back(&mut self, ctx: &egui::Context) {
        let pressed = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra1));
        if pressed && self.page != Page::Watch {
            self.go_back();
        }
    }

    pub(super) fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if self.pip.is_some() {
            self.toggle_pip(ctx);
        }
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        if self.fullscreen {
            if self.page != Page::Watch {
                self.navigate(Page::Watch);
            } else {
                self.images.evict_thumbnails_and_box_art();
            }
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

    #[test]
    fn mouse_back_button_goes_back_outside_watch() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        let ctx = app.bridge.ctx.clone();
        let start = app.page.clone();
        app.navigate(Page::Explore);
        let back = egui::Event::PointerButton {
            pos: egui::pos2(500.0, 300.0),
            button: egui::PointerButton::Extra1,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        let input = egui::RawInput {
            events: vec![back],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.handle_shortcuts(ui.ctx()));
        out.textures_delta.clear();
        assert_eq!(app.page, start);
    }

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

    const TTL: Duration = Duration::from_secs(6);

    fn timeline(ms: u64) -> NoticeFrame {
        notice_timeline(
            Duration::from_millis(ms),
            TTL,
            NOTICE_ENTER_SECS,
            NOTICE_EXIT_SECS,
        )
    }

    #[test]
    fn notice_timeline_enters_with_opacity_and_rise() {
        let start = timeline(0);
        assert_eq!(start.opacity, 0.0);
        assert_eq!(start.offset_y, NOTICE_RISE_PX);
        assert_eq!(start.repaint, NoticeRepaint::Now);

        let mid = timeline(90);
        assert!(mid.opacity > 0.5 && mid.opacity < 1.0, "{mid:?}");
        assert!(
            mid.offset_y > 0.0 && mid.offset_y < NOTICE_RISE_PX / 2.0,
            "{mid:?}"
        );
        assert_eq!(mid.repaint, NoticeRepaint::Now);
    }

    #[test]
    fn notice_timeline_waits_exactly_until_the_exit_starts() {
        // Estable: opaco, en su sitio y una sola espera hasta 6 s − 250 ms.
        let settled = timeline(180);
        assert_eq!((settled.opacity, settled.offset_y), (1.0, 0.0));
        assert_eq!(
            settled.repaint,
            NoticeRepaint::After(Duration::from_millis(5_570))
        );
        assert_eq!(
            timeline(1_000).repaint,
            NoticeRepaint::After(Duration::from_millis(4_750))
        );
        assert_eq!(
            timeline(5_749).repaint,
            NoticeRepaint::After(Duration::from_millis(1))
        );
    }

    #[test]
    fn notice_timeline_fades_out_in_the_last_250_ms() {
        let exit_start = timeline(5_750);
        assert_eq!(exit_start.opacity, 1.0);
        assert_eq!(exit_start.repaint, NoticeRepaint::Now);

        let fading = timeline(5_900);
        assert!((fading.opacity - 0.4).abs() < 1e-4, "{fading:?}");
        assert_eq!(fading.offset_y, 0.0);
        assert_eq!(fading.repaint, NoticeRepaint::Now);

        let gone = timeline(6_000);
        assert_eq!(gone.opacity, 0.0);
        assert_eq!(gone.repaint, NoticeRepaint::Never);
    }

    #[test]
    fn notice_timeline_is_instant_without_motion() {
        let off = |ms| notice_timeline(Duration::from_millis(ms), TTL, 0.0, 0.0);
        for ms in [0, 100, 3_000, 5_900] {
            let f = off(ms);
            assert_eq!(
                f,
                NoticeFrame {
                    opacity: 1.0,
                    offset_y: 0.0,
                    repaint: NoticeRepaint::Never,
                },
                "a {ms} ms"
            );
        }
        assert_eq!(off(6_000).repaint, NoticeRepaint::Never);
    }

    #[test]
    fn a_new_notice_does_not_restart_the_older_one() {
        // El primero lleva 2 s estable; llega otro: el primero sigue igual y manda la entrada.
        let old = timeline(2_000);
        let new = timeline(0);
        assert_eq!((old.opacity, old.offset_y), (1.0, 0.0));
        assert_eq!(
            merge_notice_repaint(old.repaint, new.repaint),
            NoticeRepaint::Now
        );
        // Ya estables los dos: una sola espera, la del que sale antes.
        assert_eq!(
            merge_notice_repaint(timeline(2_500).repaint, timeline(500).repaint),
            NoticeRepaint::After(Duration::from_millis(3_250))
        );
        assert_eq!(
            merge_notice_repaint(NoticeRepaint::Never, NoticeRepaint::Never),
            NoticeRepaint::Never
        );
    }

    #[test]
    fn esc_closes_open_popup_without_exiting_modes() {
        use crate::app::chat_pause::test_support::test_app;
        use crate::app::tile::tests::new_for_test as test_live_tile;

        let esc_input = |time: f64| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1000.0, 600.0),
            )),
            time: Some(time),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };

        // 1. Pantalla completa: Esc cierra el menú y mantiene fullscreen.
        {
            let mut app = test_app();
            let ctx = app.bridge.ctx.clone();
            app.tiles.push(test_live_tile(1, "ibai"));
            app.fullscreen = true;
            let popup_id = egui::Id::unique(("menu_calidad", 0usize));
            egui::Popup::open_id(&ctx, popup_id);
            let mut out = ctx.run_ui(esc_input(0.1), |ui| {
                app.handle_shortcuts(ui.ctx());
                app.draw(ui);
            });
            out.textures_delta.clear();
            assert!(
                !egui::Popup::is_id_open(&ctx, popup_id),
                "Esc debe cerrar el menú"
            );
            assert!(
                app.fullscreen,
                "Esc con el menú abierto no debe salir de pantalla completa"
            );

            let mut out2 = ctx.run_ui(esc_input(0.2), |ui| {
                app.handle_shortcuts(ui.ctx());
                app.draw(ui);
            });
            out2.textures_delta.clear();
            assert!(
                !app.fullscreen,
                "un segundo Esc sin menú sí debe salir de pantalla completa"
            );
        }

        // 2. Modo cine: Esc cierra el menú y mantiene modo cine.
        {
            let mut app = test_app();
            let ctx = app.bridge.ctx.clone();
            app.tiles.push(test_live_tile(1, "ibai"));
            app.cfg.theater = true;
            let popup_id = egui::Id::unique(("menu_calidad", 0usize));
            egui::Popup::open_id(&ctx, popup_id);
            let mut out = ctx.run_ui(esc_input(0.1), |ui| {
                app.handle_shortcuts(ui.ctx());
                app.draw(ui);
            });
            out.textures_delta.clear();
            assert!(!egui::Popup::is_id_open(&ctx, popup_id));
            assert!(
                app.theater_active(),
                "Esc con el menú abierto no debe salir del modo cine"
            );
        }

        // 3. Directo en grande del mosaico (solo): Esc cierra el menú y mantiene el foco en solo.
        {
            let mut app = test_app();
            let ctx = app.bridge.ctx.clone();
            app.tiles.push(test_live_tile(1, "ibai"));
            app.tiles.push(test_live_tile(2, "auron"));
            app.solo = Some(1);
            let popup_id = egui::Id::unique(("menu_calidad", 0usize));
            egui::Popup::open_id(&ctx, popup_id);
            let mut out = ctx.run_ui(esc_input(0.1), |ui| {
                app.handle_shortcuts(ui.ctx());
                app.draw(ui);
            });
            out.textures_delta.clear();
            assert!(!egui::Popup::is_id_open(&ctx, popup_id));
            assert!(
                app.solo_idx().is_some(),
                "Esc con el menú abierto no debe salir del directo en grande"
            );
        }

        // 4. PiP: Esc cierra cualquier menú abierto sin salir de PiP.
        {
            let mut app = test_app();
            let ctx = app.bridge.ctx.clone();
            app.tiles.push(test_live_tile(1, "ibai"));
            app.pip = Some(SavedWindow {
                pos: egui::pos2(0.0, 0.0),
                size: egui::vec2(480.0, 298.0),
            });
            let popup_id = egui::Id::unique(("menu_calidad", 0usize));
            egui::Popup::open_id(&ctx, popup_id);
            let mut out = ctx.run_ui(esc_input(0.1), |ui| {
                app.handle_shortcuts(ui.ctx());
                app.draw(ui);
            });
            out.textures_delta.clear();
            assert!(!egui::Popup::is_id_open(&ctx, popup_id));
            assert!(
                app.pip.is_some(),
                "Esc con un menú abierto no debe salir de PiP"
            );
        }
    }
}
