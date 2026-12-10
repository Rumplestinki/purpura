use std::time::Instant;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};

use super::layout::seek_target;
use super::model::{ControlHit, OverlayAction};
use super::state::OverlayInner;
use super::{GO_LIVE_MARGIN_SECS, VOL_DRAG_SEND_MS};

impl OverlayInner {
    pub(super) fn on_mouse_move(&mut self, x: i32, y: i32) {
        if self.suspended {
            return;
        }
        if !self.tracking_overlay {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: `self.hwnd` es válida; `tme.cbSize` coincide con la estructura.
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking_overlay = true;
        }
        let moved = crate::win::cursor_moved_client(self.hwnd, x, y);
        if self.dragging.is_none() && !moved {
            return;
        }
        let (x, y) = (x as f32, y as f32);
        self.on_video_activity();

        if let Some(drag) = self.dragging {
            match drag {
                ControlHit::SeekBar => {
                    let frac = self.seek_frac_at(x);
                    self.apply_seek_preview(frac);
                    self.rerender_drag_throttled();
                }
                ControlHit::VolumeSlider => {
                    let vol = self.volume_at(x);
                    if (vol - self.state.volume).abs() >= 0.5 || self.state.muted {
                        self.state.volume = vol;
                        self.state.muted = false;
                        self.vol_drag_pending_send = true;
                        self.rerender_drag_throttled();
                        if self.last_vol_send.elapsed().as_millis() >= VOL_DRAG_SEND_MS {
                            self.last_vol_send = Instant::now();
                            self.vol_drag_pending_send = false;
                            self.queue_action(OverlayAction::SetVolume(vol));
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        let prev_hover_x = self.hover_x;
        self.hover_x = x;
        let new_hover = self.layout.hit_test(x, y);
        if new_hover != self.hovered {
            self.hovered = new_hover;
            self.tooltip_visible = false;
            self.stop_tooltip_timer();
            if new_hover.is_some() && !self.state.popup_open() {
                self.start_tooltip_timer();
            }
            if self.alpha > 0 {
                self.rerender_and_push_alpha(self.alpha);
            } else {
                self.dirty_raster = true;
            }
        } else if new_hover == Some(ControlHit::SeekBar)
            && self.tooltip_visible
            && (x - prev_hover_x).abs() >= 1.5
            && self.alpha > 0
        {
            self.rerender_and_push_alpha(self.alpha);
        }
        if self.hovered.is_some()
            && !self.state.popup_open()
            && !self.tooltip_visible
            && !self.tooltip_timer_on
        {
            self.start_tooltip_timer();
        }
    }

    pub(super) fn on_overlay_leave(&mut self) {
        self.tracking_overlay = false;
        if self.suspended {
            return;
        }
        self.stop_tooltip_timer();
        let need_redraw = self.hovered.take().is_some() || self.tooltip_visible;
        self.tooltip_visible = false;
        if need_redraw && self.alpha > 0 {
            self.rerender_and_push_alpha(self.alpha);
        }
        if !self.keep_visible() && self.alpha > 0 {
            self.start_leave_timer();
        }
    }

    pub(super) fn on_lbutton_down(&mut self, x: f32, y: f32) {
        if self.suspended {
            return;
        }
        self.on_video_activity();
        // Devolver el foco del teclado a la ventana principal tras soltar el préstamo.
        self.request_focus_main();
        let hit = self.layout.hit_test(x, y);
        match hit {
            Some(ControlHit::SeekBar) if self.timeline.hi > self.timeline.lo => {
                self.dragging = Some(ControlHit::SeekBar);
                self.tooltip_visible = false;
                self.stop_tooltip_timer();
                // SAFETY: `self.hwnd` es válida; capturamos para recibir `WM_LBUTTONUP` fuera.
                unsafe {
                    SetCapture(self.hwnd);
                }
                let frac = self.seek_frac_at(x);
                self.apply_seek_preview(frac);
                self.last_drag_raster = Some(Instant::now());
                self.rerender_and_push_alpha(255);
            }
            Some(ControlHit::VolumeSlider) => {
                self.dragging = Some(ControlHit::VolumeSlider);
                self.tooltip_visible = false;
                self.stop_tooltip_timer();
                // SAFETY: `self.hwnd` es válida; capturamos para recibir `WM_LBUTTONUP` fuera.
                unsafe {
                    SetCapture(self.hwnd);
                }
                let vol = self.volume_at(x);
                self.state.volume = vol;
                self.state.muted = false;
                self.last_vol_send = Instant::now();
                self.vol_drag_pending_send = false;
                self.last_drag_raster = Some(Instant::now());
                self.rerender_and_push_alpha(255);
                self.queue_action(OverlayAction::SetVolume(vol));
            }
            Some(ControlHit::PlayPause) => self.queue_action(OverlayAction::TogglePlay),
            Some(ControlHit::SkipBack) => self.queue_action(OverlayAction::Skip(-10.0)),
            Some(ControlHit::SkipFwd) => self.queue_action(OverlayAction::Skip(10.0)),
            Some(ControlHit::Mute) => self.queue_action(OverlayAction::ToggleMute),
            Some(ControlHit::LiveBadge) => self.queue_action(OverlayAction::GoLive),
            Some(ControlHit::QualityMenu) => self.queue_action(OverlayAction::ToggleQualityMenu),
            Some(ControlHit::MoreMenu) => self.queue_action(OverlayAction::ToggleMoreMenu),
            Some(ControlHit::Speed) => self.queue_action(OverlayAction::NextSpeed),
            Some(ControlHit::Clip) if self.state.clip_enabled => {
                self.queue_action(OverlayAction::SaveClip)
            }
            // Ni el clip desactivado ni la línea fija hacen nada (tampoco pausar el vídeo).
            Some(ControlHit::Clip) => {}
            Some(ControlHit::SeekBar) if self.timeline.is_fixed_line() => {}
            Some(ControlHit::Pip) => self.queue_action(OverlayAction::TogglePip),
            Some(ControlHit::Listen) => self.queue_action(OverlayAction::ToggleListen),
            Some(ControlHit::Chat) => self.queue_action(OverlayAction::ToggleChat),
            Some(ControlHit::Theater) => self.queue_action(OverlayAction::ToggleTheater),
            Some(ControlHit::Fullscreen) => self.queue_action(OverlayAction::ToggleFullscreen),
            Some(ControlHit::SeekBar) | None => self.queue_action(OverlayAction::VideoClick),
        }
    }

    pub(super) fn on_lbutton_up(&mut self, x: f32, _y: f32) {
        if self.suspended {
            return;
        }
        let Some(drag) = self.dragging.take() else {
            return;
        };
        self.last_drag_raster = None;
        self.stop_drag_flush_timer();
        // SAFETY: liberamos la captura iniciada en `on_lbutton_down`.
        unsafe {
            let _ = ReleaseCapture();
        }
        match drag {
            ControlHit::SeekBar if self.timeline.hi > self.timeline.lo => {
                let frac = self.seek_frac_at(x);
                self.apply_seek_preview(frac);
                let t_at = self.timeline.lo
                    + f64::from(frac.clamp(0.0, 1.0)) * (self.timeline.hi - self.timeline.lo);
                if self.timeline.live && t_at >= self.timeline.hi - GO_LIVE_MARGIN_SECS {
                    self.queue_action(OverlayAction::GoLive);
                } else {
                    self.queue_action(OverlayAction::SeekAbsolute(seek_target(
                        &self.timeline,
                        frac,
                    )));
                }
            }
            ControlHit::VolumeSlider => {
                let vol = self.volume_at(x);
                self.state.volume = vol;
                self.state.muted = false;
                self.vol_drag_pending_send = false;
                self.queue_action(OverlayAction::SetVolume(vol));
            }
            _ => {}
        }
        if self.alpha > 0 {
            self.rerender_and_push_alpha(self.alpha);
        } else {
            self.dirty_raster = true;
        }
        self.start_autohide_timer();
    }

    pub(super) fn on_capture_changed(&mut self) {
        if self.suspended {
            return;
        }
        if let Some(drag) = self.dragging.take() {
            self.cancel_drag_state(drag);
            self.dirty_raster = true;
            if self.alpha > 0 {
                let alpha = self.alpha;
                self.rerender_and_push_alpha(alpha);
            }
            self.start_autohide_timer();
        }
    }

    pub(super) fn on_dblclick(&mut self, x: f32, y: f32) {
        if self.suspended {
            return;
        }
        if self.layout.hit_test(x, y).is_none() {
            self.queue_action(OverlayAction::VideoDoubleClick);
        } else {
            self.on_lbutton_down(x, y);
        }
    }

    pub(super) fn on_right_click(&mut self, x: f32, y: f32) {
        if self.suspended {
            return;
        }
        match self.layout.hit_test(x, y) {
            Some(ControlHit::Speed) => self.queue_action(OverlayAction::ResetSpeed),
            None => self.queue_action(OverlayAction::VideoRightClick),
            _ => {}
        }
    }

    pub(super) fn on_wheel(&mut self, delta: i32) {
        if self.suspended {
            return;
        }
        let (steps, rest) = crate::win::wheel_steps(self.wheel_rest, delta);
        self.wheel_rest = rest;
        if steps != 0 {
            self.queue_action(OverlayAction::VolumeWheel(steps));
        }
    }
}
