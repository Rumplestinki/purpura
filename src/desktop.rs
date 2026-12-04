//! Integración con el escritorio de Windows: identidad para las notificaciones, inicio con
//! Windows, una sola instancia (la segunda despierta a la primera) y estado de la batería.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, WAIT_OBJECT_0};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
    WaitForSingleObject,
};
use windows::core::HSTRING;
use windows_registry::CURRENT_USER;

/// Identificador de la app para Windows (nombre e icono de las notificaciones).
pub const APP_ID: &str = "Purpura.Twitch";
const APP_NAME: &str = "Purpura";
const INSTANCE_MUTEX: &str = r"Local\Purpura.Twitch.Instancia";
const SHOW_EVENT: &str = r"Local\Purpura.Twitch.Mostrar";
/// Archivo clásico en `data_dir()` para compatibilidad si existiera de una versión anterior.
const PENDING_CHANNEL_FILE: &str = "canal-pendiente.txt";
/// Prefijo de los archivos por petición en `data_dir()` para que dos `--channel` seguidos no se pisen.
const PENDING_CHANNEL_PREFIX: &str = "canal-pendiente-";
/// Extensión final de los archivos de canal pendiente ya renombrados de forma atómica.
const PENDING_CHANNEL_EXT: &str = ".txt";
/// Tope de bytes al leer un canal pendiente: 6 canales de mosaico (~25 caracteres c/u) con margen de sobra.
const MAX_PENDING_CHANNEL_BYTES: usize = 512;
/// Antigüedad máxima aceptada (30 s): cubre arranques lentos y descarta restos de sesiones previas.
const PENDING_CHANNEL_MAX_AGE: Duration = Duration::from_secs(30);

static PENDING_WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_pending_filename(now: SystemTime) -> String {
    let ms = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = PENDING_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "{PENDING_CHANNEL_PREFIX}{ms:016}-{}-{seq:04}{PENDING_CHANNEL_EXT}",
        std::process::id()
    )
}

fn is_pending_channel_file(name: &str) -> bool {
    name == PENDING_CHANNEL_FILE
        || (name.starts_with(PENDING_CHANNEL_PREFIX) && name.ends_with(PENDING_CHANNEL_EXT))
}

fn list_pending_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(is_pending_channel_file))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

fn remove_pending_file(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("no se pudo borrar {}: {err}", path.display());
    }
}

/// Valida uno o varios nombres de canal separados por comas usando `parse_channel`.
pub fn validate_channel_arg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PENDING_CHANNEL_BYTES {
        return None;
    }
    let list: Vec<String> = trimmed
        .split(',')
        .map(crate::app::parse_channel)
        .collect::<Option<_>>()?;
    (!list.is_empty()).then(|| list.join(","))
}

/// Escribe de forma atómica (`.tmp` + `rename`) un archivo único con los canales validados en `dir`.
pub fn write_pending_channel_in(dir: &Path, raw: &str) -> anyhow::Result<String> {
    let validated =
        validate_channel_arg(raw).context("el argumento --channel no contiene canales válidos")?;
    std::fs::create_dir_all(dir).with_context(|| format!("crear {}", dir.display()))?;
    let name = next_pending_filename(SystemTime::now());
    let target = dir.join(&name);
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, validated.as_bytes())
        .with_context(|| format!("escribir {}", tmp.display()))?;
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("reemplazar {}", target.display()));
    }
    Ok(validated)
}

/// Guarda en `data_dir()` los canales validados para la instancia de Purpura ya abierta.
pub fn write_pending_channel(raw: &str) -> anyhow::Result<String> {
    write_pending_channel_in(&crate::paths::data_dir(), raw)
}

fn read_checked_pending(file: File, path: &Path, now: SystemTime) -> (Option<String>, bool) {
    let Ok(meta) = file.metadata() else {
        log::warn!("no se pudieron leer los metadatos de {}", path.display());
        return (None, true);
    };
    if !meta.is_file() {
        log::warn!(
            "se ignora {} porque no es un archivo normal",
            path.display()
        );
        return (None, false);
    }
    if let Ok(modified) = meta.modified()
        && now.duration_since(modified).unwrap_or(Duration::ZERO) > PENDING_CHANNEL_MAX_AGE
    {
        log::warn!(
            "se descarta {} por superar la antigüedad máxima",
            path.display()
        );
        return (None, true);
    }
    let mut buf = Vec::with_capacity(MAX_PENDING_CHANNEL_BYTES + 1);
    if let Err(err) = file
        .take((MAX_PENDING_CHANNEL_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        log::warn!("no se pudo leer {}: {err}", path.display());
        return (None, true);
    }
    if buf.len() > MAX_PENDING_CHANNEL_BYTES {
        log::warn!(
            "se descarta {} por superar {MAX_PENDING_CHANNEL_BYTES} bytes",
            path.display()
        );
        return (None, true);
    }
    let Ok(content) = String::from_utf8(buf) else {
        log::warn!("contenido no UTF-8 en {} (se descarta)", path.display());
        return (None, true);
    };
    match validate_channel_arg(&content) {
        Some(valid) => (Some(valid), true),
        None => {
            log::warn!("contenido inválido en {} (se descarta)", path.display());
            (None, true)
        }
    }
}

fn consume_pending_file(path: &Path, now: SystemTime) -> Option<String> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            log::warn!("no se pudo abrir {}: {err}", path.display());
            remove_pending_file(path);
            return None;
        }
    };
    let (valid, should_delete) = read_checked_pending(file, path, now);
    if should_delete {
        remove_pending_file(path);
    }
    valid
}

/// Lee, borra inmediatamente y revalida los archivos de canal pendiente en `dir` usando `now`.
pub fn take_pending_channel_in_at(dir: &Path, now: SystemTime) -> Option<String> {
    let mut combined = Vec::new();
    for path in list_pending_files(dir) {
        if let Some(valid) = consume_pending_file(&path, now) {
            combined.push(valid);
        }
    }
    (!combined.is_empty()).then(|| combined.join(","))
}

/// Lee, borra inmediatamente y revalida los archivos de canal pendiente en `dir`.
pub fn take_pending_channel_in(dir: &Path) -> Option<String> {
    take_pending_channel_in_at(dir, SystemTime::now())
}

/// Lee y borra los archivos de canal pendiente en `data_dir()` si otra instancia dejó canales.
pub fn take_pending_channel() -> Option<String> {
    take_pending_channel_in(&crate::paths::data_dir())
}

/// Registra nombre e icono para que las notificaciones salgan como «Purpura».
pub fn register_app_identity(icon_png: &std::path::Path) -> anyhow::Result<()> {
    let key = CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))
        .context("crear la clave del identificador de la app")?;
    key.set_string("DisplayName", APP_NAME)?;
    key.set_string("IconBackgroundColor", "0")?;
    key.set_string("IconUri", icon_png.to_string_lossy().as_ref())?;
    Ok(())
}

/// ¿Hay ya otra Purpura abierta? Si la hay, se le pide que se muestre y hay que salir.
pub fn another_instance_running() -> bool {
    let name = HSTRING::from(INSTANCE_MUTEX);
    // SAFETY: nombre válido durante la llamada; el handle se queda abierto a propósito hasta
    // que el proceso termina (es lo que marca la instancia).
    let created = unsafe { CreateMutexW(None, false, &name) };
    // SAFETY: lee el último error del hilo justo después de CreateMutexW.
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    match created {
        Ok(handle) if exists => {
            // SAFETY: handle propio y válido.
            unsafe {
                let _ = CloseHandle(handle);
            }
            true
        }
        _ => false,
    }
}

/// Pide a la Purpura que ya está abierta que muestre su ventana.
pub fn wake_other_instance() -> anyhow::Result<()> {
    let name = HSTRING::from(SHOW_EVENT);
    // SAFETY: nombre válido; sólo se pide permiso para señalar el evento.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &name) }
        .context("la otra ventana de Purpura no responde")?;
    // SAFETY: handle recién abierto.
    unsafe {
        let result = SetEvent(event);
        let _ = CloseHandle(event);
        result.context("avisar a la otra ventana")
    }
}

/// Hilo que espera a que otra instancia pida mostrar la ventana y llama a `on_show`.
pub fn listen_for_wake(on_show: impl Fn() + Send + 'static) -> anyhow::Result<()> {
    let name = HSTRING::from(SHOW_EVENT);
    // SAFETY: evento con nombre, de reinicio automático; vive lo que dure el proceso.
    let event = unsafe { CreateEventW(None, false, false, &name) }.context("crear el evento")?;
    let raw = event.0 as isize;
    std::thread::Builder::new()
        .name("despertar".into())
        .spawn(move || {
            let event = windows::Win32::Foundation::HANDLE(raw as *mut core::ffi::c_void);
            // SAFETY: el handle no se cierra nunca, así que sigue siendo válido.
            while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                on_show();
            }
        })
        .context("crear el hilo de espera")?;
    Ok(())
}

/// `Some(true)` si el equipo funciona con batería; `None` si no se sabe.
pub fn on_battery() -> Option<bool> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: estructura válida para escritura.
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    match status.ACLineStatus {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "purpura-desktop-test-{tag}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("crear carpeta temporal de prueba");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pending_channel_roundtrip_writes_reads_and_deletes_file() {
        let tmp = TempDir::new("roundtrip");
        let saved = write_pending_channel_in(&tmp.0, "Ibai").expect("debe guardar un canal válido");
        assert_eq!(saved, "ibai");

        let read = take_pending_channel_in(&tmp.0).expect("debe leer el canal guardado");
        assert_eq!(read, "ibai");
        assert!(
            !tmp.0.join(PENDING_CHANNEL_FILE).exists(),
            "al leerlo debe borrar canal-pendiente.txt de inmediato"
        );
        assert_eq!(
            take_pending_channel_in(&tmp.0),
            None,
            "una segunda lectura no debe devolver nada"
        );
    }

    #[test]
    fn pending_channel_rejects_empty_content_and_deletes_file() {
        let tmp = TempDir::new("empty");
        assert!(write_pending_channel_in(&tmp.0, "   ").is_err());

        std::fs::write(tmp.0.join(PENDING_CHANNEL_FILE), " \n\t ")
            .expect("escribir archivo vacío de prueba");
        assert_eq!(take_pending_channel_in(&tmp.0), None);
        assert!(
            !tmp.0.join(PENDING_CHANNEL_FILE).exists(),
            "el archivo vacío también debe borrarse al leerlo"
        );
    }

    #[test]
    fn pending_channel_rejects_invalid_login() {
        let tmp = TempDir::new("invalid");
        assert!(write_pending_channel_in(&tmp.0, "canal inválido!").is_err());
        assert!(write_pending_channel_in(&tmp.0, "ibai, no valido").is_err());

        std::fs::write(tmp.0.join(PENDING_CHANNEL_FILE), "canal inválido!")
            .expect("escribir archivo inválido de prueba");
        assert_eq!(take_pending_channel_in(&tmp.0), None);
        assert!(
            !tmp.0.join(PENDING_CHANNEL_FILE).exists(),
            "el archivo con entrada externa inválida debe borrarse"
        );
    }

    #[test]
    fn pending_channel_accepts_comma_separated_list() {
        let tmp = TempDir::new("list");
        let saved = write_pending_channel_in(&tmp.0, "Ibai, @xQc , twitch.tv/auronplay")
            .expect("debe aceptar varios canales separados por comas");
        assert_eq!(saved, "ibai,xqc,auronplay");

        let read = take_pending_channel_in(&tmp.0).expect("debe devolver la lista normalizada");
        assert_eq!(read, "ibai,xqc,auronplay");
    }

    #[test]
    fn pending_channel_discards_and_deletes_stale_file() {
        /// Margen de 1 segundo por encima de `PENDING_CHANNEL_MAX_AGE` para probar la caducidad.
        const STALE_MARGIN: Duration = Duration::from_secs(1);

        let tmp = TempDir::new("stale");
        write_pending_channel_in(&tmp.0, "ibai").expect("escribir canal pendiente");
        let future_now = SystemTime::now() + PENDING_CHANNEL_MAX_AGE + STALE_MARGIN;

        assert_eq!(
            take_pending_channel_in_at(&tmp.0, future_now),
            None,
            "un archivo más viejo que PENDING_CHANNEL_MAX_AGE debe descartarse"
        );
        let remaining: Vec<_> = std::fs::read_dir(&tmp.0)
            .expect("leer carpeta temporal")
            .flatten()
            .collect();
        assert!(
            remaining.is_empty(),
            "el archivo caducado debe borrarse del disco"
        );
    }

    #[test]
    fn pending_channel_discards_and_deletes_oversized_file() {
        /// Espacios sobrantes para superar `MAX_PENDING_CHANNEL_BYTES` aunque el trim sea corto.
        const PADDING_SPACES: usize = MAX_PENDING_CHANNEL_BYTES + 16;

        let tmp = TempDir::new("oversized");
        let payload = format!("ibai{}", " ".repeat(PADDING_SPACES));
        assert!(payload.len() > MAX_PENDING_CHANNEL_BYTES);
        let path = tmp.0.join(PENDING_CHANNEL_FILE);
        std::fs::write(&path, payload).expect("escribir archivo sobredimensionado");

        assert_eq!(
            take_pending_channel_in_at(&tmp.0, SystemTime::now()),
            None,
            "un archivo mayor de MAX_PENDING_CHANNEL_BYTES debe descartarse al leer acotado"
        );
        assert!(
            !path.exists(),
            "el archivo sobredimensionado debe borrarse del disco"
        );
    }

    #[test]
    fn pending_channel_preserves_two_consecutive_requests_in_order() {
        let tmp = TempDir::new("two");
        write_pending_channel_in(&tmp.0, "ibai").expect("primera petición");
        write_pending_channel_in(&tmp.0, "xqc").expect("segunda petición");

        let read = take_pending_channel_in(&tmp.0)
            .expect("ambas peticiones consecutivas deben combinarse sin pisarse");
        assert_eq!(read, "ibai,xqc");
        let remaining: Vec<_> = std::fs::read_dir(&tmp.0)
            .expect("leer carpeta temporal")
            .flatten()
            .collect();
        assert!(
            remaining.is_empty(),
            "todos los archivos consumidos deben borrarse"
        );
    }
}
