use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, DefWindowProcW, HCURSOR, IDC_ARROW, IDC_HAND, LoadCursorW, MA_NOACTIVATE,
    RegisterClassExW, SetCursor, WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SHOWWINDOW, WM_TIMER, WNDCLASSEXW,
};
use windows::core::PCWSTR;

use super::model::ControlHit;
use super::state::{HOST_TO_OVERLAY, OVERLAY_REGISTRY, flush_effects, raw};
use super::{HTCLIENT, HTTRANSPARENT, OVERLAY_CLASS, WM_MOUSELEAVE};
use crate::win::{HostHover, RawHwnd};

/// Notificación directa desde `win::host_wndproc` cuando el ratón se mueve sobre el vídeo o sale.
pub fn on_host_hover(host: RawHwnd, ev: HostHover) {
    let ov_raw = HOST_TO_OVERLAY
        .try_with(|map| map.try_borrow().ok().and_then(|m| m.get(&host).copied()))
        .ok()
        .flatten();
    let Some(ov_raw) = ov_raw else {
        return;
    };
    let rc = OVERLAY_REGISTRY
        .try_with(|reg| reg.try_borrow().ok().and_then(|r| r.get(&ov_raw).cloned()))
        .ok()
        .flatten();
    if let Some(rc) = rc {
        if let Ok(mut inner) = rc.try_borrow_mut() {
            if inner.suspended {
                return;
            }
            match ev {
                HostHover::Move => inner.on_video_activity(),
                HostHover::Leave => inner.on_host_leave(),
            }
        }
        flush_effects(&rc);
    }
}

pub(super) fn register_class() -> anyhow::Result<()> {
    use std::sync::OnceLock;
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let ok = *REGISTERED.get_or_init(|| {
        // SAFETY: `GetModuleHandleW(None)` devuelve el módulo del ejecutable actual.
        let Ok(module) = (unsafe { GetModuleHandleW(PCWSTR::null()) }) else {
            return false;
        };
        let overlay = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: OVERLAY_CLASS,
            ..Default::default()
        };
        // SAFETY: `overlay` está completamente inicializada y `overlay_wndproc` es válida.
        unsafe { RegisterClassExW(&overlay) != 0 }
    });
    anyhow::ensure!(ok, "no se pudo registrar la clase de capa superpuesta");
    Ok(())
}

extern "system" fn overlay_wndproc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let rc = OVERLAY_REGISTRY
        .try_with(|reg| reg.try_borrow().ok().and_then(|r| r.get(&raw(h)).cloned()))
        .ok()
        .flatten();
    let Some(rc) = rc else {
        // SAFETY: reenviamos al procedimiento por defecto si la ventana ya se desregistró.
        return unsafe { DefWindowProcW(h, msg, wparam, lparam) };
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            if let Ok(inner) = rc.try_borrow() {
                if inner.suspended {
                    return LRESULT(HTTRANSPARENT);
                }
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                // SAFETY: `h` es la ventana viva de este hilo y `pt` es válido.
                unsafe {
                    let _ = ScreenToClient(h, &mut pt);
                }
                if (pt.y as f32) < inner.layout.hit_top && inner.dragging.is_none() {
                    return LRESULT(HTTRANSPARENT);
                }
                return LRESULT(HTCLIENT);
            }
            LRESULT(HTCLIENT)
        }
        WM_SETCURSOR => {
            let hit_code = (lparam.0 & 0xFFFF) as u16 as i16 as isize;
            if hit_code == HTCLIENT
                && let Ok(inner) = rc.try_borrow()
                && !inner.suspended
            {
                let want_hand = inner.dragging.is_some()
                    || inner.hovered.is_some_and(|hit| match hit {
                        ControlHit::SeekBar => inner.timeline.hi > inner.timeline.lo,
                        ControlHit::Clip => inner.state.clip_enabled,
                        _ => true,
                    });
                let cursor_id = if want_hand { IDC_HAND } else { IDC_ARROW };
                // SAFETY: `LoadCursorW(None, ...)` devuelve un cursor estándar del sistema.
                if let Ok(cur) = unsafe { LoadCursorW(None, cursor_id) } {
                    // SAFETY: `cur` es un `HCURSOR` estándar del sistema.
                    unsafe {
                        let _ = SetCursor(Some(HCURSOR(cur.0)));
                    }
                    return LRESULT(1);
                }
            }
            // SAFETY: delegamos los demás casos al procedimiento por defecto.
            unsafe { DefWindowProcW(h, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_mouse_move(x, y);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_overlay_leave();
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_lbutton_down(x, y);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_lbutton_up(x, y);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_dblclick(x, y);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_right_click(x, y);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = i32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16);
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_wheel(delta);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_capture_changed();
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_SHOWWINDOW => {
            if wparam.0 == 0
                && let Ok(mut inner) = rc.try_borrow_mut()
            {
                inner.suspend_now();
            }
            flush_effects(&rc);
            // SAFETY: reenviamos `WM_SHOWWINDOW` al procedimiento por defecto.
            unsafe { DefWindowProcW(h, msg, wparam, lparam) }
        }
        WM_TIMER => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_timer(wparam.0);
            }
            flush_effects(&rc);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.stop_all_timers();
            }
            OVERLAY_REGISTRY.with(|reg| {
                if let Ok(mut r) = reg.try_borrow_mut() {
                    r.remove(&raw(h));
                }
            });
            // SAFETY: reenviamos `WM_NCDESTROY` tras limpiar nuestro registro.
            unsafe { DefWindowProcW(h, msg, wparam, lparam) }
        }
        // SAFETY: reenviamos mensajes no tratados al procedimiento por defecto.
        _ => unsafe { DefWindowProcW(h, msg, wparam, lparam) },
    }
}
