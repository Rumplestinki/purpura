//! Tarjeta «Acerca de Purpura», la primera de Ajustes: versión, enlace al repositorio y,
//! debajo, el estado de las actualizaciones.

use eframe::egui;

use super::settings::group;
use super::{App, widgets};

/// Página del repositorio (el código y las versiones publicadas).
pub(super) const REPO_URL: &str = "https://github.com/Rumplestinki/purpura";

impl App {
    pub(super) fn settings_about(&mut self, ui: &mut egui::Ui) {
        group(ui, "Acerca de Purpura", |ui| {
            ui.label(widgets::heading(
                format!("Purpura {}", env!("CARGO_PKG_VERSION")),
                22.0,
            ));
            ui.label(widgets::dim("Cliente ligero y no oficial de Twitch"));
            if ui.link("github.com/Rumplestinki/purpura").clicked() {
                let _ = open::that(REPO_URL);
            }
        });
    }
}
