use std::time::Instant;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible, KillTimer, SetTimer};

use super::model::{ControlHit, FadeDir};
use super::state::OverlayInner;
use super::{
    AUTOHIDE_MS, DRAG_RASTER_MS, FADE_IN_MS, FADE_OUT_MS, LEAVE_HIDE_MS,
    TIMELINE_PAUSED_LIVE_TICK_MS, TIMELINE_TICK_MS, TIMER_AUTOHIDE, TIMER_DRAG_FLUSH, TIMER_FADE,
    TIMER_LEAVE, TIMER_TIMELINE, TIMER_TOOLTIP, TOOLTIP_DELAY_MS,
};

impl OverlayInner {
    pub(super) fn kill_timer(hwnd: HWND, flag: &mut bool, id: usize) {
        if *flag {
            // SAFETY: `hwnd` es nuestra ventana viva y `id` es un temporizador registrado en ella.
            unsafe {
                let _ = KillTimer(Some(hwnd), id);
            }
            *flag = false;
        }
    }

    pub(super) fn set_timer(hwnd: HWND, flag: &mut bool, id: usize, ms: u32) {
        // SAFETY: `hwnd` es nuestra ventana viva de este hilo.
        unsafe {
            SetTimer(Some(hwnd), id, ms, None);
        }
        *flag = true;
    }

    pub(super) fn stop_fade_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.fade_timer_on, TIMER_FADE);
    }

    pub(super) fn start_autohide_timer(&mut self) {
        if self.keep_visible() || self.alpha == 0 {
            self.stop_autohide_timer();
            return;
        }
        Self::set_timer(
            self.hwnd,
            &mut self.autohide_timer_on,
            TIMER_AUTOHIDE,
            AUTOHIDE_MS,
        );
    }

    pub(super) fn stop_autohide_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.autohide_timer_on, TIMER_AUTOHIDE);
    }

    pub(super) fn start_leave_timer(&mut self) {
        if self.keep_visible() || self.alpha == 0 {
            self.stop_leave_timer();
            return;
        }
        Self::set_timer(
            self.hwnd,
            &mut self.leave_timer_on,
            TIMER_LEAVE,
            LEAVE_HIDE_MS,
        );
    }

    pub(super) fn stop_leave_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.leave_timer_on, TIMER_LEAVE);
    }

    pub(super) fn start_tooltip_timer(&mut self) {
        Self::set_timer(
            self.hwnd,
            &mut self.tooltip_timer_on,
            TIMER_TOOLTIP,
            TOOLTIP_DELAY_MS,
        );
    }

    pub(super) fn stop_tooltip_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.tooltip_timer_on, TIMER_TOOLTIP);
    }

    pub(super) fn start_timeline_timer(&mut self) {
        if self.state.paused && !self.timeline.live {
            self.stop_timeline_timer();
            return;
        }
        if self.alpha > 0 && self.fade_dir != FadeDir::Out {
            let want_ms = if self.state.paused {
                TIMELINE_PAUSED_LIVE_TICK_MS
            } else {
                TIMELINE_TICK_MS
            };
            if !self.timeline_timer_on || self.timeline_timer_ms != want_ms {
                Self::set_timer(
                    self.hwnd,
                    &mut self.timeline_timer_on,
                    TIMER_TIMELINE,
                    want_ms,
                );
                self.timeline_timer_ms = want_ms;
            }
        }
    }

    pub(super) fn stop_timeline_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.timeline_timer_on, TIMER_TIMELINE);
        self.timeline_timer_ms = 0;
    }

    pub(super) fn start_drag_flush_timer(&mut self) {
        if self.dragging.is_none() || self.drag_flush_timer_on {
            return;
        }
        Self::set_timer(
            self.hwnd,
            &mut self.drag_flush_timer_on,
            TIMER_DRAG_FLUSH,
            DRAG_RASTER_MS as u32,
        );
    }

    pub(super) fn stop_drag_flush_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.drag_flush_timer_on, TIMER_DRAG_FLUSH);
    }

    pub(super) fn stop_all_timers(&mut self) {
        self.stop_fade_timer();
        self.stop_autohide_timer();
        self.stop_leave_timer();
        self.stop_tooltip_timer();
        self.stop_timeline_timer();
        self.stop_drag_flush_timer();
    }

    pub(super) fn on_timer(&mut self, id: usize) {
        if self.suspended {
            self.stop_all_timers();
            return;
        }
        match id {
            TIMER_AUTOHIDE => {
                self.stop_autohide_timer();
                if self.hovered.is_none() && !self.keep_visible() {
                    self.hide_animated();
                }
            }
            TIMER_LEAVE => {
                self.stop_leave_timer();
                if self.hovered.is_none() && !self.keep_visible() {
                    self.hide_animated();
                }
            }
            TIMER_TOOLTIP => {
                self.stop_tooltip_timer();
                if self.hovered.is_some()
                    && self.alpha > 0
                    && !self.state.popup_open()
                    && self.dragging.is_none()
                    && !self.tooltip_visible
                {
                    self.tooltip_visible = true;
                    self.rerender_and_push_alpha(self.alpha);
                }
            }
            TIMER_TIMELINE => {
                // SAFETY: `self.main_hwnd` es la ventana principal viva de este hilo.
                let main_hidden = unsafe {
                    IsIconic(self.main_hwnd).as_bool() || !IsWindowVisible(self.main_hwnd).as_bool()
                };
                if main_hidden {
                    self.suspend_now();
                    return;
                }
                if self.alpha == 0
                    || self.fade_dir == FadeDir::Out
                    || (self.state.paused && !self.timeline.live)
                {
                    self.stop_timeline_timer();
                    return;
                }
                if self.dragging == Some(ControlHit::SeekBar) {
                    return;
                }
                if self.sampler.is_some() {
                    self.pending_sample = true;
                }
            }
            TIMER_FADE => {
                let elapsed = self.fade_start.elapsed().as_millis() as f32;
                match self.fade_dir {
                    FadeDir::In => {
                        let t = (elapsed / FADE_IN_MS as f32).clamp(0.0, 1.0);
                        let a = (self.fade_from as f32 + (255.0 - self.fade_from as f32) * t)
                            .round() as u8;
                        self.push_alpha(a);
                        if t >= 1.0 {
                            self.fade_dir = FadeDir::None;
                            self.stop_fade_timer();
                            self.start_timeline_timer();
                        }
                    }
                    FadeDir::Out => {
                        let t = (elapsed / FADE_OUT_MS as f32).clamp(0.0, 1.0);
                        let a = (self.fade_from as f32 * (1.0 - t)).round() as u8;
                        self.push_alpha(a);
                        if t >= 1.0 {
                            self.finish_hide();
                        }
                    }
                    FadeDir::None => self.stop_fade_timer(),
                }
            }
            TIMER_DRAG_FLUSH => {
                self.stop_drag_flush_timer();
                if self.dragging.is_some() && self.dirty_raster && self.alpha > 0 {
                    self.last_drag_raster = Some(Instant::now());
                    self.rerender_and_push_alpha(255);
                }
            }
            _ => {}
        }
    }
}
