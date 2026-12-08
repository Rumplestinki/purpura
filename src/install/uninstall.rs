//! Desinstalar desde Ajustes. Al confirmar se quitan los accesos directos y la identidad de los
//! avisos; las carpetas se borran cuando Purpura ya se ha cerrado, con una copia de la propia
//! Purpura en `%TEMP%` que arranca con un argumento interno (sin consola ni scripts): espera a
//! que se cierre la original, vuelve a calcular y comprobar las carpetas y reintenta hasta poder
//! borrar la de instalación (señal de que el exe ya no está en marcha); entonces borra las demás.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context;
use windows_registry::CURRENT_USER;

/// Argumento interno con el que la copia de `%TEMP%` arranca como ayudante, seguido del PID de
/// la Purpura que se desinstala.
pub const CLEANUP_ARG: &str = "--limpiar-desinstalacion";
/// Con él, el ayudante borra también la configuración y la sesión.
const DELETE_DATA_ARG: &str = "--borrar-datos";
/// Intentos del ayudante, uno por segundo: Purpura tarda menos de eso en cerrarse.
const CLEANUP_TRIES: u32 = 60;
const CLEANUP_RETRY: Duration = Duration::from_secs(1);
/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`.
const HRESULT_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// Carpeta que no se deja borrar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectedPath {
    Empty,
    Relative(PathBuf),
    Root(PathBuf),
    NotAllowed(PathBuf),
}

impl std::fmt::Display for RejectedPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "ruta vacía"),
            Self::Relative(p) => write!(f, "ruta relativa {}", p.display()),
            Self::Root(p) => write!(f, "raíz de unidad {}", p.display()),
            Self::NotAllowed(p) => write!(f, "carpeta no permitida {}", p.display()),
        }
    }
}

/// Las únicas carpetas que puede borrar la desinstalación: la de instalación, la de cachés y
/// registros y, sólo con la casilla marcada, la de configuración y sesión.
pub fn allowed_dirs(local_appdata: &Path, appdata: &Path, delete_data: bool) -> Vec<PathBuf> {
    let mut dirs = vec![
        local_appdata.join("Programs").join("Purpura"),
        local_appdata.join("Purpura"),
    ];
    if delete_data {
        dirs.push(appdata.join("Purpura"));
    }
    dirs
}

/// Comprueba cada carpeta: ni vacía, ni relativa, ni raíz, ni con `..`, y exactamente igual a
/// una de las permitidas. Devuelve la lista tal cual si todas pasan.
pub fn check_dirs(
    candidates: &[PathBuf],
    allowed: &[PathBuf],
) -> Result<Vec<PathBuf>, RejectedPath> {
    for path in candidates {
        check_dir(path, allowed)?;
    }
    Ok(candidates.to_vec())
}

fn check_dir(path: &Path, allowed: &[PathBuf]) -> Result<(), RejectedPath> {
    if path.as_os_str().is_empty() {
        return Err(RejectedPath::Empty);
    }
    if !path.is_absolute() {
        return Err(RejectedPath::Relative(path.to_path_buf()));
    }
    if path.parent().is_none() {
        return Err(RejectedPath::Root(path.to_path_buf()));
    }
    let dotted = path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    if dotted || !allowed.iter().any(|a| same_dir(a, path)) {
        return Err(RejectedPath::NotAllowed(path.to_path_buf()));
    }
    Ok(())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let text = |p: &Path| {
        p.as_os_str()
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_lowercase()
    };
    text(a) == text(b)
}

fn env_dir(name: &str) -> anyhow::Result<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .with_context(|| format!("falta %{name}%"))
}

/// Carpetas que se borrarán al salir, ya comprobadas; la primera es la de instalación. Se
/// comparan las que usa la app (`paths`, `update`) con las que salen del entorno.
pub fn planned_dirs(delete_data: bool) -> anyhow::Result<Vec<PathBuf>> {
    let allowed = allowed_dirs(&env_dir("LOCALAPPDATA")?, &env_dir("APPDATA")?, delete_data);
    let install = crate::update::expected_install_dir().context("falta %LOCALAPPDATA%")?;
    let mut candidates = vec![install, crate::paths::local_dir()];
    if delete_data {
        candidates.push(crate::paths::data_dir());
    }
    check_dirs(&candidates, &allowed).map_err(|e| anyhow::anyhow!("no se borra: {e}"))
}

/// Lo que la Purpura que se desinstala pide a su ayudante.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupRequest {
    pub parent_pid: u32,
    pub delete_data: bool,
}

impl CleanupRequest {
    /// `--limpiar-desinstalacion <pid> [--borrar-datos]`; `None` si no es el ayudante o el PID
    /// no vale.
    pub fn from_args(args: &[String]) -> Option<Self> {
        let at = args.iter().position(|a| a == CLEANUP_ARG)?;
        let parent_pid = args.get(at + 1)?.parse::<u32>().ok().filter(|&p| p != 0)?;
        Some(Self {
            parent_pid,
            delete_data: args.iter().any(|a| a == DELETE_DATA_ARG),
        })
    }

    fn to_args(self) -> Vec<String> {
        let mut args = vec![CLEANUP_ARG.to_string(), self.parent_pid.to_string()];
        if self.delete_data {
            args.push(DELETE_DATA_ARG.to_string());
        }
        args
    }
}

/// Copia el exe en marcha a `%TEMP%` y lo lanza como ayudante, oculto y fuera del job de
/// Purpura (si no, moriría con ella). La copia se queda en `%TEMP%`: un exe en marcha no puede
/// borrarse a sí mismo.
pub fn spawn_cleanup(delete_data: bool) -> anyhow::Result<std::process::Child> {
    let exe = std::env::current_exe().context("ruta del ejecutable actual")?;
    let temp = std::env::temp_dir();
    let helper = temp.join(format!("Purpura-desinstalar-{}.exe", std::process::id()));
    super::copy_contents(&exe, &helper)?;
    let request = CleanupRequest {
        parent_pid: std::process::id(),
        delete_data,
    };
    let mut command = Command::new(&helper);
    command
        .args(request.to_args())
        .current_dir(&temp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    super::spawn_detached(&mut command).context("lanzar la limpieza de la desinstalación")
}

/// El ayudante: espera a que se cierre la Purpura que se desinstala, vuelve a calcular y
/// comprobar las carpetas (las mismas reglas que al confirmar) y las borra. Devuelve el código
/// de salida.
pub fn run_cleanup(request: CleanupRequest) -> i32 {
    crate::win::wait_for_process_exit(request.parent_pid, CLEANUP_RETRY * CLEANUP_TRIES);
    match planned_dirs(request.delete_data) {
        Ok(dirs) if remove_dirs(&dirs, CLEANUP_TRIES, CLEANUP_RETRY) => 0,
        _ => 1,
    }
}

/// Intenta borrar las carpetas en orden hasta `tries` veces, con `delay` entre intentos.
pub fn remove_dirs(dirs: &[PathBuf], tries: u32, delay: Duration) -> bool {
    for attempt in 0..tries {
        if attempt > 0 {
            std::thread::sleep(delay);
        }
        if remove_in_order(dirs) {
            return true;
        }
    }
    false
}

/// La primera es la de instalación: mientras no se deja borrar (su exe sigue en marcha) no se
/// toca ninguna otra.
fn remove_in_order(dirs: &[PathBuf]) -> bool {
    let Some((install, rest)) = dirs.split_first() else {
        return true;
    };
    remove_dir(install) && rest.iter().filter(|dir| !remove_dir(dir)).count() == 0
}

fn remove_dir(dir: &Path) -> bool {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => true,
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Quita los accesos del menú Inicio y del escritorio que abren `installed_exe` y la identidad
/// de los avisos. Devuelve lo que no se pudo quitar (no detiene la desinstalación).
pub fn remove_shortcuts_and_identity(installed_exe: &Path) -> Vec<String> {
    let mut failures = Vec::new();
    let links = [super::start_menu_shortcut(), super::desktop_shortcut()];
    for lnk in links.into_iter().flatten().filter(|l| l.exists()) {
        if let Err(err) = remove_link_to(&lnk, installed_exe) {
            failures.push(format!("{}: {err:#}", lnk.display()));
        }
    }
    let key = format!(
        r"Software\Classes\AppUserModelId\{}",
        crate::desktop::APP_ID
    );
    match CURRENT_USER.remove_tree(&key) {
        Ok(()) => {}
        Err(err) if err.code().0 == HRESULT_NOT_FOUND => {}
        Err(err) => failures.push(format!("HKCU\\{key}: {err}")),
    }
    failures
}

/// Si `a` y `b` son el mismo fichero según sus rutas resueltas (la forma corta 8.3 y la larga
/// de una ruta resuelven igual). Si alguna no existe o no se puede resolver, no lo son.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Borra `lnk` sólo si abre `exe`: un `Purpura.lnk` que lleve a otra copia no es de ésta.
fn remove_link_to(lnk: &Path, exe: &Path) -> anyhow::Result<()> {
    let target = super::shortcut::target_of(lnk)?;
    if !same_file(&target, exe) {
        log::info!("se deja {}: abre {}", lnk.display(), target.display());
        return Ok(());
    }
    std::fs::remove_file(lnk).with_context(|| format!("borrar {}", lnk.display()))?;
    log::info!("quitado {}", lnk.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    const LOCAL: &str = r"C:\Users\ana\AppData\Local";
    const ROAMING: &str = r"C:\Users\ana\AppData\Roaming";

    fn allowed(delete_data: bool) -> Vec<PathBuf> {
        allowed_dirs(Path::new(LOCAL), Path::new(ROAMING), delete_data)
    }

    fn check(path: &str, delete_data: bool) -> Result<Vec<PathBuf>, RejectedPath> {
        check_dirs(&[PathBuf::from(path)], &allowed(delete_data))
    }

    #[test]
    fn accepts_exactly_the_three_purpura_folders() {
        for path in [
            r"C:\Users\ana\AppData\Local\Programs\Purpura",
            r"C:\Users\ana\AppData\Local\Purpura",
            r"c:\users\ana\appdata\local\purpura\",
            r"C:\Users\ana\AppData\Roaming\Purpura",
        ] {
            assert!(check(path, true).is_ok(), "{path}");
        }
    }

    #[test]
    fn rejects_empty_relative_roots_and_dotted_paths() {
        assert_eq!(check("", true), Err(RejectedPath::Empty));
        assert!(matches!(
            check("Purpura", true),
            Err(RejectedPath::Relative(_))
        ));
        assert!(matches!(
            check(r"C:Purpura", true),
            Err(RejectedPath::Relative(_))
        ));
        assert!(matches!(check(r"C:\", true), Err(RejectedPath::Root(_))));
        assert!(matches!(
            check(r"\\servidor\recurso", true),
            Err(RejectedPath::Root(_))
        ));
        assert!(matches!(
            check(r"C:\Users\ana\AppData\Local\Purpura\..\Purpura", true),
            Err(RejectedPath::NotAllowed(_))
        ));
    }

    #[test]
    fn rejects_anything_else_including_clips_and_parents() {
        for path in [
            r"C:\Users\ana\Videos\Purpura",
            r"C:\Users\ana\AppData\Local",
            r"C:\Users\ana\AppData\Local\Programs",
            r"C:\Users\ana\AppData\Local\Purpura\cache",
            r"C:\Users\ana\AppData\Roaming",
            r"C:\Users\ana",
        ] {
            assert!(
                matches!(check(path, true), Err(RejectedPath::NotAllowed(_))),
                "{path}"
            );
        }
    }

    #[test]
    fn config_folder_only_with_the_checkbox() {
        let roaming = r"C:\Users\ana\AppData\Roaming\Purpura";
        assert!(matches!(
            check(roaming, false),
            Err(RejectedPath::NotAllowed(_))
        ));
        assert!(check(roaming, true).is_ok());
        let mixed = [
            PathBuf::from(r"C:\Users\ana\AppData\Local\Programs\Purpura"),
            PathBuf::from(roaming),
        ];
        assert!(
            check_dirs(&mixed, &allowed(false)).is_err(),
            "una sola mala basta"
        );
    }

    #[test]
    fn cleanup_request_round_trips_and_rejects_bad_pids() {
        let s = |items: &[&str]| items.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        for delete_data in [false, true] {
            let request = CleanupRequest {
                parent_pid: 4321,
                delete_data,
            };
            assert_eq!(CleanupRequest::from_args(&request.to_args()), Some(request));
        }
        for args in [
            s(&[]),
            s(&["--channel", "ibai"]),
            s(&[CLEANUP_ARG]),
            s(&[CLEANUP_ARG, "0"]),
            s(&[CLEANUP_ARG, "abc", DELETE_DATA_ARG]),
            s(&[DELETE_DATA_ARG, "1234"]),
        ] {
            assert_eq!(CleanupRequest::from_args(&args), None, "{args:?}");
        }
    }

    #[test]
    fn only_shortcuts_to_this_install_are_removed() {
        let tmp = TempDir::new("desinstalar-accesos");
        let installed = tmp.path().join(r"Programs\Purpura\Purpura.exe");
        let other = tmp.path().join(r"Otra\Purpura.exe");
        for exe in [&installed, &other] {
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(exe, b"MZ").unwrap();
        }
        let mine = tmp.path().join("Mio.lnk");
        let theirs = tmp.path().join("Otro.lnk");
        super::super::shortcut::create(&mine, &installed).unwrap();
        super::super::shortcut::create(&theirs, &other).unwrap();

        remove_link_to(&mine, &installed).unwrap();
        remove_link_to(&theirs, &installed).unwrap();
        assert!(!mine.exists(), "el acceso a esta instalación se quita");
        assert!(theirs.exists(), "el que abre otra copia se deja");
    }

    fn folders_with_logs(tmp: &TempDir, names: &[&str]) -> Vec<PathBuf> {
        let dirs: Vec<PathBuf> = names.iter().map(|name| tmp.path().join(name)).collect();
        for dir in &dirs {
            std::fs::create_dir_all(dir.join("logs")).unwrap();
            std::fs::write(dir.join("logs").join("purpura.log"), b"x").unwrap();
        }
        dirs
    }

    #[test]
    fn remove_dirs_deletes_folders_with_awkward_names() {
        let tmp = TempDir::new("desinstalar-ayudante");
        let names = [
            "Programs & Purpura",
            "100% ^Purpura (caché)",
            "Hola!Purpura",
        ];
        let dirs = folders_with_logs(&tmp, &names);
        let missing = tmp.path().join("ya no está");
        let mut all = dirs.clone();
        all.push(missing);
        assert!(remove_dirs(&all, 1, Duration::ZERO));
        for dir in &dirs {
            assert!(!dir.exists(), "sigue {}", dir.display());
        }
    }

    #[test]
    fn remove_dirs_touches_nothing_else_while_the_install_folder_is_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        /// Sin `FILE_SHARE_DELETE`, como un exe en marcha: no se deja borrar.
        const FILE_SHARE_READ: u32 = 0x1;

        let tmp = TempDir::new("desinstalar-en-uso");
        let dirs = folders_with_logs(&tmp, &["Programs-Purpura", "Purpura"]);
        let in_use = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(dirs[0].join("logs").join("purpura.log"))
            .unwrap();
        assert!(!remove_dirs(&dirs, 2, Duration::from_millis(10)));
        assert!(
            dirs[1].exists(),
            "no se borra nada más hasta poder con la primera"
        );

        drop(in_use);
        assert!(remove_dirs(&dirs, 1, Duration::ZERO));
        assert!(!dirs[0].exists() && !dirs[1].exists());
    }
}
