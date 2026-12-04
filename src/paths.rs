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

/// Crea todas las carpetas necesarias. Los errores se registran pero no son fatales.
pub fn ensure_all() {
    for dir in [data_dir(), cache_dir(), video_cache_dir(), logs_dir()] {
        if let Err(err) = std::fs::create_dir_all(&dir) {
            log::warn!("no se pudo crear {}: {err}", dir.display());
        }
    }
}
