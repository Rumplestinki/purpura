//! Grupo «Instalación» de Ajustes: desinstalar la copia instalada o instalar la que se está
//! usando sin instalar.

use eframe::egui::{self, RichText};

use super::install_ui::{CopyState, UninstallState};
use super::settings::group;
use super::{App, style, widgets};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallAction {
    Install,
    AskUninstall,
    Uninstall { delete_data: bool },
    CancelUninstall,
}

impl App {
    pub(super) fn settings_install(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        group(ui, "Instalación", |ui| {
            action = if self.install.dev_build {
                ui.label(widgets::dim(
                    "Compilación de desarrollo: instalar y desinstalar sólo están en el exe \
                     publicado.",
                ));
                None
            } else if self.install.installed_copy {
                uninstall_section(ui, &mut self.install.uninstall, self.session_checked)
            } else {
                install_section(ui, &mut self.install.desktop_shortcut, &self.install.copy)
            };
        });
        match action {
            Some(InstallAction::Install) => self.start_install(),
            Some(InstallAction::AskUninstall) => {
                self.install.uninstall = UninstallState::Confirm { delete_data: false }
            }
            Some(InstallAction::Uninstall { delete_data }) => self.confirm_uninstall(delete_data),
            Some(InstallAction::CancelUninstall) => self.install.uninstall = UninstallState::Closed,
            None => {}
        }
    }
}

fn install_section(
    ui: &mut egui::Ui,
    desktop_shortcut: &mut bool,
    copy: &CopyState,
) -> Option<InstallAction> {
    ui.label(widgets::dim(
        "Estás usando Purpura sin instalar. Al instalarla se copia a tu carpeta de programas, \
         aparece en el menú Inicio y se actualiza sola. Si ya había una copia instalada, se \
         sustituye por ésta.",
    ));
    ui.add_space(6.0);
    if *copy == CopyState::Copying {
        ui.horizontal(|ui| {
            widgets::loading(ui);
            ui.label("Instalando Purpura…");
        });
        return None;
    }
    if let CopyState::Failed(message) = copy {
        ui.label(RichText::new(message).color(style::WARN));
    }
    ui.checkbox(desktop_shortcut, "Crear también un acceso en el escritorio");
    ui.add_space(4.0);
    ui.button("Instalar en este equipo")
        .clicked()
        .then_some(InstallAction::Install)
}

fn uninstall_section(
    ui: &mut egui::Ui,
    state: &mut UninstallState,
    session_checked: bool,
) -> Option<InstallAction> {
    ui.label(widgets::dim("Purpura está instalada en este equipo."));
    ui.add_space(6.0);
    match state {
        UninstallState::Closed => ui
            .button("Desinstalar Purpura…")
            .clicked()
            .then_some(InstallAction::AskUninstall),
        UninstallState::Confirm { delete_data } => {
            confirm_uninstall(ui, delete_data, session_checked)
        }
        UninstallState::Leaving => {
            ui.horizontal(|ui| {
                widgets::loading(ui);
                ui.label("Desinstalando: Purpura se cerrará enseguida…");
            });
            None
        }
        UninstallState::Failed(message) => {
            ui.label(RichText::new(message.as_str()).color(style::WARN));
            ui.button("Cerrar")
                .clicked()
                .then_some(InstallAction::CancelUninstall)
        }
    }
}

fn confirm_uninstall(
    ui: &mut egui::Ui,
    delete_data: &mut bool,
    session_checked: bool,
) -> Option<InstallAction> {
    ui.label(widgets::heading("¿Desinstalar Purpura?", 15.0));
    ui.label("Se quitan el programa, sus accesos directos y sus cachés, y Purpura se cierra.");
    ui.checkbox(
        delete_data,
        "Borrar también mis ajustes y la sesión de Twitch",
    );
    ui.label(widgets::dim(
        "Los clips guardados en Vídeos\\Purpura no se tocan.",
    ));
    ui.add_space(6.0);
    // Para borrar la sesión hay que revocar su token, y aún no se sabe si hay sesión.
    let waiting_session = *delete_data && !session_checked;
    let action = ui
        .horizontal_wrapped(|ui| {
            let uninstall = ui
                .add_enabled(
                    !waiting_session,
                    egui::Button::new(RichText::new("Desinstalar y cerrar").color(style::WARN)),
                )
                .clicked()
                .then_some(InstallAction::Uninstall {
                    delete_data: *delete_data,
                });
            let cancel = ui
                .button("Cancelar")
                .clicked()
                .then_some(InstallAction::CancelUninstall);
            uninstall.or(cancel)
        })
        .inner;
    if waiting_session {
        ui.label(widgets::dim("Comprobando la sesión de Twitch…"));
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::chat_pause::test_support::test_app;
    use crate::app::install_ui::tests::render;
    use std::time::Duration;

    fn texts_of(app: &mut App, time: f64) -> (Vec<String>, Duration) {
        render(app, time, |app, ui| app.settings_install(ui))
    }

    #[test]
    fn portable_copy_offers_to_install_and_stays_still() {
        let mut app = test_app();
        app.install.dev_build = false;
        app.install.installed_copy = false;
        let _ = texts_of(&mut app, 0.0);
        let _ = texts_of(&mut app, 0.1);
        let (texts, delay) = texts_of(&mut app, 1.0);
        assert!(texts.iter().any(|t| t.contains("Instalar en este equipo")));
        assert!(!texts.iter().any(|t| t.contains("Desinstalar")));
        assert_eq!(delay, Duration::MAX);
    }

    #[test]
    fn installed_copy_offers_uninstall_with_confirmation() {
        let mut app = test_app();
        app.install.dev_build = false;
        app.install.installed_copy = true;
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(texts.iter().any(|t| t.contains("Desinstalar Purpura…")));
        assert!(!texts.iter().any(|t| t.contains("Instalar en este equipo")));

        app.install.uninstall = UninstallState::Confirm { delete_data: false };
        let (texts, _) = texts_of(&mut app, 0.1);
        for text in [
            "Borrar también mis ajustes y la sesión de Twitch",
            "Vídeos\\Purpura no se tocan",
            "Desinstalar y cerrar",
            "Cancelar",
        ] {
            assert!(texts.iter().any(|t| t.contains(text)), "falta «{text}»");
        }
    }

    #[test]
    fn dev_build_only_explains() {
        let mut app = test_app();
        app.install.dev_build = true;
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Compilación de desarrollo"))
        );
        assert!(!texts.iter().any(|t| t.contains("Instalar en este equipo")));
    }
}
