//! Rutas de datos de la aplicación (configuración, caché, registros y clips).

use std::path::PathBuf;

const APP_DIR: &str = "Purpura";

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// `%APPDATA%\Purpura`: configuración y sesión cifrada.
pub fn data_dir() -> PathBuf {
    env_dir("APPDATA").join(APP_DIR)
}

/// `%LOCALAPPDATA%\Purpura\cache`: imágenes descargadas (emotes, avatares).
pub fn cache_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join(APP_DIR).join("cache")
}

/// `%LOCALAPPDATA%\Purpura\mpv-cache`: caché de vídeo en disco para retroceder el directo.
pub fn video_cache_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join(APP_DIR).join("mpv-cache")
}

/// `%LOCALAPPDATA%\Purpura\logs`.
pub fn logs_dir() -> PathBuf {
    env_dir("LOCALAPPDATA").join(APP_DIR).join("logs")
}

/// Carpeta por defecto para los clips locales: `%USERPROFILE%\Videos\Purpura`.
pub fn default_clips_dir() -> PathBuf {
    env_dir("USERPROFILE").join("Videos").join(APP_DIR)
}

/// Crea las carpetas indicadas y devuelve las rutas que fallaron junto a su error.
fn ensure_dirs(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<(PathBuf, std::io::Error)> {
    let mut errors = Vec::new();
    for dir in dirs {
        if let Err(err) = std::fs::create_dir_all(&dir) {
            errors.push((dir, err));
        }
    }
    errors
}

/// Crea todas las carpetas necesarias y devuelve los errores para registrarlos tras iniciar el log.
pub fn ensure_all() -> Vec<(PathBuf, std::io::Error)> {
    ensure_dirs([data_dir(), cache_dir(), video_cache_dir(), logs_dir()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_dirs_returns_errors_without_panicking() {
        let base = std::env::temp_dir().join(format!("purpura-paths-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("crear carpeta base de prueba");
        let blocker = base.join("archivo");
        std::fs::write(&blocker, b"x").expect("crear archivo bloqueante");

        let ok_dir = base.join("valida");
        let bad_dir = blocker.join("imposible");
        let errors = ensure_dirs([ok_dir.clone(), bad_dir.clone()]);

        assert!(ok_dir.is_dir(), "la carpeta válida debe crearse");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, bad_dir);
        let _ = std::fs::remove_dir_all(&base);
    }
}
