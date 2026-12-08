use std::time::Instant;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};

use super::GO_LIVE_MARGIN_SECS;
use super::layout::seek_target;
use super::model::{ControlHit, OverlayAction};
use super::state::OverlayInner;

impl OverlayInner {
    pub(super) fn on_mouse_move(&mut self, x: f32, y: f32) {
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
        self.on_video_activity();

        if let Some(drag) = self.dragging {
            match drag {
                ControlHit::SeekBar => {
                    let frac = self.seek_frac_at(x);
                    self.apply_seek_preview(frac);
                    self.rerender_and_push_alpha(255);
                }
                ControlHit::VolumeSlider => {
                    let vol = self.volume_at(x);
                    if (vol - self.state.volume).abs() >= 0.5 || self.state.muted {
                        self.state.volume = vol;
                        self.state.muted = false;
                        self.rerender_and_push_alpha(255);
                        if self.last_vol_send.elapsed().as_millis() >= 40 {
                            self.last_vol_send = Instant::now();
                            (self.on_action)(OverlayAction::SetVolume(vol));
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
    }

    pub(super) fn on_overlay_leave(&mut self) {
        self.tracking_overlay = false;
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
        self.on_video_activity();
        // Devolver el foco del teclado a la ventana principal para conservar los atajos.
        // SAFETY: `self.main_hwnd` es la ventana principal de este hilo.
        unsafe {
            if GetFocus() != self.main_hwnd {
                let _ = SetFocus(Some(self.main_hwnd));
            }
        }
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
                self.rerender_and_push_alpha(255);
                (self.on_action)(OverlayAction::SetVolume(vol));
            }
            Some(ControlHit::PlayPause) => (self.on_action)(OverlayAction::TogglePlay),
            Some(ControlHit::SkipBack) => (self.on_action)(OverlayAction::Skip(-10.0)),
            Some(ControlHit::SkipFwd) => (self.on_action)(OverlayAction::Skip(10.0)),
            Some(ControlHit::Mute) => (self.on_action)(OverlayAction::ToggleMute),
            Some(ControlHit::LiveBadge) => (self.on_action)(OverlayAction::GoLive),
            Some(ControlHit::QualityMenu) => (self.on_action)(OverlayAction::ToggleQualityMenu),
            Some(ControlHit::MoreMenu) => (self.on_action)(OverlayAction::ToggleMoreMenu),
            Some(ControlHit::Speed) => (self.on_action)(OverlayAction::NextSpeed),
            Some(ControlHit::Clip) => (self.on_action)(OverlayAction::SaveClip),
            Some(ControlHit::Pip) => (self.on_action)(OverlayAction::TogglePip),
            Some(ControlHit::Listen) => (self.on_action)(OverlayAction::ToggleListen),
            Some(ControlHit::Chat) => (self.on_action)(OverlayAction::ToggleChat),
            Some(ControlHit::Theater) => (self.on_action)(OverlayAction::ToggleTheater),
            Some(ControlHit::Fullscreen) => (self.on_action)(OverlayAction::ToggleFullscreen),
            Some(ControlHit::SeekBar) | None => (self.on_action)(OverlayAction::VideoClick),
        }
    }

    pub(super) fn on_lbutton_up(&mut self, x: f32, _y: f32) {
        let Some(drag) = self.dragging.take() else {
            return;
        };
        // SAFETY: liberamos la captura iniciada en `on_lbutton_down`.
        unsafe {
            let _ = ReleaseCapture();
        }
        match drag {
            ControlHit::SeekBar if self.timeline.hi > self.timeline.lo => {
                let frac = self.seek_frac_at(x);
                let t_at = self.timeline.lo
                    + f64::from(frac.clamp(0.0, 1.0)) * (self.timeline.hi - self.timeline.lo);
                if self.timeline.live && t_at >= self.timeline.hi - GO_LIVE_MARGIN_SECS {
                    (self.on_action)(OverlayAction::GoLive);
                } else {
                    (self.on_action)(OverlayAction::SeekAbsolute(seek_target(
                        &self.timeline,
                        frac,
                    )));
                }
            }
            ControlHit::VolumeSlider => {
                let vol = self.volume_at(x);
                self.state.volume = vol;
                self.state.muted = false;
                (self.on_action)(OverlayAction::SetVolume(vol));
            }
            _ => {}
        }
        if self.alpha > 0 {
            self.rerender_and_push_alpha(self.alpha);
        }
        self.start_autohide_timer();
    }

    pub(super) fn on_dblclick(&mut self, x: f32, y: f32) {
        if self.layout.hit_test(x, y).is_none() {
            (self.on_action)(OverlayAction::VideoDoubleClick);
        }
    }

    pub(super) fn on_right_click(&mut self, x: f32, y: f32) {
        match self.layout.hit_test(x, y) {
            Some(ControlHit::Speed) => (self.on_action)(OverlayAction::ResetSpeed),
            None => (self.on_action)(OverlayAction::VideoRightClick),
            _ => {}
        }
    }

    pub(super) fn on_wheel(&mut self, delta: i32) {
        let total = self.wheel_rest + delta;
        self.wheel_rest = total % 120;
        let steps = total / 120;
        if steps != 0 {
            (self.on_action)(OverlayAction::VolumeWheel(steps));
        }
    }
}
