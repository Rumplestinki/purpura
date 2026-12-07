//! Estado y flujo de comprobación, descarga y reinicio de actualizaciones en la app.

use std::path::PathBuf;

use super::{App, Event};
use crate::update::{CheckOutcome, ReleaseInfo};

/// Mensajes del hilo de actualizaciones hacia la interfaz.
pub enum UpdateEvent {
    AutoCheckDue,
    Checked {
        seq: u64,
        manual: bool,
        can_install: bool,
        result: Result<CheckOutcome, String>,
    },
    DownloadProgress {
        seq: u64,
        downloaded: u64,
        total: Option<u64>,
    },
    DownloadFinished {
        seq: u64,
        version: String,
        result: Result<PathBuf, String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate {
        manual: bool,
    },
    Skipped {
        version: String,
    },
    Available {
        info: ReleaseInfo,
        can_install_in_place: bool,
    },
    Downloading {
        info: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    ReadyToRestart {
        version: String,
        exe_path: PathBuf,
    },
    Error {
        message: String,
        release: Option<(ReleaseInfo, bool)>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct UpdateUi {
    pub state: UpdateState,
    pub check_seq: u64,
    pub download_seq: u64,
    pub auto_check_done: bool,
}

impl App {
    /// Programa una única comprobación automática 10 s después del arranque si procede.
    pub(super) fn schedule_auto_update_check(&self) {
        if !crate::update::should_auto_check(&self.cfg.updates, crate::update::now_unix()) {
            return;
        }
        let b = self.bridge.clone();
        self.bridge.spawn(async move {
            tokio::time::sleep(crate::update::AUTO_CHECK_DELAY).await;
            b.send(Event::Update(UpdateEvent::AutoCheckDue));
        });
    }

    pub(super) fn has_update_indicator(&self) -> bool {
        matches!(
            &self.updates.state,
            UpdateState::Available { info, .. }
                if self.cfg.updates.skipped_version.as_deref() != Some(info.version.as_str())
        )
    }

    pub(super) fn start_update_check(&mut self, manual: bool) {
        if matches!(
            self.updates.state,
            UpdateState::Checking { .. }
                | UpdateState::Downloading { .. }
                | UpdateState::ReadyToRestart { .. }
        ) {
            return;
        }
        self.updates.auto_check_done = true;
        self.updates.check_seq = self.updates.check_seq.wrapping_add(1);
        let seq = self.updates.check_seq;
        self.updates.state = UpdateState::Checking { manual };

        let b = self.bridge.clone();
        self.bridge.spawn(async move {
            let result = crate::update::check_for_update()
                .await
                .map_err(|e| format!("{e:#}"));
            let can_install = if matches!(result, Ok(CheckOutcome::Available(_))) {
                tokio::task::spawn_blocking(crate::update::can_install_in_place)
                    .await
                    .unwrap_or(false)
            } else {
                false
            };
            b.send(Event::Update(UpdateEvent::Checked {
                seq,
                manual,
                can_install,
                result,
            }));
        });
    }

    pub(super) fn handle_update_event(&mut self, ev: UpdateEvent) {
        match ev {
            UpdateEvent::AutoCheckDue => {
                if self.updates.auto_check_done {
                    return;
                }
                self.updates.auto_check_done = true;
                if !crate::update::should_auto_check(&self.cfg.updates, crate::update::now_unix()) {
                    return;
                }
                if !matches!(
                    self.updates.state,
                    UpdateState::Idle | UpdateState::UpToDate { .. } | UpdateState::Error { .. }
                ) {
                    return;
                }
                self.start_update_check(false);
            }
            UpdateEvent::Checked {
                seq,
                manual,
                can_install,
                result,
            } => {
                if seq != self.updates.check_seq {
                    return;
                }
                self.apply_update_check(manual, can_install, result);
            }
            UpdateEvent::DownloadProgress {
                seq,
                downloaded,
                total,
            } => {
                if seq != self.updates.download_seq {
                    return;
                }
                if let UpdateState::Downloading {
                    downloaded: dl,
                    total: tot,
                    ..
                } = &mut self.updates.state
                {
                    *dl = downloaded;
                    if total.is_some() {
                        *tot = total;
                    }
                }
            }
            UpdateEvent::DownloadFinished {
                seq,
                version,
                result,
            } => {
                if seq != self.updates.download_seq {
                    return;
                }
                let prev_release = match &self.updates.state {
                    UpdateState::Downloading { info, .. } => Some((info.clone(), true)),
                    _ => None,
                };
                match result {
                    Ok(exe_path) => {
                        self.updates.state = UpdateState::ReadyToRestart { version, exe_path };
                    }
                    Err(err) => {
                        log::warn!("error descargando o instalando actualización: {err}");
                        self.updates.state = UpdateState::Error {
                            message: format!(
                                "No se pudo descargar o verificar la actualización: {err}"
                            ),
                            release: prev_release,
                        };
                    }
                }
            }
        }
    }

    pub(super) fn apply_update_check(
        &mut self,
        manual: bool,
        can_install: bool,
        result: Result<CheckOutcome, String>,
    ) {
        match result {
            Ok(CheckOutcome::UpToDate) => {
                self.cfg.updates.last_check_unix = Some(crate::update::now_unix());
                self.mark_dirty();
                self.updates.state = UpdateState::UpToDate { manual };
            }
            Ok(CheckOutcome::IncompleteRelease { version }) => {
                // Publicación a medias: no anunciar ni guardar la hora de comprobación.
                log::info!(
                    "release {version} aún incompleta (faltan assets o URLs válidas); se omite"
                );
                self.updates.state = UpdateState::UpToDate { manual };
            }
            Ok(CheckOutcome::Available(info)) => {
                self.cfg.updates.last_check_unix = Some(crate::update::now_unix());
                let is_skipped = !manual
                    && self.cfg.updates.skipped_version.as_deref() == Some(info.version.as_str());
                if is_skipped {
                    self.mark_dirty();
                    self.updates.state = UpdateState::Skipped {
                        version: info.version,
                    };
                    return;
                }
                if manual
                    && self.cfg.updates.skipped_version.as_deref() == Some(info.version.as_str())
                {
                    self.cfg.updates.skipped_version = None;
                }
                self.mark_dirty();
                let version = info.version.clone();
                self.updates.state = UpdateState::Available {
                    info,
                    can_install_in_place: can_install,
                };
                self.notice(format!("Purpura {version} está disponible · en Ajustes"));
                if self.hidden && self.cfg.notifications {
                    crate::notify::show(crate::notify::Note {
                        title: format!("Purpura {version} disponible"),
                        body: "Pulsa para abrir Ajustes e instalar la actualización.".into(),
                        action: Some(crate::notify::Action::OpenSettings.encode()),
                        image: None,
                    });
                }
            }
            Err(err) => {
                log::warn!("no se pudieron comprobar las actualizaciones: {err}");
                if manual {
                    self.updates.state = UpdateState::Error {
                        message: format!("No se pudo comprobar si hay actualizaciones: {err}"),
                        release: None,
                    };
                } else {
                    self.updates.state = UpdateState::Idle;
                }
            }
        }
    }

    pub(super) fn start_update_download(&mut self, info: ReleaseInfo) {
        self.updates.download_seq = self.updates.download_seq.wrapping_add(1);
        let seq = self.updates.download_seq;
        let version = info.version.clone();
        let total = info.exe_size;
        self.updates.state = UpdateState::Downloading {
            info: info.clone(),
            downloaded: 0,
            total,
        };

        let b = self.bridge.clone();
        self.bridge.spawn(async move {
            let progress_b = b.clone();
            let result = crate::update::download_and_install(&info, move |downloaded, total| {
                progress_b.send_lazy(Event::Update(UpdateEvent::DownloadProgress {
                    seq,
                    downloaded,
                    total,
                }));
            })
            .await
            .map_err(|e| format!("{e:#}"));
            b.send(Event::Update(UpdateEvent::DownloadFinished {
                seq,
                version,
                result,
            }));
        });
    }

    pub(super) fn skip_update_version(&mut self, version: String) {
        self.cfg.updates.skipped_version = Some(version.clone());
        self.mark_dirty();
        self.updates.state = UpdateState::Skipped { version };
    }

    pub(super) fn restart_after_update(&mut self, exe_path: PathBuf) {
        if let Err(err) = crate::win::spawn_relaunch_breakaway(&exe_path, std::process::id()) {
            log::warn!("no se pudo relanzar tras actualizar: {err:#}");
            self.updates.state = UpdateState::Error {
                message: "No se pudo reiniciar automáticamente. Ciérrala y vuelve a abrirla."
                    .into(),
                release: None,
            };
            return;
        }
        self.pending_quit = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::chat_pause::test_support::test_app;

    fn sample_release() -> ReleaseInfo {
        ReleaseInfo {
            tag: "v0.6.0".into(),
            version: "0.6.0".into(),
            html_url: "https://github.com/Rumplestinki/purpura/releases/tag/v0.6.0".into(),
            exe_name: "Purpura-0.6.0-windows-x64.exe".into(),
            exe_url: "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/Purpura-0.6.0-windows-x64.exe".into(),
            exe_size: Some(1_000_000),
            sha256sums_url: "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/SHA256SUMS.txt".into(),
        }
    }

    #[test]
    fn incomplete_release_does_not_announce_or_save_last_check() {
        let mut app = test_app();
        app.apply_update_check(
            false,
            true,
            Ok(CheckOutcome::IncompleteRelease {
                version: "0.6.0".into(),
            }),
        );
        assert_eq!(app.cfg.updates.last_check_unix, None);
        assert!(app.notices.is_empty());
        assert!(!app.has_update_indicator());
        assert_eq!(app.updates.state, UpdateState::UpToDate { manual: false });
    }

    #[test]
    fn auto_check_errors_stay_silent_while_manual_errors_show_in_card() {
        let mut app = test_app();
        app.apply_update_check(false, false, Err("sin red".into()));
        assert_eq!(app.updates.state, UpdateState::Idle);
        assert_eq!(app.cfg.updates.last_check_unix, None);

        app.apply_update_check(true, false, Err("sin red".into()));
        assert!(matches!(app.updates.state, UpdateState::Error { .. }));
        assert_eq!(app.cfg.updates.last_check_unix, None);
    }

    #[test]
    fn available_version_sets_notice_and_dot_and_respects_skip() {
        let mut app = test_app();
        app.apply_update_check(false, true, Ok(CheckOutcome::Available(sample_release())));
        assert!(app.cfg.updates.last_check_unix.is_some());
        assert!(app.has_update_indicator());
        assert_eq!(app.notices.len(), 1);
        assert_eq!(
            app.notices[0].1,
            "Purpura 0.6.0 está disponible · en Ajustes"
        );

        app.skip_update_version("0.6.0".into());
        assert!(!app.has_update_indicator());
        assert_eq!(
            app.updates.state,
            UpdateState::Skipped {
                version: "0.6.0".into()
            }
        );

        // Una comprobación automática posterior con la misma versión omitida no molesta.
        app.notices.clear();
        app.apply_update_check(false, true, Ok(CheckOutcome::Available(sample_release())));
        assert!(!app.has_update_indicator());
        assert!(app.notices.is_empty());
    }

    #[test]
    fn ready_to_restart_clears_update_dot_indicator() {
        let mut app = test_app();
        app.updates.state = UpdateState::ReadyToRestart {
            version: "0.6.0".into(),
            exe_path: PathBuf::from(r"C:\Purpura\Purpura.exe"),
        };
        assert!(!app.has_update_indicator());
    }

    #[test]
    fn auto_check_due_runs_once_and_respects_manual_check_or_disabled_toggle() {
        let mut app = test_app();
        app.cfg.updates.check_on_startup = false;
        app.handle_update_event(UpdateEvent::AutoCheckDue);
        assert_eq!(app.updates.state, UpdateState::Idle);
        assert!(app.updates.auto_check_done);

        // Si ya hubo comprobación manual antes de los 10 s, AutoCheckDue no relanza nada.
        let mut app2 = test_app();
        app2.start_update_check(true);
        let seq_after_manual = app2.updates.check_seq;
        app2.handle_update_event(UpdateEvent::AutoCheckDue);
        assert_eq!(app2.updates.check_seq, seq_after_manual);
    }
}
