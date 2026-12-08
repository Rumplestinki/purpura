use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};

use super::layout::{OverlayLayout, format_clock, seek_target};
use super::model::{ControlHit, FadeDir, OverlayAction, OverlayViewState, TimelineState};
use super::render::{D2dSurface, RenderError};
use super::{DRAG_RASTER_MS, GO_LIVE_MARGIN_SECS, TRACK_PAD_X, VOL_PAD_X};
use crate::win::{PixelRect, RawHwnd};

const RENDER_WARN_COOLDOWN: Duration = Duration::from_secs(30);
const RENDER_FAIL_WINDOW: Duration = Duration::from_secs(10);
const MAX_RENDER_FAILS_IN_WINDOW: u8 = 3;

pub(super) type SharedActionSink = Rc<dyn Fn(OverlayAction)>;
pub(super) type SharedTimelineSampler = Rc<dyn Fn() -> Option<TimelineState>>;

pub(super) struct OverlayInner {
    pub(super) hwnd: HWND,
    pub(super) main_hwnd: HWND,
    pub(super) host_hwnd: HWND,
    pub(super) surface: D2dSurface,
    pub(super) layout: OverlayLayout,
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
    pub(super) drag_flush_timer_on: bool,
    pub(super) timeline_timer_ms: u32,
    pub(super) tooltip_visible: bool,
    pub(super) tracking_overlay: bool,
    pub(super) hovered: Option<ControlHit>,
    pub(super) hover_x: f32,
    pub(super) dragging: Option<ControlHit>,
    pub(super) last_vol_send: Instant,
    pub(super) vol_drag_pending_send: bool,
    pub(super) last_drag_raster: Option<Instant>,
    pub(super) dirty_raster: bool,
    pub(super) on_action: SharedActionSink,
    pub(super) sampler: Option<SharedTimelineSampler>,
    pub(super) wheel_rest: i32,
    pub(super) last_cut: (i32, i32, Vec<PixelRect>),
    pub(super) pending_actions: Vec<OverlayAction>,
    pub(super) pending_focus_main: bool,
    pub(super) pending_sample: bool,
    pub(super) failed: bool,
    pub(super) suspended: bool,
    pub(super) render_fail_count: u8,
    pub(super) render_fail_window_start: Option<Instant>,
    pub(super) last_render_warn: Option<Instant>,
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

pub(super) fn flush_effects(rc: &Rc<RefCell<OverlayInner>>) {
    let sampler = {
        let Ok(mut inner) = rc.try_borrow_mut() else {
            return;
        };
        if inner.pending_sample {
            inner.pending_sample = false;
            inner.sampler.clone()
        } else {
            None
        }
    };
    if let Some(sampler) = sampler {
        let sampled = sampler();
        if let Ok(mut inner) = rc.try_borrow_mut()
            && let Some(tl) = sampled
        {
            inner.apply_sampled_timeline(tl);
        }
    }

    let (focus, sink, actions) = {
        let Ok(mut inner) = rc.try_borrow_mut() else {
            return;
        };
        inner.take_post_effects()
    };
    if let Some(main) = focus {
        // SAFETY: `main` es la ventana principal de este hilo.
        unsafe {
            if GetFocus() != main {
                let _ = SetFocus(Some(main));
            }
        }
    }
    if let Some(sink) = sink {
        for act in actions {
            sink(act);
        }
    }
}

impl OverlayInner {
    pub(super) fn keep_visible(&self) -> bool {
        self.state.paused || self.state.popup_open() || self.dragging.is_some()
    }

    pub(super) fn queue_action(&mut self, action: OverlayAction) {
        self.pending_actions.push(action);
    }

    pub(super) fn request_focus_main(&mut self) {
        self.pending_focus_main = true;
    }

    fn take_post_effects(
        &mut self,
    ) -> (Option<HWND>, Option<SharedActionSink>, Vec<OverlayAction>) {
        let focus = self.pending_focus_main.then_some(self.main_hwnd);
        self.pending_focus_main = false;
        let actions = std::mem::take(&mut self.pending_actions);
        let sink = (!actions.is_empty()).then(|| Rc::clone(&self.on_action));
        (focus, sink, actions)
    }

    fn should_log_render_warn(&mut self) -> bool {
        let now = Instant::now();
        if self
            .last_render_warn
            .is_some_and(|t| now.duration_since(t) < RENDER_WARN_COOLDOWN)
        {
            return false;
        }
        self.last_render_warn = Some(now);
        true
    }

    fn mark_failed(&mut self, msg: String) {
        if self.failed {
            return;
        }
        log::warn!("{msg}");
        self.failed = true;
        self.pending_sample = false;
        self.suspend_now();
        self.queue_action(OverlayAction::Unavailable);
    }

    fn reset_render_failures(&mut self) {
        self.render_fail_count = 0;
        self.render_fail_window_start = None;
    }

    fn record_render_failure(&mut self, msg: String) -> bool {
        let now = Instant::now();
        let in_window = self
            .render_fail_window_start
            .is_some_and(|start| now.duration_since(start) <= RENDER_FAIL_WINDOW);
        if in_window {
            self.render_fail_count = self.render_fail_count.saturating_add(1);
        } else {
            self.render_fail_window_start = Some(now);
            self.render_fail_count = 1;
        }
        if self.render_fail_count >= MAX_RENDER_FAILS_IN_WINDOW {
            self.mark_failed(msg);
            return true;
        }
        false
    }

    pub(super) fn cancel_drag_state(&mut self, drag: ControlHit) {
        self.last_drag_raster = None;
        self.stop_drag_flush_timer();
        if drag == ControlHit::VolumeSlider && self.vol_drag_pending_send {
            self.vol_drag_pending_send = false;
            self.queue_action(OverlayAction::SetVolume(self.state.volume));
        } else if drag == ControlHit::SeekBar && !self.failed && self.sampler.is_some() {
            self.pending_sample = true;
        }
        self.vol_drag_pending_send = false;
    }

    pub(super) fn apply_sampled_timeline(&mut self, tl: TimelineState) {
        if self.failed
            || self.suspended
            || self.dragging == Some(ControlHit::SeekBar)
            || tl == self.timeline
        {
            return;
        }
        let live_changed = self.timeline.live != tl.live;
        self.timeline = tl;
        if live_changed {
            self.layout = OverlayLayout::compute(
                self.client_rect.w,
                self.client_rect.h,
                self.layout.ppp,
                &self.state,
                self.timeline.live,
            );
            if self.alpha > 0 {
                let _ = self.refresh_hover_from_cursor();
            }
            self.start_timeline_timer();
        }
        if self.alpha > 0 {
            let alpha = self.alpha;
            self.rerender_and_push_alpha(alpha);
        } else {
            self.dirty_raster = true;
        }
    }

    pub(super) fn rerender_drag_throttled(&mut self) {
        self.dirty_raster = true;
        let ready = self
            .last_drag_raster
            .is_none_or(|t| t.elapsed().as_millis() >= DRAG_RASTER_MS);
        if ready {
            self.stop_drag_flush_timer();
            self.last_drag_raster = Some(Instant::now());
            self.rerender_and_push_alpha(255);
        } else {
            self.start_drag_flush_timer();
        }
    }

    pub(super) fn rerender_and_push_alpha(&mut self, alpha: u8) {
        if self.failed || self.suspended {
            return;
        }
        let tip = self.active_tooltip();
        let tip_ref = tip.as_ref().map(|(s, x)| (s.as_str(), *x));
        match self.surface.render(
            &self.layout,
            &self.state,
            &self.timeline,
            self.hovered,
            self.dragging,
            tip_ref,
        ) {
            Ok(()) => {
                self.reset_render_failures();
                self.dirty_raster = false;
                self.push_alpha(alpha);
            }
            Err(RenderError::Recreate(err)) => {
                if self.record_render_failure(format!(
                    "la capa de controles perdió la superficie D2D repetidamente ({err}); se usará la barra integrada"
                )) {
                    return;
                }
                if self.should_log_render_warn() {
                    log::warn!("superficie D2D perdida ({err}); intentando recrear");
                }
                let mut fresh = match D2dSurface::new(&self.state) {
                    Ok(s) => s,
                    Err(e) => {
                        self.mark_failed(format!(
                            "no se pudo recrear la capa de controles (se usará la barra integrada): {e:#}"
                        ));
                        return;
                    }
                };
                if let Err(e) = fresh.render(
                    &self.layout,
                    &self.state,
                    &self.timeline,
                    self.hovered,
                    self.dragging,
                    tip_ref,
                ) {
                    let msg = match e {
                        RenderError::Recreate(err2) => format!(
                            "la capa de controles siguió fallando tras recrear D2D ({err2}); se usará la barra integrada"
                        ),
                        RenderError::Other(err2) => format!(
                            "error irrecuperable tras recrear la capa de controles (se usará la barra integrada): {err2:#}"
                        ),
                    };
                    self.mark_failed(msg);
                    return;
                }
                self.surface = fresh;
                self.dirty_raster = false;
                self.push_alpha(alpha);
            }
            Err(RenderError::Other(err)) => {
                if self.should_log_render_warn() {
                    log::warn!("error dibujando capa de controles: {err:#}");
                }
                self.record_render_failure(format!(
                    "la capa de controles falló repetidamente al dibujar (se usará la barra integrada): {err:#}"
                ));
            }
        }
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
