//! Estado y acciones de instalar Purpura en el equipo, de la tarjeta de lo que falta (con
//! winget) y de desinstalar. Las vistas están en `first_run`, `deps_card` y
//! `settings_install`.

use std::path::PathBuf;
use std::time::Duration;

use super::{App, Event};
use crate::install::winget::{self, Package};
use crate::install::{self, FirstRun, FirstRunInput};

/// Tope para revocar el token al desinstalar borrando los datos; si no responde, se sigue.
const REVOKE_TIMEOUT: Duration = Duration::from_secs(3);

/// Mensajes de los hilos de instalar, winget y desinstalar hacia la interfaz.
pub enum InstallEvent {
    Copied(Result<PathBuf, String>),
    WingetStep {
        index: usize,
        total: usize,
        pkg: Package,
    },
    WingetResult {
        pkg: Package,
        code: Result<Option<i32>, String>,
    },
    WingetFinished,
    Revoked,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CopyState {
    #[default]
    Idle,
    Copying,
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum WingetState {
    #[default]
    Idle,
    Running {
        index: usize,
        total: usize,
        pkg: Package,
    },
    /// Terminó; lo que siga faltando lleva su explicación.
    Done { failures: Vec<(Package, String)> },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UninstallState {
    #[default]
    Closed,
    Confirm {
        delete_data: bool,
    },
    /// Revocando el token antes de cerrar (como mucho 3 s).
    Leaving,
    Failed(String),
}

#[derive(Debug, Default)]
pub struct InstallUi {
    /// Pantalla de bienvenida; `None` cuando no toca o ya se eligió.
    pub first_run: Option<FirstRun>,
    /// Esta es la copia de `%LOCALAPPDATA%\Programs\Purpura`.
    pub installed_copy: bool,
    pub dev_build: bool,
    /// Casilla «acceso en el escritorio».
    pub desktop_shortcut: bool,
    pub copy: CopyState,
    pub winget: WingetState,
    /// `None` hasta buscarlo la primera vez; `Some(None)` si no hay winget.
    pub winget_exe: Option<Option<PathBuf>>,
    /// Código de salida de winget por programa, para explicar lo que siga faltando.
    pub winget_codes: Vec<(Package, Result<Option<i32>, String>)>,
    /// «Ahora no» en la tarjeta de lo que falta (hasta el próximo arranque).
    pub deps_dismissed: bool,
    pub uninstall: UninstallState,
    /// Desinstalación confirmada: al salir se lanza el ayudante que borra las carpetas
    /// (`Some(true)` si borra también los ajustes y la sesión).
    pub cleanup_on_exit: Option<bool>,
    /// Desinstalación borrando los datos: no se vuelve a guardar nada.
    pub skip_saving: bool,
}

impl InstallUi {
    /// Estado al arrancar: dónde corre el exe y qué ofrecer.
    pub fn at_startup(run_without_install: bool, relaunched: bool) -> Self {
        let exe = std::env::current_exe().ok();
        let dir = crate::update::expected_install_dir();
        let installed_copy = match (&exe, &dir) {
            (Some(exe), Some(dir)) => crate::update::is_installed_copy(exe, dir),
            _ => false,
        };
        let dev_build = exe.as_deref().is_none_or(install::is_dev_build);
        // Leer la versión instalada sólo si de verdad puede tocar preguntar.
        let first_run = match (&exe, &dir) {
            (Some(exe), Some(dir)) if !dev_build && !relaunched && !installed_copy => {
                install::decide_first_run(&FirstRunInput {
                    exe,
                    install_dir: Some(dir),
                    dev_build,
                    relaunched,
                    run_without_install,
                    installed: install::installed_in(dir),
                    current: crate::update::current_version(),
                })
            }
            _ => FirstRun::Continue,
        };
        log::info!("instalación: copia instalada {installed_copy}, primera pantalla {first_run:?}");
        Self {
            first_run: (first_run != FirstRun::Continue).then_some(first_run),
            installed_copy,
            dev_build,
            ..Self::default()
        }
    }
}

impl App {
    pub(super) fn handle_install_event(&mut self, ev: InstallEvent) {
        match ev {
            InstallEvent::Copied(Ok(exe)) => self.finish_install(exe),
            InstallEvent::Copied(Err(err)) => {
                log::warn!("no se pudo instalar: {err}");
                self.install.copy = CopyState::Failed(format!("No se pudo instalar: {err}"));
            }
            InstallEvent::WingetStep { index, total, pkg } => {
                self.install.winget = WingetState::Running { index, total, pkg };
            }
            InstallEvent::WingetResult { pkg, code } => self.install.winget_codes.push((pkg, code)),
            InstallEvent::WingetFinished => self.finish_winget(),
            InstallEvent::Revoked => self.pending_quit = true,
        }
    }

    /// «Usar sin instalar»: se recuerda para no volver a preguntar al arrancar.
    pub(super) fn choose_run_without_install(&mut self) {
        self.cfg.run_without_install = true;
        self.mark_dirty();
        self.install.first_run = None;
    }

    /// Copia el exe a la carpeta de instalación y crea los accesos, en segundo plano.
    pub(super) fn start_install(&mut self) {
        if self.install.copy == CopyState::Copying {
            return;
        }
        self.install.copy = CopyState::Copying;
        let desktop = self.install.desktop_shortcut;
        let b = self.bridge.clone();
        self.bridge.rt.spawn_blocking(move || {
            let result = install::install_here(desktop).map_err(|e| format!("{e:#}"));
            b.send(Event::Install(InstallEvent::Copied(result)));
        });
    }

    /// Instalada con éxito: olvida «Usar sin instalar» para volver a ofrecer instalar si luego
    /// se desinstala sin borrar los datos, lo guarda ya (antes de cerrar) y abre la copia
    /// instalada.
    fn finish_install(&mut self, exe: PathBuf) {
        if self.cfg.run_without_install {
            self.cfg.run_without_install = false;
            self.save_config();
        }
        self.open_installed_copy(exe);
    }

    /// Abre la copia instalada que ya había (igual o más nueva) y cierra ésta.
    pub(super) fn open_existing_install(&mut self) {
        match crate::update::expected_install_dir() {
            Some(dir) => self.open_installed_copy(dir.join(crate::update::EXE_FILENAME)),
            None => {
                self.install.copy =
                    CopyState::Failed("No se encontró la carpeta de instalación.".into())
            }
        }
    }

    /// Relanza `exe` (que espera a que ésta se cierre y suelte la instancia única) y sale.
    fn open_installed_copy(&mut self, exe: PathBuf) {
        if let Err(err) = crate::win::spawn_relaunch_breakaway(&exe, std::process::id()) {
            log::warn!("no se pudo abrir la copia instalada: {err:#}");
            self.install.copy = CopyState::Failed(
                "Purpura está instalada, pero no se pudo abrir: ábrela desde el menú Inicio."
                    .into(),
            );
            return;
        }
        self.pending_quit = true;
    }

    /// Lo que falta para ver directos, en el orden en que se instala.
    pub(super) fn missing_tools(&self) -> Vec<Package> {
        winget::missing(self.tools.streamlink.is_some(), self.tools.mpv.is_some())
    }

    pub(super) fn winget_exe(&mut self) -> Option<PathBuf> {
        self.install
            .winget_exe
            .get_or_insert_with(winget::find_winget)
            .clone()
    }

    /// Instala con winget lo que falta, uno tras otro, en un hilo aparte.
    pub(super) fn start_winget(&mut self) {
        let packages = self.missing_tools();
        let Some(exe) = self.winget_exe() else {
            return;
        };
        if packages.is_empty() || matches!(self.install.winget, WingetState::Running { .. }) {
            return;
        }
        let total = packages.len();
        self.install.winget = WingetState::Running {
            index: 0,
            total,
            pkg: packages[0],
        };
        self.install.winget_codes.clear();
        let b = self.bridge.clone();
        self.bridge.rt.spawn_blocking(move || {
            for (index, pkg) in packages.into_iter().enumerate() {
                b.send(Event::Install(InstallEvent::WingetStep {
                    index,
                    total,
                    pkg,
                }));
                let code = winget::install(&exe, pkg).map_err(|e| e.to_string());
                b.send(Event::Install(InstallEvent::WingetResult { pkg, code }));
            }
            b.send(Event::Install(InstallEvent::WingetFinished));
        });
    }

    /// Tras winget: vacía las rutas propias que ya no existen, vuelve a detectar sin reiniciar y
    /// explica lo que siga faltando.
    fn finish_winget(&mut self) {
        for custom in [&mut self.cfg.streamlink_path, &mut self.cfg.mpv_path] {
            if winget::is_stale_custom_path(custom) {
                custom.clear();
                self.cfg_dirty = true;
            }
        }
        self.redetect_tools();
        let failures = self
            .missing_tools()
            .into_iter()
            .map(|pkg| (pkg, self.winget_failure(pkg)))
            .collect();
        self.install.winget = WingetState::Done { failures };
    }

    fn winget_failure(&self, pkg: Package) -> String {
        let code = self
            .install
            .winget_codes
            .iter()
            .rev()
            .find(|(p, _)| *p == pkg)
            .map(|(_, code)| code.clone());
        match code {
            Some(Ok(code)) => winget::failure_text(pkg, code),
            Some(Err(err)) => format!("No se pudo ejecutar winget para {}: {err}", pkg.name()),
            None => format!("{} no se llegó a instalar.", pkg.name()),
        }
    }

    /// Desinstalación confirmada: quita accesos e identidad ya, deja preparada la limpieza de
    /// carpetas para cuando Purpura se cierre y, si se borran los datos, revoca antes el token.
    pub(super) fn confirm_uninstall(&mut self, delete_data: bool) {
        if delete_data && !self.session_checked {
            // Sin saber aún si hay sesión no se puede revocar su token antes de borrarla.
            log::warn!("desinstalar: la sesión aún se está comprobando; no se desinstala");
            return;
        }
        let dirs = match install::uninstall::planned_dirs(delete_data) {
            Ok(dirs) => dirs,
            Err(err) => {
                log::warn!("desinstalación cancelada: {err:#}");
                self.install.uninstall =
                    UninstallState::Failed(format!("No se pudo desinstalar: {err:#}"));
                return;
            }
        };
        // `planned_dirs` pone primero la carpeta de instalación.
        let installed_exe = dirs
            .first()
            .map(|dir| dir.join(crate::update::EXE_FILENAME))
            .unwrap_or_default();
        for failure in install::uninstall::remove_shortcuts_and_identity(&installed_exe) {
            log::warn!("desinstalar: no se pudo quitar {failure}");
        }
        log::info!("desinstalar: al salir se borran {dirs:?}");
        self.install.cleanup_on_exit = Some(delete_data);
        self.install.skip_saving = delete_data;
        self.install.uninstall = UninstallState::Leaving;
        match self.session().filter(|_| delete_data) {
            Some(s) => {
                let (b, http) = (self.bridge.clone(), self.http.clone());
                self.bridge.spawn(async move {
                    let revoke = crate::auth::revoke(&http, &s.client_id, &s.access_token);
                    if tokio::time::timeout(REVOKE_TIMEOUT, revoke).await.is_err() {
                        log::warn!("desinstalar: la revocación del token no respondió a tiempo");
                    }
                    b.send(Event::Install(InstallEvent::Revoked));
                });
            }
            None => self.pending_quit = true,
        }
    }

    /// Al cerrar tras desinstalar: lanza el ayudante que borra las carpetas.
    pub(super) fn run_uninstall_cleanup(&mut self) {
        let Some(delete_data) = self.install.cleanup_on_exit.take() else {
            return;
        };
        match install::uninstall::spawn_cleanup(delete_data) {
            Ok(child) => log::info!("desinstalar: limpieza en marcha (pid {})", child.id()),
            Err(err) => log::error!("desinstalar: {err:#}"),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::app::chat_pause::test_support::test_app;
    use crate::test_support::TempDir;
    use eframe::egui;

    /// Dibuja una vez con `draw` y devuelve los textos pintados y la espera de repintado.
    pub(in crate::app) fn render(
        app: &mut App,
        time: f64,
        mut draw: impl FnMut(&mut App, &mut egui::Ui),
    ) -> (Vec<String>, Duration) {
        let ctx = app.bridge.ctx.clone();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1000.0, 700.0),
            )),
            time: Some(time),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| draw(app, ui));
        out.textures_delta.clear();
        let texts = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        (texts, delay)
    }

    #[test]
    fn failed_copy_is_shown_and_does_not_quit() {
        let mut app = test_app();
        app.install.copy = CopyState::Copying;
        app.handle_install_event(InstallEvent::Copied(Err("disco lleno".into())));
        assert_eq!(
            app.install.copy,
            CopyState::Failed("No se pudo instalar: disco lleno".into())
        );
        assert!(!app.pending_quit);
    }

    #[test]
    fn winget_steps_move_the_progress() {
        let mut app = test_app();
        app.handle_install_event(InstallEvent::WingetStep {
            index: 1,
            total: 2,
            pkg: Package::Mpv,
        });
        assert_eq!(
            app.install.winget,
            WingetState::Running {
                index: 1,
                total: 2,
                pkg: Package::Mpv
            }
        );
    }

    #[test]
    fn after_winget_stale_custom_paths_are_cleared_and_failures_explained() {
        let tmp = TempDir::new("winget-rutas");
        let real = tmp.path().join("mpv.exe");
        std::fs::write(&real, b"MZ").unwrap();
        let mut app = test_app();
        app.cfg.streamlink_path = tmp.path().join("ya-no-esta.exe").display().to_string();
        app.cfg.mpv_path = real.display().to_string();
        app.install.winget_codes = vec![(Package::Streamlink, Ok(Some(1223)))];
        app.handle_install_event(InstallEvent::WingetFinished);
        assert!(
            app.cfg.streamlink_path.is_empty(),
            "ruta propia rota vaciada"
        );
        assert_eq!(
            app.cfg.mpv_path,
            real.display().to_string(),
            "la válida se queda"
        );
        assert_eq!(app.tools.mpv.as_deref(), Some(real.as_path()));
        if app.tools.streamlink.is_none() {
            let WingetState::Done { failures } = &app.install.winget else {
                panic!("winget no terminó: {:?}", app.install.winget);
            };
            assert_eq!(
                failures,
                &vec![(
                    Package::Streamlink,
                    "Cancelaste el permiso de Windows: Streamlink no se instaló.".to_string()
                )]
            );
        }
    }

    #[test]
    fn revoked_token_closes_purpura() {
        let mut app = test_app();
        app.handle_install_event(InstallEvent::Revoked);
        assert!(app.pending_quit);
    }
}
