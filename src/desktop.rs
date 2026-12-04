//! Integración con el escritorio de Windows: identidad para las notificaciones, inicio con
//! Windows, una sola instancia (la segunda despierta a la primera) y estado de la batería.

use std::path::Path;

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
/// Archivo temporal en `data_dir()` para pasar `--channel` de una segunda instancia a la activa.
const PENDING_CHANNEL_FILE: &str = "canal-pendiente.txt";
/// Tamaño máximo en bytes aceptado para la lista de canales de `canal-pendiente.txt`.
const MAX_PENDING_CHANNEL_BYTES: usize = 512;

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

/// Escribe de forma atómica (`.tmp` + `rename`) los canales validados en `dir`.
pub fn write_pending_channel_in(dir: &Path, raw: &str) -> anyhow::Result<String> {
    let validated =
        validate_channel_arg(raw).context("el argumento --channel no contiene canales válidos")?;
    std::fs::create_dir_all(dir).with_context(|| format!("crear {}", dir.display()))?;
    let target = dir.join(PENDING_CHANNEL_FILE);
    let tmp = dir.join(format!("{PENDING_CHANNEL_FILE}.{}.tmp", std::process::id()));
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

/// Lee, borra inmediatamente y revalida `canal-pendiente.txt` en `dir`.
pub fn take_pending_channel_in(dir: &Path) -> Option<String> {
    let path = dir.join(PENDING_CHANNEL_FILE);
    let content = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            log::warn!("no se pudo leer {}: {err}", path.display());
            if let Err(rm_err) = std::fs::remove_file(&path) {
                log::warn!("no se pudo borrar {}: {rm_err}", path.display());
            }
            return None;
        }
    };
    if let Err(err) = std::fs::remove_file(&path) {
        log::warn!("no se pudo borrar {}: {err}", path.display());
    }
    match validate_channel_arg(&content) {
        Some(valid) => Some(valid),
        None => {
            log::warn!("contenido inválido en {} (se descarta)", path.display());
            None
        }
    }
}

/// Lee y borra `canal-pendiente.txt` en `data_dir()` si otra instancia dejó canales pendientes.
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
}
