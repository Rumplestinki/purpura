use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use windows::Win32::Foundation::HWND;

use super::layout::{format_clock, seek_target};
use super::model::{
    ActionSink, ControlHit, FadeDir, OverlayViewState, TimelineSampler, TimelineState,
};
use super::render::D2dSurface;
use super::{GO_LIVE_MARGIN_SECS, TRACK_PAD_X, VOL_PAD_X};
use crate::win::{PixelRect, RawHwnd};

pub(super) struct OverlayInner {
    pub(super) hwnd: HWND,
    pub(super) main_hwnd: HWND,
    pub(super) host_hwnd: HWND,
    pub(super) surface: D2dSurface,
    pub(super) layout: super::layout::OverlayLayout,
    pub(super) state: OverlayViewState,
    pub(super) timeline: TimelineState,
    pub(super) client_rect: PixelRect,
    pub(super) alpha: u8,
    pub(super) fade_dir: FadeDir,
    pub(super) fade_start: Instant,
    pub(super) fade_from: u8,
    pub(super) fade_timer_on: bool,
    pub(super) autohide_timer_on: bool,
    pub(super) leave_timer_on: bool,
    pub(super) tooltip_timer_on: bool,
    pub(super) timeline_timer_on: bool,
    pub(super) tooltip_visible: bool,
    pub(super) tracking_overlay: bool,
    pub(super) hovered: Option<ControlHit>,
    pub(super) hover_x: f32,
    pub(super) dragging: Option<ControlHit>,
    pub(super) last_vol_send: Instant,
    pub(super) dirty_raster: bool,
    pub(super) on_action: ActionSink,
    pub(super) sampler: Option<TimelineSampler>,
    pub(super) wheel_rest: i32,
    pub(super) last_cut: (i32, i32, Vec<PixelRect>),
}

thread_local! {
    pub(super) static OVERLAY_REGISTRY: RefCell<HashMap<isize, Rc<RefCell<OverlayInner>>>> =
        RefCell::new(HashMap::new());
    pub(super) static HOST_TO_OVERLAY: RefCell<HashMap<isize, isize>> =
        RefCell::new(HashMap::new());
}

pub(super) fn raw(h: HWND) -> isize {
    h.0 as isize
}

pub(super) fn hwnd_from_raw(raw: RawHwnd) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

impl OverlayInner {
    pub(super) fn keep_visible(&self) -> bool {
        self.state.paused || self.state.popup_open() || self.dragging.is_some()
    }

    pub(super) fn rerender_and_push_alpha(&mut self, alpha: u8) {
        let tip = self.active_tooltip();
        let tip_ref = tip.as_ref().map(|(s, x)| (s.as_str(), *x));
        if let Err(e) = self.surface.render(
            &self.layout,
            &self.state,
            &self.timeline,
            self.hovered,
            self.dragging,
            tip_ref,
        ) {
            log::warn!("error dibujando capa de controles: {e:#}");
            return;
        }
        self.dirty_raster = false;
        self.push_alpha(alpha);
    }

    pub(super) fn seek_frac_at(&self, x: f32) -> f32 {
        let sr = self.layout.seek_rect;
        let pad = TRACK_PAD_X * self.layout.ppp;
        let left = sr.left + pad;
        let right = (sr.right - pad).max(left + 1.0);
        let raw = ((x - left) / (right - left)).clamp(0.0, 1.0);
        if self.timeline.live {
            raw.clamp(self.timeline.buf_start_frac.clamp(0.0, 1.0), 1.0)
        } else {
            raw
        }
    }

    pub(super) fn volume_at(&self, x: f32) -> f64 {
        let Some(vr) = self.layout.rect_of(ControlHit::VolumeSlider) else {
            return self.state.volume;
        };
        let pad = VOL_PAD_X * self.layout.ppp;
        let left = vr.left + pad;
        let right = (vr.right - pad).max(left + 1.0);
        let frac = ((x - left) / (right - left)).clamp(0.0, 1.0);
        (f64::from(frac) * 130.0).round()
    }

    pub(super) fn apply_seek_preview(&mut self, frac: f32) {
        if self.timeline.hi <= self.timeline.lo {
            return;
        }
        let target = seek_target(&self.timeline, frac);
        self.timeline.pos_frac = frac;
        self.timeline.pos = target;
        if self.timeline.live {
            let t_at = self.timeline.lo
                + f64::from(frac.clamp(0.0, 1.0)) * (self.timeline.hi - self.timeline.lo);
            self.timeline.at_live = t_at >= self.timeline.hi - GO_LIVE_MARGIN_SECS;
            self.timeline.badge_or_clock = if self.timeline.at_live {
                "● EN DIRECTO".into()
            } else {
                format!("-{}", format_clock((self.timeline.hi - target).max(0.0)))
            };
        } else {
            self.timeline.badge_or_clock = format!(
                "{} / {}",
                format_clock(target),
                format_clock(self.timeline.hi)
            );
        }
    }
}
