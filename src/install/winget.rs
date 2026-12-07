//! Instalar Streamlink y mpv con winget desde la tarjeta de lo que falta. No se interpreta la
//! salida de winget (va traducida al idioma de Windows): el resultado se decide volviendo a
//! detectar los programas.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `ERROR_CANCELLED`: el usuario dijo que no al permiso de Windows.
const ERROR_CANCELLED: i32 = 1223;
/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)`.
const HRESULT_CANCELLED: i32 = 0x8007_04C7_u32 as i32;
/// Líneas finales de la salida de winget que se guardan en el registro si algo falla.
const LOG_TAIL_LINES: usize = 6;

/// Programa que Purpura necesita para ver directos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Package {
    Streamlink,
    Mpv,
}

impl Package {
    pub fn name(self) -> &'static str {
        match self {
            Self::Streamlink => "Streamlink",
            Self::Mpv => "mpv",
        }
    }

    pub fn winget_id(self) -> &'static str {
        match self {
            Self::Streamlink => "Streamlink.Streamlink",
            Self::Mpv => "shinchiro.mpv",
        }
    }

    /// Página oficial de descarga, para cuando no hay winget.
    pub fn download_page(self) -> &'static str {
        match self {
            Self::Streamlink => "https://streamlink.github.io/install.html#windows",
            Self::Mpv => "https://mpv.io/installation/",
        }
    }

    /// mpv sólo tiene instalador para todo el equipo: Windows pide permiso de administrador.
    pub fn needs_admin(self) -> bool {
        matches!(self, Self::Mpv)
    }

    /// Argumentos de `winget`: Streamlink por usuario (sin permiso de administrador), siempre
    /// del origen `winget` (no de la tienda) y sin preguntas, porque nadie ve su consola.
    pub fn winget_args(self) -> Vec<&'static str> {
        let mut args = vec!["install", "--id", self.winget_id(), "--exact"];
        if self == Self::Streamlink {
            args.extend(["--scope", "user"]);
        }
        args.extend([
            "--source",
            "winget",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ]);
        args
    }
}

/// Lo que falta, en el orden en que se instala: Streamlink primero (no pide permiso).
pub fn missing(streamlink_found: bool, mpv_found: bool) -> Vec<Package> {
    let mut list = Vec::new();
    if !streamlink_found {
        list.push(Package::Streamlink);
    }
    if !mpv_found {
        list.push(Package::Mpv);
    }
    list
}

/// ¿La ruta indicada a mano en Ajustes apunta a un archivo que ya no existe? Entonces la
/// detección automática no se usa, y tras instalar con winget hay que vaciarla.
pub fn is_stale_custom_path(custom: &str) -> bool {
    let custom = custom.trim();
    !custom.is_empty() && !Path::new(custom).is_file()
}

/// `winget.exe` es un alias de aplicación (un punto de reanálisis que `is_file` no sigue):
/// basta con que exista la entrada.
fn alias_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Busca `winget.exe` en el PATH y en `%LOCALAPPDATA%\Microsoft\WindowsApps`.
pub fn find_winget() -> Option<PathBuf> {
    let in_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|dir| dir.join("winget.exe"));
    let apps = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join(r"Microsoft\WindowsApps\winget.exe"));
    in_path.chain(apps).find(|p| alias_exists(p))
}

/// Instala `pkg` con winget, sin ventana y fuera del job de Purpura (cerrar Purpura no corta
/// un instalador a medias). Devuelve el código de salida (`None` si no lo hubo).
pub fn install(winget: &Path, pkg: Package) -> std::io::Result<Option<i32>> {
    let mut command = Command::new(winget);
    command
        .args(pkg.winget_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = super::output_detached(&mut command)?;
    let code = out.status.code();
    if code != Some(0) {
        let text = String::from_utf8_lossy(&out.stdout);
        let tail: Vec<&str> = text
            .lines()
            .map(|l| l.rsplit('\r').next().unwrap_or(l).trim())
            .filter(|l| !l.is_empty())
            .collect();
        let start = tail.len().saturating_sub(LOG_TAIL_LINES);
        log::warn!(
            "winget {} terminó con {code:?}: {}",
            pkg.winget_id(),
            tail[start..].join(" | ")
        );
    }
    Ok(code)
}

/// Texto para un programa que sigue faltando después de winget.
pub fn failure_text(pkg: Package, code: Option<i32>) -> String {
    let name = pkg.name();
    match code {
        Some(ERROR_CANCELLED | HRESULT_CANCELLED) => {
            format!("Cancelaste el permiso de Windows: {name} no se instaló.")
        }
        Some(0) => {
            format!("winget terminó, pero Purpura no encuentra {name}. Indica la ruta en Ajustes.")
        }
        Some(code) => format!(
            "No se pudo instalar {name} con winget (código 0x{:08X}).",
            code as u32
        ),
        None => format!("winget se cerró antes de terminar de instalar {name}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn winget_commands_are_exactly_the_agreed_ones() {
        assert_eq!(
            Package::Streamlink.winget_args().join(" "),
            "install --id Streamlink.Streamlink --exact --scope user --source winget \
             --accept-package-agreements --accept-source-agreements --disable-interactivity"
        );
        assert_eq!(
            Package::Mpv.winget_args().join(" "),
            "install --id shinchiro.mpv --exact --source winget \
             --accept-package-agreements --accept-source-agreements --disable-interactivity"
        );
        assert!(Package::Mpv.needs_admin());
        assert!(!Package::Streamlink.needs_admin());
    }

    #[test]
    fn missing_lists_streamlink_first() {
        assert_eq!(
            missing(false, false),
            vec![Package::Streamlink, Package::Mpv]
        );
        assert_eq!(missing(true, false), vec![Package::Mpv]);
        assert_eq!(missing(false, true), vec![Package::Streamlink]);
        assert!(missing(true, true).is_empty());
    }

    #[test]
    fn only_custom_paths_to_missing_files_are_stale() {
        let tmp = TempDir::new("ruta-propia");
        let exe = tmp.path().join("mpv.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        assert!(!is_stale_custom_path(""));
        assert!(!is_stale_custom_path("   "));
        assert!(!is_stale_custom_path(&exe.to_string_lossy()));
        assert!(is_stale_custom_path(
            &tmp.path().join("no-esta.exe").to_string_lossy()
        ));
        assert!(
            is_stale_custom_path(&tmp.path().to_string_lossy()),
            "una carpeta no es un ejecutable"
        );
    }

    #[test]
    fn failure_texts_explain_a_cancelled_permission() {
        for code in [ERROR_CANCELLED, HRESULT_CANCELLED] {
            assert_eq!(
                failure_text(Package::Mpv, Some(code)),
                "Cancelaste el permiso de Windows: mpv no se instaló."
            );
        }
        assert_eq!(
            failure_text(Package::Streamlink, Some(0x8A15_0014_u32 as i32)),
            "No se pudo instalar Streamlink con winget (código 0x8A150014)."
        );
        assert!(failure_text(Package::Mpv, None).contains("antes de terminar"));
        assert!(failure_text(Package::Mpv, Some(0)).contains("Indica la ruta"));
    }

    #[test]
    fn app_execution_aliases_count_as_present() {
        let tmp = TempDir::new("alias-winget");
        assert!(!alias_exists(&tmp.path().join("winget.exe")));
        std::fs::write(tmp.path().join("winget.exe"), b"").unwrap();
        assert!(alias_exists(&tmp.path().join("winget.exe")));
    }
}
