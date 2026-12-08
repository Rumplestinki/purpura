//! Instalarse desde el propio exe: decidir al arrancar si ofrecerlo, copiar el ejecutable a
//! `%LOCALAPPDATA%\Programs\Purpura`, crear los accesos directos y leer la versión de una copia
//! ya instalada. Desinstalar y winget están en sus submódulos.

pub mod shortcut;
pub mod uninstall;
pub mod winget;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::core::{HSTRING, w};

use crate::update::{self, Version};

/// Nombre de los accesos directos (el mismo que usaba `instalar.ps1`).
pub const SHORTCUT_NAME: &str = "Purpura.lnk";
/// `VS_FIXEDFILEINFO.dwSignature`.
const FIXED_SIGNATURE: u32 = 0xFEEF_04BD;
/// Evita que se abra una consola al lanzar procesos.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Lo que hay en la carpeta de instalación.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    Nothing,
    /// Copia sin recurso de versión (las anteriores a éste) o ilegible: cuenta como más antigua.
    Unknown,
    Version(Version),
}

/// Qué enseñar al arrancar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRun {
    /// Seguir sin preguntar nada.
    Continue,
    /// Ofrecer instalar; `replaces` indica que hay una copia más antigua que se sustituirá.
    OfferInstall { replaces: bool },
    /// Ya hay una copia instalada igual o más nueva: decirlo y ofrecer abrir esa.
    OfferInstalled(Version),
}

/// Datos con los que se decide la primera pantalla.
#[derive(Debug, Clone, Copy)]
pub struct FirstRunInput<'a> {
    pub exe: &'a Path,
    pub install_dir: Option<&'a Path>,
    /// Compilación de desarrollo (en `target\…` o con aserciones de depuración).
    pub dev_build: bool,
    /// Arranque con `--tras-actualizar` (relevo tras actualizar o instalar).
    pub relaunched: bool,
    /// El usuario ya eligió «Usar sin instalar».
    pub run_without_install: bool,
    pub installed: Installed,
    pub current: Version,
}

/// Decide la primera pantalla. `--selftest` nunca llega aquí: sale antes de abrir la ventana.
pub fn decide_first_run(input: &FirstRunInput) -> FirstRun {
    let Some(dir) = input.install_dir else {
        return FirstRun::Continue;
    };
    if input.dev_build
        || input.relaunched
        || input.run_without_install
        || update::is_installed_copy(input.exe, dir)
    {
        return FirstRun::Continue;
    }
    match input.installed {
        Installed::Version(v) if v >= input.current => FirstRun::OfferInstalled(v),
        Installed::Nothing => FirstRun::OfferInstall { replaces: false },
        Installed::Unknown | Installed::Version(_) => FirstRun::OfferInstall { replaces: true },
    }
}

/// ¿Es una compilación de desarrollo? Con aserciones de depuración, o un exe que está en
/// `target\release`, `target\debug` o `target\<plataforma>\release|debug`.
pub fn is_dev_build(exe: &Path) -> bool {
    cfg!(debug_assertions) || is_cargo_output(exe)
}

fn is_cargo_output(exe: &Path) -> bool {
    let named = |p: &Path, name: &str| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    };
    let Some(profile) = exe.parent() else {
        return false;
    };
    (named(profile, "release") || named(profile, "debug"))
        && profile.ancestors().skip(1).any(|p| named(p, "target"))
}

/// Versión del `Purpura.exe` que hay en `dir`, si lo hay.
pub fn installed_in(dir: &Path) -> Installed {
    let exe = dir.join(update::EXE_FILENAME);
    if !exe.is_file() {
        return Installed::Nothing;
    }
    file_version(&exe).map_or(Installed::Unknown, Installed::Version)
}

/// Versión de archivo (`VS_FIXEDFILEINFO`) de un ejecutable, si la lleva.
pub fn file_version(path: &Path) -> Option<Version> {
    let name = HSTRING::from(path);
    // SAFETY: `name` vive durante las llamadas; `buf` mide lo que pidió Windows y vive mientras
    // se lee el puntero que devuelve `VerQueryValueW`, que apunta dentro de `buf`. Sólo se lee
    // la estructura si Windows dice que cabe entera.
    unsafe {
        let size = GetFileVersionInfoSizeW(&name, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(&name, None, size, buf.as_mut_ptr().cast()).ok()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        let found = VerQueryValueW(buf.as_ptr().cast(), w!("\\"), &mut ptr, &mut len);
        if !found.as_bool() || ptr.is_null() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let info = std::ptr::read_unaligned(ptr.cast::<VS_FIXEDFILEINFO>());
        version_from_fixed(info.dwSignature, info.dwFileVersionMS, info.dwFileVersionLS)
    }
}

/// `major.minor` van en la palabra alta y baja de `ms`; `patch`, en la alta de `ls`.
pub fn version_from_fixed(signature: u32, ms: u32, ls: u32) -> Option<Version> {
    (signature == FIXED_SIGNATURE).then_some(Version {
        major: ms >> 16,
        minor: ms & 0xFFFF,
        patch: ls >> 16,
    })
}

/// Copia `src` como `Purpura.exe` en `dir`: primero a `Purpura.exe.new` y después sustituye la
/// que hubiera (con `.old` y vuelta atrás si falla, como el actualizador) o la renombra si aún
/// no había ninguna.
pub fn install_copy(src: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("crear {}", dir.display()))?;
    let staged = dir.join(update::NEW_EXE_FILENAME);
    let _ = std::fs::remove_file(&staged);
    copy_contents(src, &staged)?;
    let target = dir.join(update::EXE_FILENAME);
    if target.exists() {
        update::replace_executable_in_dir(dir, &staged)?;
    } else if let Err(err) = std::fs::rename(&staged, &target) {
        let _ = std::fs::remove_file(&staged);
        return Err(err).with_context(|| format!("renombrar a {}", target.display()));
    }
    Ok(target)
}

/// Escribe en `dst`, nuevo, sólo el contenido de `src`, como hace un instalador con los archivos
/// que extrae: no copia los flujos alternativos (`std::fs::copy` sí). La marca de «descargado
/// de internet» (`Zone.Identifier`) se queda en el archivo descargado, que no se toca.
pub fn copy_contents(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let context = || format!("copiar {} a {}", src.display(), dst.display());
    let mut from = std::fs::File::open(src).with_context(context)?;
    let mut to = std::fs::File::create(dst).with_context(context)?;
    std::io::copy(&mut from, &mut to).with_context(context)?;
    to.sync_all().with_context(context)
}

/// Acceso del menú Inicio dentro de `appdata` (la misma ruta que usaba `instalar.ps1`).
pub fn start_menu_shortcut_in(appdata: &Path) -> PathBuf {
    appdata
        .join(r"Microsoft\Windows\Start Menu\Programs")
        .join(SHORTCUT_NAME)
}

pub fn start_menu_shortcut() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| start_menu_shortcut_in(Path::new(&d)))
}

pub fn desktop_shortcut() -> Option<PathBuf> {
    shortcut::desktop_dir().map(|d| d.join(SHORTCUT_NAME))
}

/// Copia el exe en marcha a la carpeta de instalación y crea los accesos. Devuelve la ruta del
/// `Purpura.exe` instalado.
pub fn install_here(desktop: bool) -> anyhow::Result<PathBuf> {
    let src = std::env::current_exe().context("ruta del ejecutable actual")?;
    let dir = update::expected_install_dir().context("no se encontró %LOCALAPPDATA%")?;
    let exe = install_copy(&src, &dir)?;
    let menu = start_menu_shortcut().context("no se encontró la carpeta del menú Inicio")?;
    shortcut::create(&menu, &exe).context("crear el acceso del menú Inicio")?;
    if desktop {
        let link = desktop_shortcut().context("no se encontró el escritorio")?;
        shortcut::create(&link, &exe).context("crear el acceso del escritorio")?;
    }
    Ok(exe)
}

/// Lanza `command` fuera del job de Purpura (para que siga si Purpura se cierra) y sin consola.
/// Si Windows no deja salir del job, lo lanza dentro.
pub fn spawn_detached(command: &mut Command) -> std::io::Result<std::process::Child> {
    with_breakaway(command, Command::spawn)
}

/// Como `spawn_detached`, pero espera a que termine y recoge su salida.
pub fn output_detached(command: &mut Command) -> std::io::Result<std::process::Output> {
    with_breakaway(command, Command::output)
}

fn with_breakaway<T>(
    command: &mut Command,
    run: impl Fn(&mut Command) -> std::io::Result<T>,
) -> std::io::Result<T> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

    command.creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB.0);
    match run(command) {
        Ok(out) => Ok(out),
        Err(err) => {
            log::warn!("no se pudo lanzar fuera del job ({err}); se lanza dentro");
            command.creation_flags(CREATE_NO_WINDOW);
            run(command)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    const CURRENT: Version = Version {
        major: 0,
        minor: 6,
        patch: 0,
    };

    fn input<'a>(exe: &'a Path, dir: &'a Path, installed: Installed) -> FirstRunInput<'a> {
        FirstRunInput {
            exe,
            install_dir: Some(dir),
            dev_build: false,
            relaunched: false,
            run_without_install: false,
            installed,
            current: CURRENT,
        }
    }

    #[test]
    fn offers_install_when_running_from_downloads() {
        let dir = Path::new(r"C:\Users\ana\AppData\Local\Programs\Purpura");
        let exe = Path::new(r"C:\Users\ana\Downloads\Purpura-0.6.0-windows-x64.exe");
        assert_eq!(
            decide_first_run(&input(exe, dir, Installed::Nothing)),
            FirstRun::OfferInstall { replaces: false }
        );
        assert_eq!(
            decide_first_run(&input(exe, dir, Installed::Unknown)),
            FirstRun::OfferInstall { replaces: true },
            "una copia sin versión cuenta como más antigua"
        );
        let older = Version {
            major: 0,
            minor: 5,
            patch: 9,
        };
        assert_eq!(
            decide_first_run(&input(exe, dir, Installed::Version(older))),
            FirstRun::OfferInstall { replaces: true }
        );
    }

    #[test]
    fn offers_the_installed_copy_when_it_is_equal_or_newer() {
        let dir = Path::new(r"C:\Users\ana\AppData\Local\Programs\Purpura");
        let exe = Path::new(r"C:\Users\ana\Downloads\Purpura-0.6.0-windows-x64.exe");
        assert_eq!(
            decide_first_run(&input(exe, dir, Installed::Version(CURRENT))),
            FirstRun::OfferInstalled(CURRENT)
        );
        let newer = Version {
            major: 0,
            minor: 7,
            patch: 0,
        };
        assert_eq!(
            decide_first_run(&input(exe, dir, Installed::Version(newer))),
            FirstRun::OfferInstalled(newer)
        );
    }

    #[test]
    fn never_offers_in_dev_builds_relaunches_chosen_portable_or_installed_copy() {
        let dir = Path::new(r"C:\Users\ana\AppData\Local\Programs\Purpura");
        let exe = Path::new(r"C:\Users\ana\Downloads\Purpura.exe");
        let installed_exe = dir.join("purpura.EXE");
        let base = input(exe, dir, Installed::Nothing);
        for case in [
            FirstRunInput {
                dev_build: true,
                ..base
            },
            FirstRunInput {
                relaunched: true,
                ..base
            },
            FirstRunInput {
                run_without_install: true,
                ..base
            },
            FirstRunInput {
                install_dir: None,
                ..base
            },
            FirstRunInput {
                exe: &installed_exe,
                ..base
            },
        ] {
            assert_eq!(decide_first_run(&case), FirstRun::Continue, "{case:?}");
        }
    }

    #[test]
    fn cargo_output_folders_count_as_dev_builds() {
        for exe in [
            r"C:\src\purpura\target\release\purpura.exe",
            r"C:\src\purpura\target\debug\purpura.exe",
            r"C:\src\purpura\TARGET\x86_64-pc-windows-msvc\Release\purpura.exe",
        ] {
            assert!(is_cargo_output(Path::new(exe)), "{exe}");
        }
        for exe in [
            r"C:\Users\ana\Downloads\Purpura-0.6.0-windows-x64.exe",
            r"C:\Users\ana\release\Purpura.exe",
            r"C:\target\Purpura.exe",
        ] {
            assert!(!is_cargo_output(Path::new(exe)), "{exe}");
        }
    }

    #[test]
    fn fixed_file_info_becomes_a_version_only_with_its_signature() {
        assert_eq!(
            version_from_fixed(FIXED_SIGNATURE, 0x0000_0006, 0x0002_0000),
            Some(Version {
                major: 0,
                minor: 6,
                patch: 2
            })
        );
        assert_eq!(version_from_fixed(0, 6, 0), None);
    }

    #[test]
    fn reads_versions_of_real_files_and_none_without_resource() {
        let tmp = TempDir::new("version-archivo");
        let plain = tmp.path().join("sin-version.exe");
        std::fs::write(&plain, b"MZ").unwrap();
        assert_eq!(file_version(&plain), None);
        assert_eq!(installed_in(tmp.path()), Installed::Nothing);
        std::fs::write(tmp.path().join("Purpura.exe"), b"MZ").unwrap();
        assert_eq!(installed_in(tmp.path()), Installed::Unknown);

        let system = std::env::var_os("SystemRoot").expect("SystemRoot");
        let cmd = Path::new(&system).join(r"System32\cmd.exe");
        let version = file_version(&cmd).expect("cmd.exe lleva versión");
        assert!(version.major >= 6, "{version}");
    }

    fn zone_stream(path: &Path) -> std::ffi::OsString {
        let mut stream = path.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        stream
    }

    #[test]
    fn install_copy_creates_or_replaces_without_touching_the_download() {
        let tmp = TempDir::new("instalar-copia");
        let src = tmp.path().join("Purpura-0.6.0-windows-x64.exe");
        std::fs::write(&src, b"nueva").unwrap();
        let mark = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        std::fs::write(zone_stream(&src), mark).unwrap();
        let dir = tmp.path().join(r"Programs\Purpura");

        let exe = install_copy(&src, &dir).expect("primera instalación");
        assert_eq!(exe, dir.join("Purpura.exe"));
        assert_eq!(std::fs::read(&exe).unwrap(), b"nueva");
        assert_eq!(
            std::fs::read(zone_stream(&src)).unwrap(),
            mark,
            "el descargado conserva su marca"
        );
        assert!(
            std::fs::metadata(zone_stream(&exe)).is_err(),
            "la copia es un archivo nuevo, sin flujos del descargado"
        );

        std::fs::write(&src, b"otra").unwrap();
        install_copy(&src, &dir).expect("sustituir la instalada");
        assert_eq!(std::fs::read(&exe).unwrap(), b"otra");
        assert!(!dir.join("Purpura.exe.new").exists());
    }

    #[test]
    fn start_menu_shortcut_matches_the_old_script() {
        assert_eq!(
            start_menu_shortcut_in(Path::new(r"C:\Users\ana\AppData\Roaming")),
            PathBuf::from(
                r"C:\Users\ana\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Purpura.lnk"
            )
        );
    }
}
