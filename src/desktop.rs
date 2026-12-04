//! Integración con el escritorio de Windows: identidad para las notificaciones, inicio con
//! Windows, una sola instancia (la segunda despierta a la primera), batería y si el vídeo
//! queda tapado por otras ventanas.

use anyhow::Context;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, POINT, RECT, WAIT_OBJECT_0,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
    WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetWindowRect, GetWindowThreadProcessId, WindowFromPoint,
};
use windows::core::HSTRING;
use windows_registry::CURRENT_USER;

use crate::win::RawHwnd;

/// Identificador de la app para Windows (nombre e icono de las notificaciones).
pub const APP_ID: &str = "Purpura.Twitch";
const APP_NAME: &str = "Purpura";
const INSTANCE_MUTEX: &str = r"Local\Purpura.Twitch.Instancia";
const SHOW_EVENT: &str = r"Local\Purpura.Twitch.Mostrar";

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

/// Puntos de muestra dentro de un rectángulo: el centro y cuatro cerca de las esquinas.
pub fn sample_points(r: (i32, i32, i32, i32)) -> Vec<(i32, i32)> {
    let (left, top, right, bottom) = r;
    let (w, h) = (right - left, bottom - top);
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let inset = |len: i32| (len / 8).max(1);
    let (ix, iy) = (inset(w), inset(h));
    vec![
        (left + w / 2, top + h / 2),
        (left + ix, top + iy),
        (right - ix, top + iy),
        (left + ix, bottom - iy),
        (right - ix, bottom - iy),
    ]
}

/// ¿Está el vídeo de `host` completamente tapado por ventanas de otras aplicaciones?
/// Sirve aunque el vídeo esté oculto: su rectángulo sigue siendo el último que tuvo.
pub fn video_covered(host: RawHwnd) -> bool {
    let mut rect = RECT::default();
    let host = HWND(host as *mut core::ffi::c_void);
    // SAFETY: `rect` es válido para escritura; si el handle ya no existe, falla sin más.
    if unsafe { GetWindowRect(host, &mut rect) }.is_err() {
        return false;
    }
    let own = std::process::id();
    let points = sample_points((rect.left, rect.top, rect.right, rect.bottom));
    !points.is_empty()
        && points.iter().all(|&(x, y)| {
            let mut pid = 0u32;
            // SAFETY: consultas de sólo lectura sobre ventanas del escritorio.
            unsafe {
                let root = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
                GetWindowThreadProcessId(root, Some(&mut pid));
            }
            // Las ventanas propias (la principal, el chat aparte) no cuentan como tapar.
            pid != own
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_points_stay_inside_the_rect() {
        let pts = sample_points((100, 50, 900, 500));
        assert_eq!(pts.len(), 5);
        assert_eq!(pts[0], (500, 275));
        for (x, y) in pts {
            assert!((100..900).contains(&x) && (50..500).contains(&y), "{x},{y}");
        }
        assert!(sample_points((10, 10, 10, 40)).is_empty());
    }
}
