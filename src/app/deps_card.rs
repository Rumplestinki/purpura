//! Tarjeta «Para ver directos faltan…» arriba de las páginas: instalar Streamlink y mpv con
//! winget, indicar la ruta en Ajustes o abrir la página de descarga. No bloquea nada: el resto
//! de Purpura se sigue usando mientras tanto.

use eframe::egui::{self, RichText};

use super::install_ui::WingetState;
use super::{App, Page, style, widgets};
use crate::install::winget::Package;

/// Aviso del permiso de Windows que pide el instalador de mpv.
const ADMIN_NOTE: &str = "mpv se instala para todo el equipo: Windows te pedirá permiso. Si no ves la ventana, mira \
     la barra de tareas.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DepsAction {
    Winget,
    SetPath,
    DownloadPages,
    Dismiss,
}

/// «Streamlink y mpv», «mpv»…
fn names(packages: &[Package]) -> String {
    let names: Vec<&str> = packages.iter().map(|p| p.name()).collect();
    names.join(" y ")
}

impl App {
    /// ¿Toca enseñar la tarjeta? En Ajustes sólo mientras winget trabaja o acaba de terminar.
    fn deps_card_visible(&self, missing: &[Package]) -> bool {
        match &self.install.winget {
            WingetState::Running { .. } => true,
            WingetState::Done { .. } => !self.install.deps_dismissed,
            WingetState::Idle => {
                !missing.is_empty() && !self.install.deps_dismissed && self.page != Page::Settings
            }
        }
    }

    pub(super) fn draw_deps_card(&mut self, ui: &mut egui::Ui) {
        let missing = self.missing_tools();
        if !self.deps_card_visible(&missing) {
            return;
        }
        let winget = !missing.is_empty() && self.winget_exe().is_some();
        let state = self.install.winget.clone();
        let action = deps_frame(ui, |ui| match &state {
            WingetState::Running { index, total, pkg } => running(ui, *index, *total, *pkg),
            WingetState::Done { failures } => done(ui, &missing, failures, winget),
            WingetState::Idle => idle(ui, &missing, winget),
        });
        match action {
            Some(DepsAction::Winget) => self.start_winget(),
            Some(DepsAction::SetPath) => self.navigate(Page::Settings),
            Some(DepsAction::DownloadPages) => {
                for pkg in &missing {
                    if let Err(err) = open::that(pkg.download_page()) {
                        log::warn!("no se pudo abrir {}: {err}", pkg.download_page());
                    }
                }
            }
            Some(DepsAction::Dismiss) => self.install.deps_dismissed = true,
            None => {}
        }
    }
}

fn deps_frame(
    ui: &mut egui::Ui,
    add: impl FnOnce(&mut egui::Ui) -> Option<DepsAction>,
) -> Option<DepsAction> {
    let action = egui::Frame::new()
        .fill(style::panel())
        .stroke(egui::Stroke::new(1.0, style::accent_dim()))
        .corner_radius(style::R_CARD)
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(780.0));
            add(ui)
        })
        .inner;
    ui.add_space(10.0);
    action
}

fn idle(ui: &mut egui::Ui, missing: &[Package], winget: bool) -> Option<DepsAction> {
    ui.label(widgets::heading(
        format!("Para ver directos faltan: {}", names(missing)),
        15.0,
    ));
    ui.add_space(4.0);
    ui.label(widgets::dim(
        "Purpura usa Streamlink para recibir el directo y mpv para reproducirlo.",
    ));
    if missing.iter().any(|p| p.needs_admin()) && winget {
        ui.label(widgets::dim(ADMIN_NOTE));
    }
    if !winget {
        ui.label(widgets::dim("winget no está disponible en este equipo."));
    }
    ui.add_space(8.0);
    buttons(ui, winget, "Instalar con winget")
}

fn buttons(ui: &mut egui::Ui, winget: bool, winget_label: &str) -> Option<DepsAction> {
    ui.horizontal_wrapped(|ui| {
        let main = if winget {
            ui.add(widgets::accent_button(winget_label))
                .clicked()
                .then_some(DepsAction::Winget)
        } else {
            ui.add(widgets::accent_button("Abrir página de descarga"))
                .clicked()
                .then_some(DepsAction::DownloadPages)
        };
        let path = ui
            .button("Indicar la ruta")
            .clicked()
            .then_some(DepsAction::SetPath);
        let later = ui
            .button("Ahora no")
            .clicked()
            .then_some(DepsAction::Dismiss);
        main.or(path).or(later)
    })
    .inner
}

fn running(ui: &mut egui::Ui, index: usize, total: usize, pkg: Package) -> Option<DepsAction> {
    ui.horizontal(|ui| {
        widgets::loading(ui);
        ui.label(widgets::heading(
            format!("Instalando {} ({} de {total})…", pkg.name(), index + 1),
            15.0,
        ));
    });
    ui.add_space(4.0);
    if pkg.needs_admin() {
        ui.label(widgets::dim(ADMIN_NOTE));
    }
    ui.label(widgets::dim("Puedes seguir usando Purpura mientras tanto."));
    None
}

fn done(
    ui: &mut egui::Ui,
    missing: &[Package],
    failures: &[(Package, String)],
    winget: bool,
) -> Option<DepsAction> {
    if missing.is_empty() {
        ui.horizontal(|ui| {
            ui.label(RichText::new("●").color(style::OK));
            ui.label(widgets::heading("Listo: ya puedes ver directos.", 15.0));
        });
        ui.add_space(6.0);
        return ui.button("Cerrar").clicked().then_some(DepsAction::Dismiss);
    }
    ui.label(widgets::heading(
        format!("Siguen faltando: {}", names(missing)),
        15.0,
    ));
    ui.add_space(4.0);
    for (_, text) in failures.iter().filter(|(p, _)| missing.contains(p)) {
        ui.label(RichText::new(text).color(style::WARN));
    }
    ui.add_space(8.0);
    buttons(ui, winget, "Reintentar con winget")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::chat_pause::test_support::test_app;
    use crate::app::install_ui::tests::render;
    use std::time::Duration;

    fn texts_of(app: &mut App, time: f64) -> (Vec<String>, Duration) {
        render(app, time, |app, ui| app.draw_deps_card(ui))
    }

    fn without_tools() -> App {
        let mut app = test_app();
        app.tools.streamlink = None;
        app.tools.mpv = None;
        app.install.winget_exe = Some(Some(r"C:\winget.exe".into()));
        app
    }

    #[test]
    fn idle_card_lists_what_is_missing_and_does_not_repaint() {
        let mut app = without_tools();
        let _ = texts_of(&mut app, 0.0);
        let _ = texts_of(&mut app, 0.1);
        let (texts, delay) = texts_of(&mut app, 1.0);
        for text in [
            "Para ver directos faltan: Streamlink y mpv",
            "Windows te pedirá permiso",
            "Instalar con winget",
            "Indicar la ruta",
            "Ahora no",
        ] {
            assert!(texts.iter().any(|t| t.contains(text)), "falta «{text}»");
        }
        assert_eq!(delay, Duration::MAX, "la tarjeta quieta no repinta");
    }

    #[test]
    fn without_winget_offers_the_download_page() {
        let mut app = without_tools();
        app.install.winget_exe = Some(None);
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(texts.iter().any(|t| t.contains("Abrir página de descarga")));
        assert!(!texts.iter().any(|t| t.contains("Instalar con winget")));
    }

    #[test]
    fn running_card_shows_the_step_and_the_permission_note() {
        let mut app = without_tools();
        app.install.winget = WingetState::Running {
            index: 1,
            total: 2,
            pkg: Package::Mpv,
        };
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(texts.iter().any(|t| t.contains("Instalando mpv (2 de 2)…")));
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Windows te pedirá permiso"))
        );
    }

    #[test]
    fn done_card_explains_what_still_fails_or_says_ready() {
        let mut app = without_tools();
        app.tools.streamlink = Some(r"C:\streamlink.exe".into());
        app.install.winget = WingetState::Done {
            failures: vec![(
                Package::Mpv,
                "Cancelaste el permiso de Windows: mpv no se instaló.".into(),
            )],
        };
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(texts.iter().any(|t| t.contains("Siguen faltando: mpv")));
        assert!(texts.iter().any(|t| t.contains("Cancelaste el permiso")));
        assert!(texts.iter().any(|t| t.contains("Reintentar con winget")));

        app.tools.mpv = Some(r"C:\mpv.exe".into());
        let (texts, _) = texts_of(&mut app, 0.1);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Listo: ya puedes ver directos."))
        );
    }

    #[test]
    fn dismissed_or_complete_card_is_not_drawn() {
        let mut app = without_tools();
        app.install.deps_dismissed = true;
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(texts.is_empty());
        let mut app = test_app();
        app.tools.streamlink = Some(r"C:\streamlink.exe".into());
        app.tools.mpv = Some(r"C:\mpv.exe".into());
        let (texts, _) = texts_of(&mut app, 0.0);
        assert!(texts.is_empty());
    }
}
