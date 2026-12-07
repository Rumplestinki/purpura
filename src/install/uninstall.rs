//! Desinstalar desde Ajustes. Al confirmar se quitan los accesos directos y la identidad de los
//! avisos; las carpetas se borran cuando Purpura ya se ha cerrado, con un `cmd.exe` oculto que
//! reintenta hasta poder borrar la de instalación (señal de que el exe ya no está en marcha) y
//! entonces borra las demás. Las rutas le llegan por variables de entorno, así que `&`, `%` o
//! `^` en el nombre de usuario no cambian la orden.

use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context;
use windows_registry::CURRENT_USER;

/// Prefijo de las variables con las carpetas que borra el ayudante (`…_1` es la de instalación).
pub const CLEANUP_ENV_PREFIX: &str = "PURPURA_BORRAR_";
/// Intentos del ayudante, uno por segundo: Purpura tarda menos de eso en cerrarse.
const CLEANUP_TRIES: u32 = 60;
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

/// Orden para `cmd.exe /v:on`: intenta borrar la carpeta de instalación cada segundo; cuando
/// lo consigue (Purpura ya salió), borra las demás y termina en cuanto no queda ninguna.
pub fn cleanup_command(count: usize) -> String {
    let var = |i: usize| format!("\"!{CLEANUP_ENV_PREFIX}{i}!\"");
    let rd = |i: usize| format!("rd /s /q {} 2>nul", var(i));
    let all_gone: String = (1..=count)
        .map(|i| format!("if not exist {} ", var(i)))
        .collect();
    let mut after: Vec<String> = (2..=count).map(rd).collect();
    after.push(format!("{all_gone}exit 0"));
    // El `if` va entre paréntesis: sin ellos, `& ping` sería parte del `if` y, mientras Purpura
    // sigue abierta, los intentos se agotarían en milisegundos sin esperar a que se cierre.
    format!(
        "for /l %i in (1,1,{CLEANUP_TRIES}) do @({} & (if not exist {} ({})) & ping -n 2 127.0.0.1 >nul)",
        rd(1),
        var(1),
        after.join(" & ")
    )
}

fn cmd_exe() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join(r"System32\cmd.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("cmd.exe"))
}

/// Lanza el ayudante oculto y fuera del job de Purpura (si no, moriría con ella).
pub fn spawn_cleanup(dirs: &[PathBuf]) -> anyhow::Result<std::process::Child> {
    anyhow::ensure!(!dirs.is_empty(), "no hay carpetas que borrar");
    let mut command = Command::new(cmd_exe());
    command
        .raw_arg(format!(
            "/d /v:on /s /c \"{}\"",
            cleanup_command(dirs.len())
        ))
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (i, dir) in dirs.iter().enumerate() {
        command.env(format!("{CLEANUP_ENV_PREFIX}{}", i + 1), dir);
    }
    super::spawn_detached(&mut command).context("lanzar la limpieza de la desinstalación")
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
    fn cleanup_command_names_variables_not_paths() {
        let command = cleanup_command(3);
        for i in 1..=3 {
            assert!(
                command.contains(&format!("!{CLEANUP_ENV_PREFIX}{i}!")),
                "{command}"
            );
        }
        assert!(!command.contains(r"C:\"));
        assert!(command.starts_with("for /l %i in (1,1,60) do @(rd /s /q \"!PURPURA_BORRAR_1!\""));
        assert!(command.contains("exit 0"));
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

    #[test]
    fn helper_deletes_folders_with_awkward_names() {
        let tmp = TempDir::new("desinstalar-ayudante");
        let dirs: Vec<PathBuf> = [
            "Programs & Purpura",
            "100% ^Purpura (caché)",
            "Hola!Purpura",
        ]
        .iter()
        .map(|name| tmp.path().join(name))
        .collect();
        for dir in &dirs {
            std::fs::create_dir_all(dir.join("logs")).unwrap();
            std::fs::write(dir.join("logs").join("purpura.log"), b"x").unwrap();
        }
        let status = spawn_cleanup(&dirs)
            .expect("lanzar el ayudante")
            .wait()
            .expect("esperar al ayudante");
        assert!(status.success(), "{status:?}");
        for dir in &dirs {
            assert!(!dir.exists(), "sigue {}", dir.display());
        }
    }
}
