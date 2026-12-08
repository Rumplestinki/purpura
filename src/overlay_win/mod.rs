//! Ventana superpuesta de controles sobre el vídeo (`WS_CHILD | WS_CLIPSIBLINGS | WS_EX_LAYERED`).
//!
//! Se dibuja en un DIB de 32 bits con alfa premultiplicado usando Direct2D y DirectWrite con
//! brochas y formatos de texto en caché. Toda la interacción local (hover, tooltips con
//! temporizador de un solo disparo, arrastre de línea de tiempo y volumen, y fundido por
//! `SourceConstantAlpha`) vive aquí sin despertar a `egui`.

mod input;
mod layout;
mod model;
mod render;
mod state;
mod timers;
mod tooltip;
mod visibility;
mod wndproc;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW,
    WINDOW_EX_STYLE, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED,
};
use windows::core::{PCWSTR, w};

use layout::OverlayLayout;
use model::FadeDir;
use render::D2dSurface;
use state::{HOST_TO_OVERLAY, OVERLAY_REGISTRY, OverlayInner, flush_effects, hwnd_from_raw, raw};
use wndproc::register_class;

pub use model::{
    ActionSink, ControlHit, OverlayAction, OverlayViewState, TimelineSampler, TimelineState,
};
pub use wndproc::on_host_hover;

const WM_MOUSELEAVE: u32 = 0x02A3;
const HTTRANSPARENT: isize = -1;
const HTCLIENT: isize = 1;

const OVERLAY_CLASS: PCWSTR = w!("PurpuraVideoOverlayLayered");

const TIMER_FADE: usize = 1;
const TIMER_AUTOHIDE: usize = 2;
const TIMER_LEAVE: usize = 3;
const TIMER_TOOLTIP: usize = 4;
const TIMER_TIMELINE: usize = 5;
const TIMER_DRAG_FLUSH: usize = 6;

const FADE_TICK_MS: u32 = 16;
const FADE_IN_MS: u64 = 150;
const FADE_OUT_MS: u64 = 200;
const AUTOHIDE_MS: u32 = 3000;
const LEAVE_HIDE_MS: u32 = 80;
const TOOLTIP_DELAY_MS: u32 = 400;
const TIMELINE_TICK_MS: u32 = 333;
const TIMELINE_PAUSED_LIVE_TICK_MS: u32 = 1000;
const VOL_DRAG_SEND_MS: u128 = 100;
const DRAG_RASTER_MS: u128 = 16;

/// Altura lógica de la capa (franja de controles abajo + degradado + hueco superior para tooltips).
pub const OVERLAY_LOGICAL_H: f32 = 100.0;

const PAD_X: f32 = 10.0;
const SEEK_H: f32 = 14.0;
const ROW_GAP: f32 = 4.0;
const BTN_SIZE: f32 = 30.0;
const BTN_GAP: f32 = 4.0;
const BOTTOM_PAD: f32 = 6.0;
const VOL_SLIDER_W: f32 = 80.0;
const SPEED_BTN_W: f32 = 52.0;
const QUALITY_LABEL_BTN_W: f32 = 96.0;
const QUALITY_ICON_BTN_W: f32 = 32.0;
const SEP_W: f32 = 9.0;
const TRACK_PAD_X: f32 = 7.0;
const VOL_PAD_X: f32 = 4.0;
const CACHE_START_MARGIN_SECS: f64 = 0.5;
const GO_LIVE_MARGIN_SECS: f64 = 1.5;

struct HwndGuard(HWND);

impl HwndGuard {
    fn take(mut self) -> HWND {
        std::mem::take(&mut self.0)
    }
}

impl Drop for HwndGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` es una ventana hija creada en este hilo y aún no transferida.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

pub struct OverlayWindow {
    hwnd: HWND,
    host_hwnd: HWND,
    inner: Rc<RefCell<OverlayInner>>,
}

impl OverlayWindow {
    pub fn create(
        main_raw: crate::win::RawHwnd,
        host_raw: crate::win::RawHwnd,
        on_action: ActionSink,
        sampler: Option<TimelineSampler>,
    ) -> anyhow::Result<Self> {
        register_class()?;
        let main_hwnd = hwnd_from_raw(main_raw);
        let host_hwnd = hwnd_from_raw(host_raw);
        // SAFETY: `GetModuleHandleW(None)` devuelve el módulo del ejecutable actual.
        let module = unsafe { GetModuleHandleW(PCWSTR::null())? };
        let style = WS_CHILD | WS_CLIPSIBLINGS;
        // SAFETY: clase registrada; `main_hwnd` es la ventana principal viva de este hilo.
        let hwnd_guard = match unsafe {
            CreateWindowExW(
                WS_EX_LAYERED,
                OVERLAY_CLASS,
                w!("PurpuraOverlay"),
                style,
                0,
                0,
                16,
                16,
                Some(main_hwnd),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
        } {
            Ok(h) => HwndGuard(h),
            Err(e) => {
                log::debug!(
                    "CreateWindowExW(WS_CHILD|WS_EX_LAYERED) directo falló ({e:#}); aplicando GWL_EXSTYLE"
                );
                // SAFETY: respaldo creando `WS_CHILD` normal y añadiendo `WS_EX_LAYERED`.
                let h = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        OVERLAY_CLASS,
                        w!("PurpuraOverlay"),
                        style,
                        0,
                        0,
                        16,
                        16,
                        Some(main_hwnd),
                        None,
                        Some(HINSTANCE(module.0)),
                        None,
                    )?
                };
                let guard = HwndGuard(h);
                // SAFETY: `h` es una ventana hija recién creada de este hilo.
                unsafe {
                    SetWindowLongPtrW(h, GWL_EXSTYLE, WS_EX_LAYERED.0 as isize);
                    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                    anyhow::ensure!(
                        (ex & WS_EX_LAYERED.0) != 0,
                        "no se pudo activar WS_EX_LAYERED en la ventana de controles"
                    );
                }
                guard
            }
        };

        let initial_state = OverlayViewState::default();
        let surface = D2dSurface::new(&initial_state)?;
        let layout = OverlayLayout::compute(320, 100, 1.0, &initial_state, true);
        let hwnd = hwnd_guard.take();
        let inner = Rc::new(RefCell::new(OverlayInner {
            hwnd,
            main_hwnd,
            host_hwnd,
            surface,
            layout,
            state: initial_state,
            timeline: TimelineState::default(),
            client_rect: crate::win::PixelRect {
                x: 0,
                y: 0,
                w: 320,
                h: 100,
            },
            alpha: 0,
            fade_dir: FadeDir::None,
            fade_start: Instant::now(),
            fade_from: 0,
            fade_timer_on: false,
            autohide_timer_on: false,
            leave_timer_on: false,
            tooltip_timer_on: false,
            timeline_timer_on: false,
            drag_flush_timer_on: false,
            timeline_timer_ms: 0,
            tooltip_visible: false,
            tracking_overlay: false,
            hovered: None,
            hover_x: 0.0,
            dragging: None,
            last_vol_send: Instant::now(),
            vol_drag_pending_send: false,
            last_drag_raster: None,
            dirty_raster: true,
            on_action: Rc::from(on_action),
            sampler: sampler.map(Rc::from),
            wheel_rest: 0,
            last_cut: (0, 0, Vec::new()),
            pending_actions: Vec::new(),
            pending_focus_main: false,
            pending_sample: false,
            failed: false,
            suspended: true,
            render_fail_count: 0,
            render_fail_window_start: None,
            last_render_warn: None,
        }));
        OVERLAY_REGISTRY.with(|reg| {
            reg.borrow_mut().insert(raw(hwnd), Rc::clone(&inner));
        });
        HOST_TO_OVERLAY.with(|map| {
            map.borrow_mut().insert(host_raw, raw(hwnd));
        });
        Ok(Self {
            hwnd,
            host_hwnd,
            inner,
        })
    }

    pub fn raw_hwnd(&self) -> crate::win::RawHwnd {
        raw(self.hwnd)
    }

    pub fn bound_host(&self) -> crate::win::RawHwnd {
        raw(self.host_hwnd)
    }

    pub fn is_failed(&self) -> bool {
        self.inner.try_borrow().is_ok_and(|inner| inner.failed)
    }

    pub fn is_suspended(&self) -> bool {
        self.inner.try_borrow().is_ok_and(|inner| inner.suspended)
    }

    pub fn is_visible(&self) -> bool {
        self.inner
            .try_borrow()
            .is_ok_and(|inner| inner.alpha > 0 || inner.fade_dir == FadeDir::In)
    }

    pub fn set_timeline_sampler(&self, sampler: Option<TimelineSampler>) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.sampler = sampler.map(Rc::from);
        }
    }

    pub fn rebind_host(&mut self, new_host_raw: crate::win::RawHwnd) {
        let old_raw = raw(self.host_hwnd);
        if old_raw == new_host_raw {
            return;
        }
        HOST_TO_OVERLAY.with(|map| {
            if let Ok(mut m) = map.try_borrow_mut() {
                m.remove(&old_raw);
                if new_host_raw != 0 {
                    m.insert(new_host_raw, raw(self.hwnd));
                }
            }
        });
        self.host_hwnd = hwnd_from_raw(new_host_raw);
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.host_hwnd = self.host_hwnd;
            inner.ensure_z_order();
        }
    }

    pub fn sync(
        &self,
        rect: crate::win::PixelRect,
        ppp: f32,
        state: &OverlayViewState,
        timeline: Option<&TimelineState>,
    ) {
        {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                return;
            };
            if inner.failed {
                return;
            }
            let pos_changed = inner.client_rect != rect;
            let size_changed = inner.client_rect.w != rect.w
                || inner.client_rect.h != rect.h
                || (inner.layout.ppp - ppp.max(0.5)).abs() > 0.005
                || inner.state.show_quality_label != state.show_quality_label
                || inner.state.show_skip != state.show_skip
                || inner.state.show_volume != state.show_volume
                || inner.state.show_clip != state.show_clip
                || inner.state.show_speed != state.show_speed
                || inner.state.show_pip != state.show_pip
                || inner.state.show_listen != state.show_listen
                || inner.state.show_chat != state.show_chat
                || inner.state.show_theater != state.show_theater
                || inner.state.show_more != state.show_more
                || inner.state.has_speed != state.has_speed
                || inner.state.buffering != state.buffering;

            let was_paused = inner.state.paused;
            let was_popup_open = inner.state.popup_open();
            let mut state_changed = &inner.state != state;
            let mut timeline_changed = false;
            let mut live_changed = false;

            if let Some(tl) = timeline
                && inner.dragging != Some(ControlHit::SeekBar)
                && &inner.timeline != tl
            {
                live_changed = inner.timeline.live != tl.live;
                timeline_changed = true;
                inner.timeline = tl.clone();
            }

            // Durante el arrastre de volumen local, conservamos la posición visual recién pintada.
            let preserved_volume = (inner.dragging == Some(ControlHit::VolumeSlider))
                .then_some((inner.state.volume, inner.state.muted));

            if state_changed {
                inner.state = state.clone();
                if let Some((v, m)) = preserved_volume {
                    inner.state.volume = v;
                    inner.state.muted = m;
                    state_changed = &inner.state != state;
                }
            }

            inner.client_rect = rect;
            if size_changed || live_changed {
                inner.layout =
                    OverlayLayout::compute(rect.w, rect.h, ppp, &inner.state, inner.timeline.live);
                if inner.alpha > 0 {
                    let _ = inner.refresh_hover_from_cursor();
                }
            }
            if pos_changed {
                inner.ensure_z_order();
            }
            inner.suspended = false;

            let is_paused = inner.state.paused;
            let is_popup_open = inner.state.popup_open();

            if is_popup_open {
                inner.stop_autohide_timer();
                inner.stop_leave_timer();
                inner.stop_tooltip_timer();
                inner.tooltip_visible = false;
                if inner.alpha < 255 {
                    inner.dirty_raster |= size_changed || state_changed || timeline_changed;
                    inner.show_animated();
                    drop(inner);
                    flush_effects(&self.inner);
                    return;
                }
            }
            if is_paused {
                inner.stop_autohide_timer();
                inner.stop_leave_timer();
                if inner.timeline.live {
                    if !was_paused && inner.alpha > 0 {
                        inner.start_timeline_timer();
                    }
                } else {
                    inner.stop_timeline_timer();
                }
                if !was_paused && inner.alpha < 255 {
                    inner.dirty_raster |= size_changed || state_changed || timeline_changed;
                    inner.show_animated();
                    drop(inner);
                    flush_effects(&self.inner);
                    return;
                }
            } else {
                if was_paused && inner.alpha > 0 {
                    inner.start_timeline_timer();
                }
                if ((was_paused && !is_popup_open) || (was_popup_open && !is_popup_open))
                    && inner.alpha > 0
                {
                    if inner.is_cursor_inside_video_or_overlay() {
                        inner.start_autohide_timer();
                    } else {
                        inner.start_leave_timer();
                    }
                }
            }

            if size_changed || state_changed || timeline_changed {
                if inner.alpha > 0 {
                    let alpha = inner.alpha;
                    inner.rerender_and_push_alpha(alpha);
                } else {
                    inner.dirty_raster = true;
                }
            }
        }
        flush_effects(&self.inner);
    }

    pub fn button_rect_in_main(&self, hit: ControlHit) -> Option<crate::win::PixelRect> {
        let inner = self.inner.try_borrow().ok()?;
        let r = inner.layout.rect_of(hit)?;
        let x = inner.client_rect.x + r.left.round() as i32;
        let y = inner.client_rect.y + r.top.round() as i32;
        let w = (r.right - r.left).round().max(1.0) as i32;
        let h = (r.bottom - r.top).round().max(1.0) as i32;
        Some(crate::win::PixelRect { x, y, w, h })
    }

    pub fn suspend(&self) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.suspend_now();
        }
        flush_effects(&self.inner);
    }

    pub fn update_cut(&self, overlays_in_main: &[crate::win::PixelRect]) {
        let Ok(mut inner) = self.inner.try_borrow_mut() else {
            return;
        };
        let vr = inner.client_rect;
        let holes = crate::win::holes_in(vr, overlays_in_main);
        let want = if holes.is_empty() {
            (0, 0, Vec::new())
        } else {
            (vr.w, vr.h, holes)
        };
        if inner.last_cut != want {
            crate::win::cut_holes(raw(self.hwnd), want.0, want.1, &want.2);
            inner.last_cut = want;
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.stop_all_timers();
        }
        let _ = HOST_TO_OVERLAY.try_with(|map| {
            if let Ok(mut m) = map.try_borrow_mut()
                && m.get(&raw(self.host_hwnd)).copied() == Some(raw(self.hwnd))
            {
                m.remove(&raw(self.host_hwnd));
            }
        });
        let _ = OVERLAY_REGISTRY.try_with(|reg| {
            if let Ok(mut r) = reg.try_borrow_mut() {
                r.remove(&raw(self.hwnd));
            }
        });
        // SAFETY: `self.hwnd` es nuestra ventana hija viva; tras esto no se vuelve a usar.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
