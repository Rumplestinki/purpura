use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, PtInRect, ScreenToClient,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, HWND_TOP, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow,
};

use super::model::FadeDir;
use super::state::OverlayInner;
use super::{FADE_TICK_MS, TIMER_FADE};

impl OverlayInner {
    pub(super) fn is_cursor_inside_video_or_overlay(&self) -> bool {
        let mut pt = POINT::default();
        // SAFETY: `pt` apunta a memoria válida; `GetCursorPos` falla solo sin escritorio activo.
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        for h in [self.hwnd, self.host_hwnd] {
            let mut rc = RECT::default();
            // SAFETY: `h` es una ventana hija válida de este hilo.
            if unsafe { GetWindowRect(h, &mut rc) }.is_ok()
                && unsafe { PtInRect(&rc, pt) }.as_bool()
            {
                return true;
            }
        }
        false
    }

    pub(super) fn on_video_activity(&mut self) {
        if self.suspended {
            return;
        }
        self.stop_leave_timer();
        if self.alpha < 255 || self.fade_dir == FadeDir::Out {
            self.show_animated();
        }
        self.start_autohide_timer();
    }

    pub(super) fn on_host_leave(&mut self) {
        if self.suspended {
            return;
        }
        if !self.keep_visible() && self.alpha > 0 {
            self.start_leave_timer();
        }
    }

    pub(super) fn refresh_hover_from_cursor(&mut self) -> bool {
        if self.dragging.is_some() {
            return false;
        }
        let mut pt = POINT::default();
        // SAFETY: `pt` apunta a memoria válida y `self.hwnd` es una ventana hija viva.
        let inside = unsafe { GetCursorPos(&mut pt) }.is_ok()
            && unsafe { ScreenToClient(self.hwnd, &mut pt) }.as_bool()
            && pt.x >= 0
            && pt.y >= 0
            && pt.x < self.client_rect.w
            && pt.y < self.client_rect.h;
        let new_hover = if inside {
            let (x, y) = (pt.x as f32, pt.y as f32);
            self.hover_x = x;
            self.layout.hit_test(x, y)
        } else {
            None
        };
        if new_hover == self.hovered {
            return false;
        }
        self.hovered = new_hover;
        self.tooltip_visible = false;
        self.stop_tooltip_timer();
        true
    }

    pub(super) fn show_animated(&mut self) {
        if self.failed || self.suspended {
            return;
        }
        if self.alpha == 0 && self.sampler.is_some() {
            self.pending_sample = true;
        }
        self.dirty_raster |= self.refresh_hover_from_cursor();
        if self.dirty_raster {
            self.rerender_and_push_alpha(self.alpha.max(1));
            if self.failed {
                return;
            }
        }
        // SAFETY: `self.hwnd` es una ventana hija válida; `SW_SHOWNOACTIVATE` no roba el foco.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        self.ensure_z_order();
        if self.state.reduce_animations {
            self.stop_fade_timer();
            self.fade_dir = FadeDir::None;
            self.push_alpha(255);
            self.start_timeline_timer();
        } else if self.alpha < 255 && self.fade_dir != FadeDir::In {
            self.fade_dir = FadeDir::In;
            self.fade_from = self.alpha.max(1);
            self.fade_start = Instant::now();
            if self.alpha == 0 {
                self.push_alpha(1);
            }
            self.start_timeline_timer();
            Self::set_timer(self.hwnd, &mut self.fade_timer_on, TIMER_FADE, FADE_TICK_MS);
        } else {
            self.start_timeline_timer();
        }
    }

    pub(super) fn hide_animated(&mut self) {
        if self.keep_visible() {
            return;
        }
        self.stop_autohide_timer();
        self.stop_leave_timer();
        self.stop_tooltip_timer();
        self.tooltip_visible = false;
        if self.state.reduce_animations {
            self.finish_hide();
        } else if self.alpha > 0 && self.fade_dir != FadeDir::Out {
            self.fade_dir = FadeDir::Out;
            self.fade_from = self.alpha;
            self.fade_start = Instant::now();
            self.stop_timeline_timer();
            Self::set_timer(self.hwnd, &mut self.fade_timer_on, TIMER_FADE, FADE_TICK_MS);
        }
    }

    pub(super) fn finish_hide(&mut self) {
        self.fade_dir = FadeDir::None;
        self.stop_all_timers();
        self.tooltip_visible = false;
        self.hovered = None;
        self.dirty_raster = true;
        self.push_alpha(0);
        // SAFETY: `self.hwnd` es nuestra ventana hija viva.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub(super) fn suspend_now(&mut self) {
        self.suspended = true;
        if let Some(drag) = self.dragging.take() {
            self.cancel_drag_state(drag);
            // SAFETY: liberamos captura del ratón si estuviera activa.
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.pending_sample = false;
        self.vol_drag_pending_send = false;
        self.tracking_overlay = false;
        if self.alpha > 0
            || self.fade_timer_on
            || self.autohide_timer_on
            || self.leave_timer_on
            || self.tooltip_timer_on
            || self.timeline_timer_on
            || self.drag_flush_timer_on
        {
            self.finish_hide();
        }
    }

    pub(super) fn ensure_z_order(&self) {
        // SAFETY: `self.hwnd` es ventana hija de `main_hwnd`; `HWND_TOP` la coloca encima del
        // host de vídeo sin activarla (`SWP_NOACTIVATE`).
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                self.client_rect.x,
                self.client_rect.y,
                self.client_rect.w,
                self.client_rect.h,
                SWP_NOACTIVATE,
            );
        }
    }

    pub(super) fn push_alpha(&mut self, alpha: u8) {
        self.alpha = alpha;
        if self.surface.bitmap.is_none() || self.surface.w <= 0 || self.surface.h <= 0 {
            return;
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let sz = SIZE {
            cx: self.surface.w,
            cy: self.surface.h,
        };
        let src_pt = POINT { x: 0, y: 0 };
        let dst_pt = POINT {
            x: self.client_rect.x,
            y: self.client_rect.y,
        };
        // SAFETY: `self.hwnd` tiene `WS_EX_LAYERED` y `self.surface.mem_dc_handle()` contiene un
        // DIB de 32 bits BGRA premultiplicado de dimensiones exactas `sz`.
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst_pt),
                Some(&sz),
                Some(self.surface.mem_dc_handle()),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}
