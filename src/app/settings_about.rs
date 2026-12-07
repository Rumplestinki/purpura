//! Tarjeta «Acerca de Purpura», la primera de Ajustes: versión, enlace al repositorio y
//! estado y acciones de las actualizaciones.

use eframe::egui::{self, RichText};

use super::settings::group;
use super::updates::UpdateState;
use super::{App, style, widgets};
use crate::update::REPO_URL;

fn format_bytes_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn download_progress_text(downloaded: u64, total: Option<u64>) -> String {
    match total.filter(|&t| t > 0) {
        Some(t) => format!("{} / {}", format_bytes_mb(downloaded), format_bytes_mb(t)),
        None => format_bytes_mb(downloaded),
    }
}

enum AboutAction {
    CheckManual,
    Download(crate::update::ReleaseInfo),
    OpenUrl(String),
    Skip(String),
    Restart(std::path::PathBuf),
}

impl App {
    pub(super) fn settings_about(&mut self, ui: &mut egui::Ui) {
        let mut action: Option<AboutAction> = None;
        let mut toggle_changed = false;

        group(ui, "Acerca de Purpura", |ui| {
            ui.label(widgets::heading(
                format!("Purpura {}", env!("CARGO_PKG_VERSION")),
                22.0,
            ));
            ui.label(widgets::dim("Cliente ligero y no oficial de Twitch"));
            if ui.link("github.com/Rumplestinki/purpura").clicked() {
                action = Some(AboutAction::OpenUrl(REPO_URL.to_string()));
            }

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);

            toggle_changed = ui
                .checkbox(
                    &mut self.cfg.updates.check_on_startup,
                    "Buscar actualizaciones al iniciar",
                )
                .changed();

            ui.add_space(4.0);
            if action.is_none() {
                action = draw_update_status(ui, &self.updates.state);
            }
        });

        if toggle_changed {
            self.mark_dirty();
        }
        if let Some(act) = action {
            match act {
                AboutAction::CheckManual => self.start_update_check(true),
                AboutAction::Download(info) => self.start_update_download(info),
                AboutAction::OpenUrl(url) => {
                    let _ = open::that(url);
                }
                AboutAction::Skip(version) => self.skip_update_version(version),
                AboutAction::Restart(exe_path) => self.restart_after_update(exe_path),
            }
        }
    }
}

fn draw_update_status(ui: &mut egui::Ui, state: &UpdateState) -> Option<AboutAction> {
    match state {
        UpdateState::Idle => ui
            .button("Buscar actualizaciones")
            .clicked()
            .then_some(AboutAction::CheckManual),
        UpdateState::Checking { .. } => {
            ui.horizontal(|ui| {
                widgets::loading(ui);
                ui.label("Buscando actualizaciones…");
            });
            None
        }
        UpdateState::UpToDate { .. } => {
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").color(style::OK));
                ui.label("Estás al día.");
            });
            ui.add_space(2.0);
            ui.button("Buscar actualizaciones")
                .clicked()
                .then_some(AboutAction::CheckManual)
        }
        UpdateState::Skipped { version } => {
            ui.label(widgets::dim(format!("Versión {version} omitida.")));
            ui.add_space(2.0);
            ui.button("Buscar actualizaciones")
                .clicked()
                .then_some(AboutAction::CheckManual)
        }
        UpdateState::Available {
            info,
            can_install_in_place,
        } => {
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").color(style::accent()));
                ui.label(widgets::heading(
                    format!("Purpura {} disponible", info.version),
                    14.0,
                ));
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if *can_install_in_place {
                    if ui
                        .add(widgets::accent_button("Descargar e instalar"))
                        .clicked()
                    {
                        return Some(AboutAction::Download(info.clone()));
                    }
                } else if ui
                    .add(widgets::accent_button("Abrir página de descarga"))
                    .clicked()
                {
                    return Some(AboutAction::OpenUrl(info.html_url.clone()));
                }
                if ui.button("Ver novedades").clicked() {
                    return Some(AboutAction::OpenUrl(info.html_url.clone()));
                }
                if ui.button("Omitir esta versión").clicked() {
                    return Some(AboutAction::Skip(info.version.clone()));
                }
                None
            })
            .inner
        }
        UpdateState::Downloading {
            info,
            downloaded,
            total,
        } => {
            ui.label(format!(
                "Descargando Purpura {}… ({})",
                info.version,
                download_progress_text(*downloaded, *total)
            ));
            let frac = total
                .filter(|&t| t > 0)
                .map(|t| (*downloaded as f32 / t as f32).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            ui.add(
                egui::ProgressBar::new(frac)
                    .desired_width(320.0)
                    .fill(style::accent())
                    .show_percentage(),
            );
            None
        }
        UpdateState::ReadyToRestart { version, exe_path } => {
            ui.horizontal(|ui| {
                ui.label(RichText::new("●").color(style::OK));
                ui.label(widgets::heading(
                    format!("Purpura {version} lista para usar"),
                    14.0,
                ));
            });
            ui.label(widgets::dim(
                "Reinicia la aplicación para completar la actualización.",
            ));
            ui.add_space(2.0);
            ui.add(widgets::accent_button("Reiniciar ahora"))
                .clicked()
                .then(|| AboutAction::Restart(exe_path.clone()))
        }
        UpdateState::Error { message, release } => {
            ui.label(RichText::new(message).color(style::WARN));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| match release {
                Some((info, can_install)) => {
                    if *can_install {
                        if ui.button("Reintentar").clicked() {
                            return Some(AboutAction::Download(info.clone()));
                        }
                    } else if ui.button("Abrir página de descarga").clicked() {
                        return Some(AboutAction::OpenUrl(info.html_url.clone()));
                    }
                    if ui.button("Ver novedades").clicked() {
                        return Some(AboutAction::OpenUrl(info.html_url.clone()));
                    }
                    None
                }
                None => ui
                    .button("Buscar actualizaciones")
                    .clicked()
                    .then_some(AboutAction::CheckManual),
            })
            .inner
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Page;
    use crate::app::chat_pause::test_support::test_app;
    use crate::update::ReleaseInfo;
    use std::path::PathBuf;
    use std::time::Duration;

    fn sample_release() -> ReleaseInfo {
        ReleaseInfo {
            tag: "v0.6.0".into(),
            version: "0.6.0".into(),
            html_url: "https://github.com/Rumplestinki/purpura/releases/tag/v0.6.0".into(),
            exe_name: "Purpura-0.6.0-windows-x64.exe".into(),
            exe_url: "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/Purpura-0.6.0-windows-x64.exe".into(),
            exe_size: Some(10 * 1024 * 1024),
            sha256sums_url: "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/SHA256SUMS.txt".into(),
        }
    }

    fn render_about_and_delay(app: &mut App, time: f64) -> (Vec<String>, Duration) {
        let ctx = app.bridge.ctx.clone();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1000.0, 600.0),
            )),
            time: Some(time),
            ..Default::default()
        };
        let mut texts = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            app.settings_about(ui);
        });
        out.textures_delta.clear();
        for shape in &out.shapes {
            if let egui::epaint::Shape::Text(t) = &shape.shape {
                texts.push(t.galley.text().to_string());
            }
        }
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        (texts, delay)
    }

    #[test]
    fn about_card_renders_install_vs_download_page_and_no_idle_repaint() {
        let mut app = test_app();
        app.page = Page::Settings;

        // En reposo (Idle / UpToDate): tras asentarse el layout, no vuelve a pedir repintado.
        app.updates.state = UpdateState::UpToDate { manual: true };
        let _ = render_about_and_delay(&mut app, 0.0);
        let _ = render_about_and_delay(&mut app, 0.1);
        let (texts, delay) = render_about_and_delay(&mut app, 1.0);
        assert!(texts.iter().any(|t| t.contains("Estás al día.")));
        assert!(texts.iter().any(|t| t.contains("Buscar actualizaciones")));
        assert_eq!(delay, Duration::MAX);

        // Disponible con instalación in-place permitida.
        app.updates.state = UpdateState::Available {
            info: sample_release(),
            can_install_in_place: true,
        };
        let (texts, _) = render_about_and_delay(&mut app, 1.1);
        assert!(texts.iter().any(|t| t.contains("Descargar e instalar")));
        assert!(texts.iter().any(|t| t.contains("Ver novedades")));
        assert!(texts.iter().any(|t| t.contains("Omitir esta versión")));

        // Disponible fuera de %LOCALAPPDATA%\Programs\Purpura.
        app.updates.state = UpdateState::Available {
            info: sample_release(),
            can_install_in_place: false,
        };
        let (texts, _) = render_about_and_delay(&mut app, 1.2);
        assert!(texts.iter().any(|t| t.contains("Abrir página de descarga")));
        assert!(!texts.iter().any(|t| t.contains("Descargar e instalar")));

        // Descargando: barra de progreso sin pedir repintado continuo por fotograma.
        app.updates.state = UpdateState::Downloading {
            info: sample_release(),
            downloaded: 5 * 1024 * 1024,
            total: Some(10 * 1024 * 1024),
        };
        let _ = render_about_and_delay(&mut app, 2.0);
        let _ = render_about_and_delay(&mut app, 2.1);
        let (texts, delay) = render_about_and_delay(&mut app, 2.2);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Descargando Purpura 0.6.0"))
        );
        assert!(texts.iter().any(|t| t.contains("50%")));
        assert_eq!(delay, Duration::MAX);

        // Listo para reiniciar.
        app.updates.state = UpdateState::ReadyToRestart {
            version: "0.6.0".into(),
            exe_path: PathBuf::from(r"C:\Purpura\Purpura.exe"),
        };
        let (texts, _) = render_about_and_delay(&mut app, 2.1);
        assert!(texts.iter().any(|t| t.contains("Reiniciar ahora")));

        // Error.
        app.updates.state = UpdateState::Error {
            message: "No se pudo reiniciar automáticamente. Ciérrala y vuelve a abrirla.".into(),
            release: None,
        };
        let (texts, _) = render_about_and_delay(&mut app, 2.2);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("Ciérrala y vuelve a abrirla"))
        );
    }
}
