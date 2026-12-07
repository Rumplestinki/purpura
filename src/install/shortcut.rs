//! Accesos directos (`.lnk`) con `IShellLinkW` por COM. COM se inicia en un hilo propio de
//! apartamento único: el de la interfaz ya lo tiene iniciado por winit (OLE) y los de tokio no
//! deben iniciarlo.

use std::path::{Path, PathBuf};

use anyhow::Context;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
};
use windows::core::{HSTRING, Interface};

const DESCRIPTION: &str = "Purpura: directos de Twitch con poco consumo";
/// Caracteres del búfer para leer el destino de un acceso (rutas largas incluidas).
const LINK_PATH_CHARS: usize = 1024;

/// Crea (o sustituye) el acceso `lnk` que abre `target` con su carpeta como carpeta de trabajo.
pub fn create(lnk: &Path, target: &Path) -> anyhow::Result<()> {
    let (lnk, target) = (lnk.to_path_buf(), target.to_path_buf());
    std::thread::Builder::new()
        .name("acceso-directo".into())
        .spawn(move || with_com(|| save_link(&lnk, &target)))
        .context("crear el hilo de los accesos directos")?
        .join()
        .map_err(|_| anyhow::anyhow!("el hilo de los accesos directos falló"))?
}

/// Ejecuta `f` con COM iniciado en este hilo (que debe ser uno nuevo) y lo cierra después.
fn with_com<T>(f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    // SAFETY: se llama en un hilo recién creado, una sola vez; se equilibra con `CoUninitialize`
    // cuando ya se han soltado todos los objetos COM que creó `f`.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .context("iniciar COM")?;
        let result = f();
        CoUninitialize();
        result
    }
}

fn save_link(lnk: &Path, target: &Path) -> anyhow::Result<()> {
    let workdir = target.parent().context("el ejecutable no tiene carpeta")?;
    if let Some(dir) = lnk.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("crear {}", dir.display()))?;
    }
    // SAFETY: COM está iniciado en este hilo (`with_com`); las cadenas viven durante cada
    // llamada y los objetos se sueltan al salir, antes de `CoUninitialize`.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("crear IShellLinkW")?;
        link.SetPath(&HSTRING::from(target))?;
        link.SetWorkingDirectory(&HSTRING::from(workdir))?;
        link.SetDescription(&HSTRING::from(DESCRIPTION))?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(lnk), true)
            .with_context(|| format!("guardar {}", lnk.display()))?;
    }
    Ok(())
}

/// Carpeta del escritorio del usuario (puede estar en OneDrive).
pub fn desktop_dir() -> Option<PathBuf> {
    // SAFETY: Windows devuelve una cadena que hay que liberar con `CoTaskMemFree`; se copia
    // antes de liberarla y no se vuelve a usar.
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.0 as *const _));
        path
    }
}

/// Destino guardado en el acceso `lnk` (para no borrar al desinstalar uno que abre otra cosa).
pub fn target_of(lnk: &Path) -> anyhow::Result<PathBuf> {
    let lnk = lnk.to_path_buf();
    std::thread::Builder::new()
        .name("acceso-directo".into())
        .spawn(move || with_com(|| read_target(&lnk)))
        .context("crear el hilo de los accesos directos")?
        .join()
        .map_err(|_| anyhow::anyhow!("el hilo de los accesos directos falló"))?
}

fn read_target(lnk: &Path) -> anyhow::Result<PathBuf> {
    let mut buf = [0u16; LINK_PATH_CHARS];
    // SAFETY: COM está iniciado en este hilo (`with_com`); `buf` vive durante `GetPath` y los
    // objetos se sueltan al salir, antes de `CoUninitialize`.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("crear IShellLinkW")?;
        let file: IPersistFile = link.cast()?;
        file.Load(&HSTRING::from(lnk), STGM_READ)
            .with_context(|| format!("leer {}", lnk.display()))?;
        link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn creates_and_replaces_a_shortcut_to_the_installed_exe() {
        let tmp = TempDir::new("acceso-directo");
        let exe = tmp.path().join(r"Programs\Purpura\Purpura.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"MZ").unwrap();
        let lnk = tmp.path().join(r"Menu Inicio\Programas\Purpura.lnk");
        // Rutas resueltas: si TEMP llega en forma corta 8.3, el acceso devuelve la larga.
        let resolved = |p: &Path| std::fs::canonicalize(p).unwrap();

        create(&lnk, &exe).expect("crear el acceso");
        assert!(lnk.is_file());
        assert_eq!(resolved(&target_of(&lnk).unwrap()), resolved(&exe));

        create(&lnk, &exe).expect("sustituir el acceso");
        assert_eq!(resolved(&target_of(&lnk).unwrap()), resolved(&exe));
        assert!(target_of(&tmp.path().join("no-esta.lnk")).is_err());
    }

    #[test]
    fn finds_the_desktop_folder() {
        let desktop = desktop_dir().expect("el usuario tiene escritorio");
        assert!(desktop.is_absolute(), "{}", desktop.display());
    }
}
