//! Pantalla de bienvenida del exe descargado: instalar Purpura en el equipo o usarla sin
//! instalar. Si ya hay una copia instalada igual o más nueva, se ofrece abrir ésa.

use eframe::egui::{self, RichText};

use super::install_ui::CopyState;
use super::{App, style, widgets};
use crate::install::FirstRun;
use crate::update::Version;

/// Ancho máximo de la tarjeta de bienvenida.
const CARD_WIDTH: f32 = 520.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstRunAction {
    Install,
    RunWithoutInstall,
    OpenInstalled,
}

impl App {
    /// Dibuja la bienvenida si toca y devuelve `true` (entonces no se pinta nada más).
    pub(super) fn draw_first_run(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(offer) = self.install.first_run else {
            return false;
        };
        let mut action = None;
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::new().fill(style::bg()))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() * 0.18).max(24.0));
                    action = welcome_card(ui, |ui| match offer {
                        FirstRun::OfferInstalled(version) => installed_offer(ui, version),
                        _ => self.install_offer(ui, offer),
                    });
                });
            });
        match action {
            Some(FirstRunAction::Install) => self.start_install(),
            Some(FirstRunAction::RunWithoutInstall) => self.choose_run_without_install(),
            Some(FirstRunAction::OpenInstalled) => self.open_existing_install(),
            None => {}
        }
        true
    }

    fn install_offer(&mut self, ui: &mut egui::Ui, offer: FirstRun) -> Option<FirstRunAction> {
        ui.label(widgets::heading("Instalar Purpura en este equipo", 20.0));
        ui.add_space(6.0);
        ui.label(widgets::dim(
            "Se copia a tu carpeta de programas, sin permisos de administrador, y aparece en el \
             menú Inicio. Desde ahí se actualiza sola.",
        ));
        if offer == (FirstRun::OfferInstall { replaces: true }) {
            ui.add_space(4.0);
            ui.label(widgets::dim(
                "Hay una versión anterior instalada: se sustituye por ésta. Tus ajustes y tu \
                 sesión se conservan.",
            ));
        }
        ui.add_space(8.0);
        let copying = self.install.copy == CopyState::Copying;
        ui.add_enabled(
            !copying,
            egui::Checkbox::new(
                &mut self.install.desktop_shortcut,
                "Crear también un acceso en el escritorio",
            ),
        );
        ui.add_space(10.0);
        let action = install_buttons(ui, &self.install.copy);
        ui.add_space(8.0);
        ui.label(widgets::faint(
            "«Usar sin instalar» abre Purpura desde este archivo y no vuelve a preguntar. Puedes \
             instalarla más tarde en Ajustes.",
        ));
        action
    }
}

fn welcome_card(
    ui: &mut egui::Ui,
    add: impl FnOnce(&mut egui::Ui) -> Option<FirstRunAction>,
) -> Option<FirstRunAction> {
    egui::Frame::new()
        .fill(style::panel())
        .stroke(egui::Stroke::new(1.0, style::border()))
        .corner_radius(style::R_CARD)
        .inner_margin(egui::Margin::same(24))
        .show(ui, |ui| {
            ui.set_max_width(CARD_WIDTH.min(ui.available_width()));
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), add)
                .inner
        })
        .inner
}

fn install_buttons(ui: &mut egui::Ui, copy: &CopyState) -> Option<FirstRunAction> {
    if let CopyState::Failed(message) = copy {
        ui.label(RichText::new(message).color(style::WARN));
        ui.add_space(6.0);
    }
    if *copy == CopyState::Copying {
        ui.horizontal(|ui| {
            widgets::loading(ui);
            ui.label("Instalando Purpura…");
        });
        return None;
    }
    ui.horizontal_wrapped(|ui| {
        if ui.add(widgets::accent_button("Instalar Purpura")).clicked() {
            return Some(FirstRunAction::Install);
        }
        ui.button("Usar sin instalar")
            .clicked()
            .then_some(FirstRunAction::RunWithoutInstall)
    })
    .inner
}

fn installed_offer(ui: &mut egui::Ui, version: Version) -> Option<FirstRunAction> {
    ui.label(widgets::heading("Purpura ya está instalada", 20.0));
    ui.add_space(6.0);
    ui.label(widgets::dim(format!(
        "En este equipo está instalada Purpura {version}. Ábrela desde ahí para que se \
         actualice sola."
    )));
    ui.add_space(12.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add(widgets::accent_button("Abrir Purpura instalada"))
            .clicked()
        {
            return Some(FirstRunAction::OpenInstalled);
        }
        ui.button("Usar esta sin instalar")
            .clicked()
            .then_some(FirstRunAction::RunWithoutInstall)
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::chat_pause::test_support::test_app;
    use crate::app::install_ui::tests::render;

    #[test]
    fn offers_install_or_run_without_install_and_stays_still() {
        let mut app = test_app();
        app.install.first_run = Some(FirstRun::OfferInstall { replaces: true });
        let _ = render(&mut app, 0.0, |app, ui| assert!(app.draw_first_run(ui)));
        let _ = render(&mut app, 0.1, |app, ui| assert!(app.draw_first_run(ui)));
        let (texts, delay) = render(&mut app, 1.0, |app, ui| {
            app.draw_first_run(ui);
        });
        for text in [
            "Instalar Purpura en este equipo",
            "Crear también un acceso en el escritorio",
            "Instalar Purpura",
            "Usar sin instalar",
            "se sustituye por ésta",
        ] {
            assert!(texts.iter().any(|t| t.contains(text)), "falta «{text}»");
        }
        assert_eq!(delay, std::time::Duration::MAX);
    }

    #[test]
    fn offers_the_installed_copy_when_it_is_newer() {
        let mut app = test_app();
        let version = Version {
            major: 9,
            minor: 0,
            patch: 0,
        };
        app.install.first_run = Some(FirstRun::OfferInstalled(version));
        let (texts, _) = render(&mut app, 0.0, |app, ui| {
            app.draw_first_run(ui);
        });
        assert!(texts.iter().any(|t| t.contains("Purpura 9.0.0")));
        assert!(texts.iter().any(|t| t.contains("Abrir Purpura instalada")));
        assert!(texts.iter().any(|t| t.contains("Usar esta sin instalar")));
    }

    #[test]
    fn running_without_install_is_remembered_and_nothing_is_drawn_after() {
        let mut app = test_app();
        app.install.first_run = Some(FirstRun::OfferInstall { replaces: false });
        app.choose_run_without_install();
        assert!(app.cfg.run_without_install);
        assert!(app.install.first_run.is_none());
        let _ = render(&mut app, 0.0, |app, ui| assert!(!app.draw_first_run(ui)));
    }
}
