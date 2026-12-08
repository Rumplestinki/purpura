//! Vida de la app fuera de la ventana: bandeja del sistema, notificaciones (y qué pasa al
//! pulsarlas), una segunda instancia que despierta a la primera, teclas multimedia y cierre.

use eframe::egui;

use super::media_keys::{MediaCmd, MediaKeys};
use super::{App, DesktopCmd, Event, tray};
use crate::notify::{self, Action};

impl App {
    /// Se llama una vez, con la ventana ya creada.
    pub(super) fn setup_desktop(&mut self) {
        if self.desktop_ready {
            return;
        }
        self.desktop_ready = true;
        self.color_window_frame();
        // Clic, doble clic y rueda sobre el vídeo (mpv no recibe el ratón cuando va incrustado).
        let b = self.bridge.clone();
        crate::win::on_video_mouse(move |host, g| b.send(Event::VideoMouse(host, g)));
        crate::win::on_host_hover(crate::overlay_win::on_host_hover);
        let b = self.bridge.clone();
        notify::init(move |action| match action {
            Action::OpenLive(login) => b.send(Event::Desktop(DesktopCmd::OpenLive(login))),
            Action::OpenSettings => b.send(Event::Desktop(DesktopCmd::OpenSettings)),
        });
        let b = self.bridge.clone();
        if let Err(e) =
            crate::desktop::listen_for_wake(move || b.send(Event::Desktop(DesktopCmd::Show)))
        {
            log::warn!("no se podrá despertar esta ventana desde otra: {e:#}");
        }
        self.drain_pending_channel_file();
        match tray::Tray::create(self.bridge.clone()) {
            Ok(t) => self.tray = Some(t),
            Err(e) => log::warn!("no se pudo crear el icono de la bandeja: {e:#}"),
        }
        if self.cfg.media_keys
            && let Some(hwnd) = self.main_hwnd
        {
            match MediaKeys::new(hwnd, self.bridge.clone()) {
                Ok(m) => self.media = Some(m),
                Err(e) => log::warn!("sin teclas multimedia: {e:#}"),
            }
        }
    }

    /// Marco de la ventana con los colores del tema.
    pub(super) fn color_window_frame(&self) {
        let p = super::style::palette();
        let rgb = |c: egui::Color32| [c.r(), c.g(), c.b()];
        // La principal y, si está abierta, la del chat aparte.
        let windows = self
            .main_hwnd
            .into_iter()
            .chain(crate::win::own_top_windows());
        for hwnd in windows {
            crate::win::color_frame(hwnd, rgb(p.bg), rgb(super::style::TEXT), rgb(p.accent_dim));
        }
    }

    fn drain_pending_channel_file(&mut self) {
        if let Some(channels) = crate::desktop::take_pending_channel() {
            log::info!("canal recibido de otra instancia: {channels}");
            self.enqueue_pending_channels(channels);
        }
    }

    pub(super) fn handle_desktop(&mut self, cmd: DesktopCmd) {
        match cmd {
            DesktopCmd::Show => {
                self.pending_show = true;
                self.drain_pending_channel_file();
            }
            DesktopCmd::Quit => self.pending_quit = true,
            DesktopCmd::OpenLive(login) => {
                self.pending_show = true;
                self.open_live(None, &login);
            }
            DesktopCmd::OpenSettings => {
                self.pending_show = true;
                self.navigate(super::Page::Settings);
            }
            DesktopCmd::Media(cmd) => self.pending_media.push(cmd),
        }
    }

    /// Órdenes que necesitan el contexto de la ventana (mostrar, ocultar, cerrar).
    pub(super) fn window_tick(&mut self, ctx: &egui::Context) {
        for cmd in std::mem::take(&mut self.pending_media) {
            self.apply_media(cmd, ctx);
        }
        if std::mem::take(&mut self.pending_show) {
            if self.hidden {
                self.unpark_players();
            }
            self.hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if std::mem::take(&mut self.pending_quit) {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let close = ctx.input(|i| i.viewport().close_requested());
        if close && !self.quitting && self.cfg.close_to_tray && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray(ctx);
        }
    }

    /// Oculta la ventana. Lo que se estaba viendo deja de sonar (directos detenidos, vídeos en
    /// pausa) hasta que se vuelva a abrir, salvo si el usuario lo puso en sólo audio: eso sigue
    /// sonando. Los sondeos de directos siguen para poder avisar.
    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        if self.hidden {
            return;
        }
        if self.fullscreen {
            self.toggle_fullscreen(ctx);
        }
        if self.pip.is_some() {
            self.toggle_pip(ctx);
        }
        self.suspend_video_overlay();
        self.flush_settings_list_drafts(ctx);
        self.save_positions_on_exit();
        let outcome = self.park_players();
        self.chat_window = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.hidden = true;
        if !self.cfg.tray_hint_shown {
            self.cfg.tray_hint_shown = true;
            notify::toast(
                "Purpura sigue en la bandeja".into(),
                super::park::tray_hint(outcome),
            );
        }
        self.save_config();
    }
}

/// Órdenes del escritorio que llegan a la app desde otros hilos.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Show,
    Quit,
    OpenLive(String),
    OpenSettings,
    Media(MediaCmd),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Page;
    use crate::app::chat_pause::test_support::test_app;

    #[test]
    fn open_settings_cmd_shows_window_and_navigates_to_settings() {
        let mut app = test_app();
        app.hidden = true;
        app.handle_desktop(Cmd::OpenSettings);
        assert!(app.pending_show);
        assert_eq!(app.page, Page::Settings);
    }
}
