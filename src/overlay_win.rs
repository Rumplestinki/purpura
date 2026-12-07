//! Ventana superpuesta de controles sobre el vídeo (`WS_CHILD | WS_CLIPSIBLINGS | WS_EX_LAYERED`).
//!
//! Se dibuja en un DIB de 32 bits con alfa premultiplicado usando Direct2D y DirectWrite con
//! brochas y formatos de texto en caché. Toda la interacción local (hover, tooltips con
//! temporizador de un solo disparo, arrastre de línea de tiempo y volumen, y fundido por
//! `SourceConstantAlpha`) vive aquí sin despertar a `egui`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BRUSH_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1GradientStopCollection,
    ID2D1LinearGradientBrush, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC,
    HGDIOBJ, PtInRect, ScreenToClient, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetCursorPos,
    GetWindowLongPtrW, GetWindowRect, HCURSOR, HWND_TOP, IDC_ARROW, IDC_HAND, KillTimer,
    LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, ULW_ALPHA,
    UpdateLayeredWindow, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED,
};
use windows::core::{PCWSTR, w};

use crate::win::{self, HostHover, PixelRect, RawHwnd};

const WM_MOUSELEAVE: u32 = 0x02A3;
const HTTRANSPARENT: isize = -1;
const HTCLIENT: isize = 1;

const OVERLAY_CLASS: PCWSTR = w!("PurpuraVideoOverlayLayered");

const TIMER_FADE: usize = 1;
const TIMER_AUTOHIDE: usize = 2;
const TIMER_LEAVE: usize = 3;
const TIMER_TOOLTIP: usize = 4;
const TIMER_TIMELINE: usize = 5;

const FADE_TICK_MS: u32 = 16;
const FADE_IN_MS: u64 = 150;
const FADE_OUT_MS: u64 = 200;
const AUTOHIDE_MS: u32 = 3000;
const LEAVE_HIDE_MS: u32 = 80;
const TOOLTIP_DELAY_MS: u32 = 400;
const TIMELINE_TICK_MS: u32 = 333;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlHit {
    SeekBar,
    PlayPause,
    SkipBack,
    SkipFwd,
    Mute,
    VolumeSlider,
    LiveBadge,
    QualityMenu,
    Speed,
    Clip,
    Pip,
    Listen,
    Chat,
    Theater,
    MoreMenu,
    Fullscreen,
}

#[derive(Debug, Clone)]
pub enum OverlayAction {
    TogglePlay,
    SeekAbsolute(f64),
    GoLive,
    Skip(f64),
    ToggleMute,
    SetVolume(f64),
    VolumeWheel(i32),
    ToggleQualityMenu,
    ToggleMoreMenu,
    NextSpeed,
    ResetSpeed,
    SaveClip,
    TogglePip,
    ToggleListen,
    ToggleChat,
    ToggleTheater,
    ToggleFullscreen,
    VideoClick,
    VideoDoubleClick,
    VideoRightClick,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineState {
    pub live: bool,
    pub at_live: bool,
    pub lo: f64,
    pub hi: f64,
    pub buf_lo: f64,
    pub pos: f64,
    pub buf_start_frac: f32,
    pub pos_frac: f32,
    pub badge_or_clock: String,
}

impl Default for TimelineState {
    fn default() -> Self {
        Self {
            live: true,
            at_live: true,
            lo: 0.0,
            hi: 0.0,
            buf_lo: 0.0,
            pos: 0.0,
            buf_start_frac: 0.0,
            pos_frac: 0.0,
            badge_or_clock: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OverlayViewState {
    pub paused: bool,
    pub muted: bool,
    pub volume: f64,
    pub buffering: bool,
    pub has_speed: bool,
    pub speed_on: bool,
    pub speed_label: String,
    pub quality_label: String,
    pub show_quality_label: bool,
    pub show_skip: bool,
    pub show_volume: bool,
    pub show_clip: bool,
    pub show_speed: bool,
    pub show_pip: bool,
    pub show_listen: bool,
    pub show_chat: bool,
    pub show_theater: bool,
    pub show_more: bool,
    pub listening: bool,
    pub chat_shown: bool,
    pub chat_fits: bool,
    pub theater: bool,
    pub fullscreen: bool,
    pub quality_menu_open: bool,
    pub more_menu_open: bool,
    pub reduce_animations: bool,
    pub accent_rgb: [u8; 3],
    pub surface_rgb: [u8; 3],
    pub border_rgb: [u8; 3],
}

impl OverlayViewState {
    fn popup_open(&self) -> bool {
        self.quality_menu_open || self.more_menu_open
    }
}

impl Default for OverlayViewState {
    fn default() -> Self {
        Self {
            paused: false,
            muted: false,
            volume: 100.0,
            buffering: false,
            has_speed: false,
            speed_on: false,
            speed_label: "1×".into(),
            quality_label: "Auto".into(),
            show_quality_label: true,
            show_skip: true,
            show_volume: true,
            show_clip: true,
            show_speed: false,
            show_pip: true,
            show_listen: false,
            show_chat: true,
            show_theater: true,
            show_more: false,
            listening: false,
            chat_shown: true,
            chat_fits: true,
            theater: false,
            fullscreen: false,
            quality_menu_open: false,
            more_menu_open: false,
            reduce_animations: false,
            accent_rgb: [139, 92, 246],
            surface_rgb: [25, 25, 34],
            border_rgb: [66, 62, 88],
        }
    }
}

#[derive(Debug, Default, Clone)]
struct OverlayLayout {
    w: i32,
    h: i32,
    ppp: f32,
    grad_top: f32,
    hit_top: f32,
    seek_rect: D2D_RECT_F,
    clock_rect: Option<D2D_RECT_F>,
    buffering_rect: Option<D2D_RECT_F>,
    separator_x: Option<f32>,
    row_top: f32,
    row_bottom: f32,
    items: Vec<(ControlHit, D2D_RECT_F)>,
}

impl OverlayLayout {
    fn compute(w: i32, h: i32, ppp: f32, state: &OverlayViewState, live: bool) -> Self {
        let wf = w.max(1) as f32;
        let hf = h.max(1) as f32;
        let s = ppp.max(0.5);
        let pad_x = PAD_X * s;
        let btn = BTN_SIZE * s;
        let gap = BTN_GAP * s;
        let seek_h = SEEK_H * s;
        let row_gap = ROW_GAP * s;
        let bottom_pad = BOTTOM_PAD * s;
        let controls_h = seek_h + row_gap + btn + bottom_pad;
        let controls_top = (hf - controls_h).max(2.0 * s);
        let grad_top = (controls_top - 16.0 * s).max(0.0);
        let hit_top = (controls_top - 10.0 * s).max(0.0);

        let seek_rect = D2D_RECT_F {
            left: pad_x,
            top: controls_top,
            right: (wf - pad_x).max(pad_x + 16.0 * s),
            bottom: (controls_top + seek_h).min(hf),
        };
        let row_y = (seek_rect.bottom + row_gap).min(hf - btn);
        let row_bottom = (row_y + btn).min(hf - bottom_pad.min(hf * 0.1));

        let mut items = Vec::new();
        items.push((ControlHit::SeekBar, seek_rect));

        // Grupo derecho, de derecha a izquierda (igual que `controls.rs`).
        let mut rx = (wf - pad_x).max(pad_x + btn);
        let mut push_right = |rx: &mut f32, hit: ControlHit, width: f32| {
            *rx -= width;
            let r = D2D_RECT_F {
                left: rx.max(pad_x),
                top: row_y,
                right: (*rx + width).min(wf - pad_x),
                bottom: row_bottom,
            };
            *rx -= gap;
            items.push((hit, r));
            r
        };

        push_right(&mut rx, ControlHit::Fullscreen, btn);
        if state.show_more {
            push_right(&mut rx, ControlHit::MoreMenu, btn);
        }
        if state.show_theater {
            push_right(&mut rx, ControlHit::Theater, btn);
        }
        if state.show_chat {
            push_right(&mut rx, ControlHit::Chat, btn);
        }
        if state.show_listen {
            push_right(&mut rx, ControlHit::Listen, btn);
        }
        if state.show_pip {
            push_right(&mut rx, ControlHit::Pip, btn);
        }

        let sep_x = rx - SEP_W * s * 0.5;
        rx -= SEP_W * s;

        if state.show_clip {
            push_right(&mut rx, ControlHit::Clip, btn);
        }
        if state.show_speed && state.has_speed {
            push_right(&mut rx, ControlHit::Speed, SPEED_BTN_W * s);
        }
        let q_w = if state.show_quality_label {
            QUALITY_LABEL_BTN_W * s
        } else {
            QUALITY_ICON_BTN_W * s
        };
        let q_rect = push_right(&mut rx, ControlHit::QualityMenu, q_w);
        let right_edge = (q_rect.left - gap).max(pad_x);

        // Grupo izquierdo, de izquierda a derecha sin pisar al derecho.
        let mut lx = pad_x;
        let mut push_left = |hit: ControlHit, width: f32| {
            if lx + width * 0.5 > right_edge {
                return;
            }
            let r = D2D_RECT_F {
                left: lx,
                top: row_y,
                right: (lx + width).min(right_edge),
                bottom: row_bottom,
            };
            lx = r.right + gap;
            items.push((hit, r));
        };

        push_left(ControlHit::PlayPause, btn);
        if state.show_skip {
            push_left(ControlHit::SkipBack, btn);
            push_left(ControlHit::SkipFwd, btn);
        }
        push_left(ControlHit::Mute, btn);
        if state.show_volume {
            push_left(ControlHit::VolumeSlider, VOL_SLIDER_W * s);
            lx += 4.0 * s;
        }

        let mut clock_rect = None;
        let status_w = if live { 108.0 * s } else { 132.0 * s };
        let avail = right_edge - lx;
        if avail >= 36.0 * s {
            let w = status_w.min(avail);
            let r = D2D_RECT_F {
                left: lx,
                top: row_y,
                right: lx + w,
                bottom: row_bottom,
            };
            lx = r.right + gap;
            if live {
                items.push((ControlHit::LiveBadge, r));
            } else {
                clock_rect = Some(r);
            }
        }

        let buffering_rect = if state.buffering && right_edge - lx >= 18.0 * s {
            Some(D2D_RECT_F {
                left: lx,
                top: row_y,
                right: (lx + 20.0 * s).min(right_edge),
                bottom: row_bottom,
            })
        } else {
            None
        };

        Self {
            w,
            h,
            ppp: s,
            grad_top,
            hit_top,
            seek_rect,
            clock_rect,
            buffering_rect,
            separator_x: (sep_x > pad_x).then_some(sep_x),
            row_top: row_y,
            row_bottom,
            items,
        }
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<ControlHit> {
        for (hit, r) in self.items.iter().rev() {
            if px >= r.left && px <= r.right && py >= r.top && py <= r.bottom {
                return Some(*hit);
            }
        }
        None
    }

    fn rect_of(&self, target: ControlHit) -> Option<D2D_RECT_F> {
        self.items
            .iter()
            .find(|(h, _)| *h == target)
            .map(|(_, r)| *r)
    }
}

fn color_f(rgb: [u8; 3], a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(rgb[0]) / 255.0,
        g: f32::from(rgb[1]) / 255.0,
        b: f32::from(rgb[2]) / 255.0,
        a,
    }
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    [ch(a[0], b[0]), ch(a[1], b[1]), ch(a[2], b[2])]
}

struct CachedBrushes {
    track: ID2D1SolidColorBrush,
    buf: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    accent_soft: ID2D1SolidColorBrush,
    accent_bg: ID2D1SolidColorBrush,
    white: ID2D1SolidColorBrush,
    text: ID2D1SolidColorBrush,
    dim: ID2D1SolidColorBrush,
    faint: ID2D1SolidColorBrush,
    hover: ID2D1SolidColorBrush,
    live: ID2D1SolidColorBrush,
    warn: ID2D1SolidColorBrush,
    sep: ID2D1SolidColorBrush,
    tooltip_bg: ID2D1SolidColorBrush,
    tooltip_border: ID2D1SolidColorBrush,
    grad_brush: ID2D1LinearGradientBrush,
    _grad_stops: ID2D1GradientStopCollection,
    accent_rgb: [u8; 3],
    surface_rgb: [u8; 3],
    border_rgb: [u8; 3],
}

impl CachedBrushes {
    fn new(dc: &ID2D1DCRenderTarget, state: &OverlayViewState) -> anyhow::Result<Self> {
        let solid = |c: D2D1_COLOR_F| -> anyhow::Result<ID2D1SolidColorBrush> {
            // SAFETY: `dc` es un render target Direct2D válido en este hilo.
            Ok(unsafe { dc.CreateSolidColorBrush(&c, None)? })
        };
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F {
                    r: 0.043,
                    g: 0.043,
                    b: 0.063,
                    a: 0.0,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.35,
                color: D2D1_COLOR_F {
                    r: 0.043,
                    g: 0.043,
                    b: 0.063,
                    a: 0.52,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 0.043,
                    g: 0.043,
                    b: 0.063,
                    a: 0.88,
                },
            },
        ];
        // SAFETY: `stops` vive durante la creación de la colección y el pincel lineal en `dc`.
        let grad_stops = unsafe {
            dc.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?
        };
        // SAFETY: `grad_stops` pertenece al mismo `dc`.
        let grad_brush = unsafe {
            dc.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { x: 0.0, y: 0.0 },
                    endPoint: Vector2 { x: 0.0, y: 100.0 },
                },
                Some(&D2D1_BRUSH_PROPERTIES {
                    opacity: 1.0,
                    transform: Matrix3x2::identity(),
                }),
                &grad_stops,
            )?
        };
        let accent_soft_rgb = mix_rgb(state.accent_rgb, [255, 255, 255], 0.35);
        Ok(Self {
            track: solid(D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.22,
            })?,
            buf: solid(D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.42,
            })?,
            accent: solid(color_f(state.accent_rgb, 1.0))?,
            accent_soft: solid(color_f(accent_soft_rgb, 1.0))?,
            accent_bg: solid(color_f(state.accent_rgb, 0.28))?,
            white: solid(D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            })?,
            text: solid(color_f([237, 236, 245], 1.0))?,
            dim: solid(color_f([188, 187, 208], 0.94))?,
            faint: solid(color_f([142, 141, 162], 0.65))?,
            hover: solid(D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.16,
            })?,
            live: solid(color_f([235, 64, 72], 1.0))?,
            warn: solid(color_f([240, 180, 60], 1.0))?,
            sep: solid(D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.22,
            })?,
            tooltip_bg: solid(color_f(state.surface_rgb, 0.96))?,
            tooltip_border: solid(color_f(state.border_rgb, 1.0))?,
            grad_brush,
            _grad_stops: grad_stops,
            accent_rgb: state.accent_rgb,
            surface_rgb: state.surface_rgb,
            border_rgb: state.border_rgb,
        })
    }

    fn sync_theme(&mut self, state: &OverlayViewState) {
        if self.accent_rgb != state.accent_rgb {
            self.accent_rgb = state.accent_rgb;
            let soft = mix_rgb(state.accent_rgb, [255, 255, 255], 0.35);
            // SAFETY: pinceles COM creados en nuestro render target vivo.
            unsafe {
                self.accent.SetColor(&color_f(state.accent_rgb, 1.0));
                self.accent_soft.SetColor(&color_f(soft, 1.0));
                self.accent_bg.SetColor(&color_f(state.accent_rgb, 0.28));
            }
        }
        if self.surface_rgb != state.surface_rgb {
            self.surface_rgb = state.surface_rgb;
            // SAFETY: pincel COM válido.
            unsafe {
                self.tooltip_bg.SetColor(&color_f(state.surface_rgb, 0.96));
            }
        }
        if self.border_rgb != state.border_rgb {
            self.border_rgb = state.border_rgb;
            // SAFETY: pincel COM válido.
            unsafe {
                self.tooltip_border
                    .SetColor(&color_f(state.border_rgb, 1.0));
            }
        }
    }
}

struct CachedFormats {
    ppp_milli: i32,
    btn: IDWriteTextFormat,
    clock: IDWriteTextFormat,
    tip: IDWriteTextFormat,
}

impl CachedFormats {
    fn new(dw: &IDWriteFactory, ppp: f32) -> anyhow::Result<Self> {
        let s = ppp.max(0.5);
        let mk = |family: PCWSTR,
                  size: f32,
                  semibold: bool,
                  center: bool|
         -> anyhow::Result<IDWriteTextFormat> {
            let weight = if semibold {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            // SAFETY: `dw` es una factoría DirectWrite válida; los literales PCWSTR terminan en NUL.
            let fmt = unsafe {
                dw.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("es-ES"),
                )?
            };
            // SAFETY: `fmt` acaba de crearse con éxito.
            unsafe {
                fmt.SetTextAlignment(if center {
                    DWRITE_TEXT_ALIGNMENT_CENTER
                } else {
                    DWRITE_TEXT_ALIGNMENT_LEADING
                })?;
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            Ok(fmt)
        };
        Ok(Self {
            ppp_milli: (s * 1000.0).round() as i32,
            btn: mk(w!("Segoe UI Semibold"), 12.5 * s, true, true)?,
            clock: mk(w!("Segoe UI"), 12.5 * s, false, false)?,
            tip: mk(w!("Segoe UI"), 12.0 * s, false, true)?,
        })
    }
}

/// Superficie DIB 32bpp premultiplicada + Direct2D/DirectWrite con recursos en caché.
struct D2dSurface {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    dc_target: ID2D1DCRenderTarget,
    brushes: CachedBrushes,
    formats: CachedFormats,
    mem_dc: HDC,
    bitmap: Option<HBITMAP>,
    old_obj: Option<HGDIOBJ>,
    w: i32,
    h: i32,
}

impl D2dSurface {
    fn new(initial_state: &OverlayViewState) -> anyhow::Result<Self> {
        // SAFETY: creación estándar de factorías COM de Direct2D (single-threaded) y DirectWrite.
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        // SAFETY: factoría compartida de DirectWrite.
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: Default::default(),
        };
        // SAFETY: `props` configura BGRA8 premultiplicado para `UpdateLayeredWindow`.
        let dc_target = unsafe { d2d_factory.CreateDCRenderTarget(&props)? };
        // SAFETY: DC de memoria compatible con la pantalla, liberado en `Drop`.
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        anyhow::ensure!(!mem_dc.is_invalid(), "CreateCompatibleDC falló");
        let brushes = CachedBrushes::new(&dc_target, initial_state)?;
        let formats = CachedFormats::new(&dwrite_factory, 1.0)?;
        Ok(Self {
            d2d_factory,
            dwrite_factory,
            dc_target,
            brushes,
            formats,
            mem_dc,
            bitmap: None,
            old_obj: None,
            w: 0,
            h: 0,
        })
    }

    fn ensure_size(&mut self, w: i32, h: i32) -> anyhow::Result<()> {
        let w = w.max(1);
        let h = h.max(1);
        if self.w == w && self.h == h && self.bitmap.is_some() {
            return Ok(());
        }
        self.release_bitmap();
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut raw_bits: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `bmi` describe un DIB top-down de 32 bits compatible con `self.mem_dc`.
        let bmp = unsafe {
            CreateDIBSection(
                Some(self.mem_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            )?
        };
        // SAFETY: seleccionamos el DIB recién creado en nuestro DC y guardamos el anterior.
        let old = unsafe { SelectObject(self.mem_dc, HGDIOBJ(bmp.0)) };
        self.bitmap = Some(bmp);
        self.old_obj = Some(old);
        self.w = w;
        self.h = h;
        Ok(())
    }

    fn release_bitmap(&mut self) {
        if let Some(old) = self.old_obj.take() {
            // SAFETY: restauramos el objeto previo antes de borrar el DIB.
            unsafe {
                SelectObject(self.mem_dc, old);
            }
        }
        if let Some(bmp) = self.bitmap.take() {
            // SAFETY: `bmp` ya no está seleccionado en `self.mem_dc`.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
        }
    }

    fn ensure_formats(&mut self, ppp: f32) -> anyhow::Result<()> {
        let want = (ppp.max(0.5) * 1000.0).round() as i32;
        if self.formats.ppp_milli != want {
            self.formats = CachedFormats::new(&self.dwrite_factory, ppp)?;
        }
        Ok(())
    }

    fn measure_text(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        let u16s: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: `self.dwrite_factory` y `fmt` están vivos; se mide sin ajustar línea.
        let Ok(layout) = (unsafe {
            self.dwrite_factory
                .CreateTextLayout(&u16s, fmt, 600.0, 40.0)
        }) else {
            return 80.0;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` apunta a memoria válida en pila.
        if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
            metrics.widthIncludingTrailingWhitespace
        } else {
            80.0
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        layout: &OverlayLayout,
        state: &OverlayViewState,
        timeline: &TimelineState,
        hovered: Option<ControlHit>,
        dragging: Option<ControlHit>,
        tooltip: Option<(&str, f32)>,
    ) -> anyhow::Result<()> {
        self.ensure_size(layout.w, layout.h)?;
        self.ensure_formats(layout.ppp)?;
        self.brushes.sync_theme(state);

        let rc = RECT {
            left: 0,
            top: 0,
            right: layout.w,
            bottom: layout.h,
        };
        let s = layout.ppp;
        // SAFETY: `self.mem_dc` tiene un DIB válido de `layout.w × layout.h` durante todo el
        // bloque `BeginDraw` .. `EndDraw`, y todos los pinceles/formatos pertenecen a `dc_target`.
        unsafe {
            self.dc_target.BindDC(self.mem_dc, &rc)?;
            self.dc_target.BeginDraw();
            self.dc_target.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // 1. Degradado inferior (transparente arriba -> oscuro abajo), dejando arriba hueco
            // transparente para el tooltip sin tapar vídeo.
            self.brushes.grad_brush.SetStartPoint(Vector2 {
                x: 0.0,
                y: layout.grad_top,
            });
            self.brushes.grad_brush.SetEndPoint(Vector2 {
                x: 0.0,
                y: layout.h as f32,
            });
            self.dc_target.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: layout.grad_top,
                    right: layout.w as f32,
                    bottom: layout.h as f32,
                },
                &self.brushes.grad_brush,
            );

            // 2. Línea de tiempo.
            self.draw_seek_bar(layout, timeline, hovered, dragging);

            // 3. Separador vertical entre calidad/velocidad/clip y modos de vista.
            if let Some(sx) = layout.separator_x {
                let top = layout.row_top + 5.0 * s;
                let bot = layout.row_bottom - 5.0 * s;
                if bot > top {
                    self.dc_target.DrawLine(
                        Vector2 { x: sx, y: top },
                        Vector2 { x: sx, y: bot },
                        &self.brushes.sep,
                        1.0 * s,
                        None,
                    );
                }
            }

            // 4. Controles de la fila inferior.
            for &(hit, r) in &layout.items {
                if hit == ControlHit::SeekBar {
                    continue;
                }
                self.draw_control(hit, r, s, state, timeline, hovered, dragging);
            }

            // 5. Reloj VOD/clip (no interactivo) y spinner de búfer.
            if let Some(cr) = layout.clock_rect
                && !timeline.badge_or_clock.is_empty()
            {
                self.draw_text(
                    cr,
                    &timeline.badge_or_clock,
                    &self.formats.clock,
                    &self.brushes.dim,
                );
            }
            if let Some(br) = layout.buffering_rect {
                self.draw_buffering_ring(br, s);
            }

            // 6. Tooltip superpuesto en la zona superior.
            if let Some((tip_text, anchor_cx)) = tooltip {
                self.draw_tooltip(layout, tip_text, anchor_cx);
            }

            self.dc_target.EndDraw(None, None)?;
        }
        Ok(())
    }

    unsafe fn draw_seek_bar(
        &self,
        layout: &OverlayLayout,
        timeline: &TimelineState,
        hovered: Option<ControlHit>,
        dragging: Option<ControlHit>,
    ) {
        let s = layout.ppp;
        let sr = layout.seek_rect;
        let active = hovered == Some(ControlHit::SeekBar) || dragging == Some(ControlHit::SeekBar);
        let track_h = if active { 6.0 * s } else { 3.5 * s };
        let cy = (sr.top + sr.bottom) * 0.5;
        let track_y = cy - track_h * 0.5;
        let pad = TRACK_PAD_X * s;
        let t_left = sr.left + pad;
        let t_right = (sr.right - pad).max(t_left + 8.0);
        let t_w = t_right - t_left;
        let radius = track_h * 0.5;

        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: t_left,
                        top: track_y,
                        right: t_right,
                        bottom: track_y + track_h,
                    },
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brushes.track,
            );
        }

        if timeline.hi <= timeline.lo {
            return;
        }

        let buf_x = t_left + t_w * timeline.buf_start_frac.clamp(0.0, 1.0);
        let pos_x = t_left + t_w * timeline.pos_frac.clamp(0.0, 1.0);
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            if timeline.live && t_right > buf_x {
                self.dc_target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: buf_x,
                            top: track_y,
                            right: t_right,
                            bottom: track_y + track_h,
                        },
                        radiusX: radius,
                        radiusY: radius,
                    },
                    &self.brushes.buf,
                );
            }
            if pos_x > buf_x {
                self.dc_target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: buf_x,
                            top: track_y,
                            right: pos_x,
                            bottom: track_y + track_h,
                        },
                        radiusX: radius,
                        radiusY: radius,
                    },
                    &self.brushes.accent,
                );
            }
            let thumb_r = if active { 6.5 * s } else { 4.2 * s };
            self.dc_target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { x: pos_x, y: cy },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                &self.brushes.white,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_control(
        &self,
        hit: ControlHit,
        r: D2D_RECT_F,
        s: f32,
        state: &OverlayViewState,
        timeline: &TimelineState,
        hovered: Option<ControlHit>,
        dragging: Option<ControlHit>,
    ) {
        let is_hover = hovered == Some(hit) && hit != ControlHit::VolumeSlider;
        let is_on = match hit {
            ControlHit::Theater => state.theater,
            ControlHit::Chat => state.chat_shown && state.chat_fits,
            ControlHit::Listen => state.listening,
            ControlHit::Speed => state.speed_on,
            ControlHit::QualityMenu => state.quality_menu_open,
            ControlHit::MoreMenu => state.more_menu_open,
            _ => false,
        };

        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            if is_hover || is_on {
                let bg = if is_hover {
                    &self.brushes.hover
                } else {
                    &self.brushes.accent_bg
                };
                self.dc_target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 6.0 * s,
                        radiusY: 6.0 * s,
                    },
                    bg,
                );
            }

            let fg = if hit == ControlHit::Chat && !state.chat_fits {
                &self.brushes.faint
            } else if is_on && !is_hover {
                &self.brushes.accent_soft
            } else {
                &self.brushes.text
            };

            match hit {
                ControlHit::PlayPause => {
                    if state.paused {
                        let _ = self.draw_play_icon(r, s, fg);
                    } else {
                        self.draw_pause_icon(r, s, fg);
                    }
                }
                ControlHit::SkipBack => {
                    let _ = self.draw_skip_icon(r, s, -1.0, fg);
                }
                ControlHit::SkipFwd => {
                    let _ = self.draw_skip_icon(r, s, 1.0, fg);
                }
                ControlHit::Mute => {
                    let muted = state.muted || state.volume <= 0.0;
                    let _ = self.draw_speaker_icon(r, s, muted, fg);
                }
                ControlHit::VolumeSlider => {
                    let vol_active = hovered == Some(ControlHit::VolumeSlider)
                        || dragging == Some(ControlHit::VolumeSlider);
                    self.draw_volume_slider(r, s, state, vol_active);
                }
                ControlHit::LiveBadge => {
                    let brush = if timeline.at_live {
                        &self.brushes.live
                    } else {
                        &self.brushes.warn
                    };
                    self.draw_text(r, &timeline.badge_or_clock, &self.formats.btn, brush);
                }
                ControlHit::QualityMenu => {
                    let txt = if state.show_quality_label {
                        format!("⚙ {}", state.quality_label)
                    } else {
                        "⚙".into()
                    };
                    self.draw_text(r, &txt, &self.formats.btn, fg);
                }
                ControlHit::Speed => {
                    self.draw_text(r, &state.speed_label, &self.formats.btn, fg);
                }
                ControlHit::Clip => self.draw_clip_icon(r, s, fg),
                ControlHit::Pip => self.draw_pip_icon(r, s, fg),
                ControlHit::Listen => {
                    let _ = self.draw_headphones_icon(r, s, fg);
                }
                ControlHit::Chat => {
                    let _ = self.draw_chat_icon(r, s, fg);
                }
                ControlHit::Theater => self.draw_theater_icon(r, s, fg),
                ControlHit::MoreMenu => self.draw_more_icon(r, s, fg),
                ControlHit::Fullscreen => self.draw_fullscreen_icon(r, s, state.fullscreen, fg),
                ControlHit::SeekBar => {}
            }
        }
    }

    unsafe fn draw_volume_slider(
        &self,
        r: D2D_RECT_F,
        s: f32,
        state: &OverlayViewState,
        active: bool,
    ) {
        let cy = (r.top + r.bottom) * 0.5;
        let pad = VOL_PAD_X * s;
        let vl = r.left + pad;
        let vr = (r.right - pad).max(vl + 8.0);
        let h2 = if active { 2.8 * s } else { 2.0 * s };
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: vl,
                        top: cy - h2,
                        right: vr,
                        bottom: cy + h2,
                    },
                    radiusX: h2,
                    radiusY: h2,
                },
                &self.brushes.track,
            );
            let frac = if state.muted {
                0.0
            } else {
                (state.volume / 130.0).clamp(0.0, 1.0) as f32
            };
            let vx = vl + (vr - vl) * frac;
            if vx > vl {
                self.dc_target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: vl,
                            top: cy - h2,
                            right: vx,
                            bottom: cy + h2,
                        },
                        radiusX: h2,
                        radiusY: h2,
                    },
                    &self.brushes.dim,
                );
            }
            let thumb_r = if active { 5.8 * s } else { 4.2 * s };
            self.dc_target.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { x: vx, y: cy },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                &self.brushes.white,
            );
        }
    }

    unsafe fn draw_tooltip(&self, layout: &OverlayLayout, text: &str, anchor_cx: f32) {
        let s = layout.ppp;
        let text_w = self.measure_text(text, &self.formats.tip);
        let tip_w = (text_w + 18.0 * s).min((layout.w as f32 - 12.0 * s).max(40.0 * s));
        let tip_h = 24.0 * s;
        let bottom = (layout.seek_rect.top - 6.0 * s).max(tip_h + 2.0 * s);
        let top = (bottom - tip_h).max(2.0 * s);
        let min_x = 6.0 * s;
        let max_x = (layout.w as f32 - tip_w - 6.0 * s).max(min_x);
        let left = (anchor_cx - tip_w * 0.5).clamp(min_x, max_x);
        let rect = D2D_RECT_F {
            left,
            top,
            right: left + tip_w,
            bottom: top + tip_h,
        };
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: 6.0 * s,
            radiusY: 6.0 * s,
        };
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target
                .FillRoundedRectangle(&rr, &self.brushes.tooltip_bg);
            self.dc_target
                .DrawRoundedRectangle(&rr, &self.brushes.tooltip_border, 1.0 * s, None);
            self.draw_text(rect, text, &self.formats.tip, &self.brushes.text);
        }
    }

    unsafe fn draw_text(
        &self,
        rect: D2D_RECT_F,
        text: &str,
        fmt: &IDWriteTextFormat,
        brush: &ID2D1SolidColorBrush,
    ) {
        let u16s: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.DrawText(
                &u16s,
                fmt,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                Default::default(),
            );
        }
    }

    unsafe fn draw_play_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> anyhow::Result<()> {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let dx = 5.5 * s;
        let dy = 6.5 * s;
        // SAFETY: construcción y rellenado de geometría Direct2D dentro de `BeginDraw`.
        unsafe {
            let geom = self.d2d_factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                Vector2 {
                    x: cx - dx * 0.7,
                    y: cy - dy,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            sink.AddLine(Vector2 { x: cx + dx, y: cy });
            sink.AddLine(Vector2 {
                x: cx - dx * 0.7,
                y: cy + dy,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.dc_target.FillGeometry(&geom, brush, None);
        }
        Ok(())
    }

    unsafe fn draw_pause_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let w = 3.2 * s;
        let h = 6.2 * s;
        let gap = 2.2 * s;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - gap - w,
                        top: cy - h,
                        right: cx - gap,
                        bottom: cy + h,
                    },
                    radiusX: 1.0 * s,
                    radiusY: 1.0 * s,
                },
                brush,
            );
            self.dc_target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx + gap,
                        top: cy - h,
                        right: cx + gap + w,
                        bottom: cy + h,
                    },
                    radiusX: 1.0 * s,
                    radiusY: 1.0 * s,
                },
                brush,
            );
        }
    }

    unsafe fn draw_skip_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        dir: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> anyhow::Result<()> {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let tw = 5.2 * s * dir;
        let th = 4.6 * s;
        // SAFETY: geometría Direct2D cerrada dentro de `BeginDraw`.
        unsafe {
            let geom = self.d2d_factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            for offset in [-3.2 * s * dir, 2.2 * s * dir] {
                let x0 = cx + offset - tw * 0.5;
                let x1 = cx + offset + tw * 0.5;
                sink.BeginFigure(Vector2 { x: x0, y: cy - th }, D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(Vector2 { x: x1, y: cy });
                sink.AddLine(Vector2 { x: x0, y: cy + th });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            }
            sink.Close()?;
            self.dc_target.FillGeometry(&geom, brush, None);
        }
        Ok(())
    }

    unsafe fn draw_speaker_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        muted: bool,
        brush: &ID2D1SolidColorBrush,
    ) -> anyhow::Result<()> {
        let cx = (r.left + r.right) * 0.5 - 1.5 * s;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: geometría Direct2D dentro de `BeginDraw`.
        unsafe {
            let geom = self.d2d_factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                Vector2 {
                    x: cx - 5.5 * s,
                    y: cy - 2.6 * s,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            sink.AddLine(Vector2 {
                x: cx - 2.4 * s,
                y: cy - 2.6 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 1.5 * s,
                y: cy - 6.0 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 1.5 * s,
                y: cy + 6.0 * s,
            });
            sink.AddLine(Vector2 {
                x: cx - 2.4 * s,
                y: cy + 2.6 * s,
            });
            sink.AddLine(Vector2 {
                x: cx - 5.5 * s,
                y: cy + 2.6 * s,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.dc_target.FillGeometry(&geom, brush, None);

            let stroke = 1.6 * s;
            if muted {
                let x0 = cx + 3.8 * s;
                let x1 = cx + 8.2 * s;
                self.dc_target.DrawLine(
                    Vector2 {
                        x: x0,
                        y: cy - 2.4 * s,
                    },
                    Vector2 {
                        x: x1,
                        y: cy + 2.4 * s,
                    },
                    brush,
                    stroke,
                    None,
                );
                self.dc_target.DrawLine(
                    Vector2 {
                        x: x0,
                        y: cy + 2.4 * s,
                    },
                    Vector2 {
                        x: x1,
                        y: cy - 2.4 * s,
                    },
                    brush,
                    stroke,
                    None,
                );
            } else {
                for (dx, dy) in [(4.0 * s, 2.8 * s), (6.6 * s, 5.0 * s)] {
                    self.dc_target.DrawLine(
                        Vector2 {
                            x: cx + dx - 0.6 * s,
                            y: cy - dy,
                        },
                        Vector2 {
                            x: cx + dx + 0.7 * s,
                            y: cy,
                        },
                        brush,
                        stroke,
                        None,
                    );
                    self.dc_target.DrawLine(
                        Vector2 {
                            x: cx + dx + 0.7 * s,
                            y: cy,
                        },
                        Vector2 {
                            x: cx + dx - 0.6 * s,
                            y: cy + dy,
                        },
                        brush,
                        stroke,
                        None,
                    );
                }
            }
        }
        Ok(())
    }

    unsafe fn draw_clip_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let box_r = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx - 6.5 * s,
                top: cy - 5.0 * s,
                right: cx + 6.5 * s,
                bottom: cy + 5.5 * s,
            },
            radiusX: 1.5 * s,
            radiusY: 1.5 * s,
        };
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target
                .DrawRoundedRectangle(&box_r, brush, 1.5 * s, None);
            self.dc_target.DrawLine(
                Vector2 {
                    x: cx - 6.5 * s,
                    y: cy - 1.4 * s,
                },
                Vector2 {
                    x: cx + 6.5 * s,
                    y: cy - 1.4 * s,
                },
                brush,
                1.3 * s,
                None,
            );
            for dx in [-3.2 * s, 0.4 * s, 3.6 * s] {
                self.dc_target.DrawLine(
                    Vector2 {
                        x: cx + dx,
                        y: cy - 5.0 * s,
                    },
                    Vector2 {
                        x: cx + dx - 1.6 * s,
                        y: cy - 1.4 * s,
                    },
                    brush,
                    1.3 * s,
                    None,
                );
            }
        }
    }

    unsafe fn draw_pip_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 7.0 * s,
                        top: cy - 5.2 * s,
                        right: cx + 7.0 * s,
                        bottom: cy + 5.2 * s,
                    },
                    radiusX: 1.5 * s,
                    radiusY: 1.5 * s,
                },
                brush,
                1.5 * s,
                None,
            );
            self.dc_target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx + 0.5 * s,
                        top: cy,
                        right: cx + 5.2 * s,
                        bottom: cy + 3.6 * s,
                    },
                    radiusX: 0.8 * s,
                    radiusY: 0.8 * s,
                },
                brush,
            );
        }
    }

    unsafe fn draw_headphones_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> anyhow::Result<()> {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: geometría Direct2D dentro de `BeginDraw`.
        unsafe {
            let geom = self.d2d_factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                Vector2 {
                    x: cx - 5.5 * s,
                    y: cy + 0.5 * s,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddLine(Vector2 {
                x: cx - 5.5 * s,
                y: cy - 3.2 * s,
            });
            sink.AddLine(Vector2 {
                x: cx - 2.6 * s,
                y: cy - 5.6 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 2.6 * s,
                y: cy - 5.6 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 5.5 * s,
                y: cy - 3.2 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 5.5 * s,
                y: cy + 0.5 * s,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.dc_target.DrawGeometry(&geom, brush, 1.6 * s, None);

            for sign in [-1.0f32, 1.0f32] {
                let x = cx + sign * 5.2 * s;
                self.dc_target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: x - 1.6 * s,
                            top: cy - 0.5 * s,
                            right: x + 1.6 * s,
                            bottom: cy + 5.2 * s,
                        },
                        radiusX: 1.2 * s,
                        radiusY: 1.2 * s,
                    },
                    brush,
                );
            }
        }
        Ok(())
    }

    unsafe fn draw_chat_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> anyhow::Result<()> {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5 - 0.5 * s;
        // SAFETY: geometría Direct2D dentro de `BeginDraw`.
        unsafe {
            let geom = self.d2d_factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                Vector2 {
                    x: cx - 6.5 * s,
                    y: cy - 4.8 * s,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            sink.AddLine(Vector2 {
                x: cx + 6.5 * s,
                y: cy - 4.8 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 6.5 * s,
                y: cy + 3.4 * s,
            });
            sink.AddLine(Vector2 {
                x: cx + 0.8 * s,
                y: cy + 3.4 * s,
            });
            sink.AddLine(Vector2 {
                x: cx - 3.2 * s,
                y: cy + 6.4 * s,
            });
            sink.AddLine(Vector2 {
                x: cx - 3.2 * s,
                y: cy + 3.4 * s,
            });
            sink.AddLine(Vector2 {
                x: cx - 6.5 * s,
                y: cy + 3.4 * s,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.dc_target.DrawGeometry(&geom, brush, 1.5 * s, None);
        }
        Ok(())
    }

    unsafe fn draw_theater_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 7.5 * s,
                        top: cy - 4.6 * s,
                        right: cx + 7.5 * s,
                        bottom: cy + 4.6 * s,
                    },
                    radiusX: 1.6 * s,
                    radiusY: 1.6 * s,
                },
                brush,
                1.6 * s,
                None,
            );
        }
    }

    unsafe fn draw_more_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let dot_r = 1.55 * s;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            for dx in [-4.5 * s, 0.0, 4.5 * s] {
                self.dc_target.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { x: cx + dx, y: cy },
                        radiusX: dot_r,
                        radiusY: dot_r,
                    },
                    brush,
                );
            }
        }
    }

    unsafe fn draw_fullscreen_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        fullscreen: bool,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let e = if fullscreen { 2.4 * s } else { 5.8 * s };
        let arm = 3.8 * s;
        let t = 1.6 * s;
        let dir = if fullscreen { -1.0f32 } else { 1.0f32 };
        let corners = [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            for (sx, sy) in corners {
                let x = cx + sx * e;
                let y = cy + sy * e;
                self.dc_target.DrawLine(
                    Vector2 { x, y },
                    Vector2 {
                        x: x - sx * dir * arm,
                        y,
                    },
                    brush,
                    t,
                    None,
                );
                self.dc_target.DrawLine(
                    Vector2 { x, y },
                    Vector2 {
                        x,
                        y: y - sy * dir * arm,
                    },
                    brush,
                    t,
                    None,
                );
            }
        }
    }

    unsafe fn draw_buffering_ring(&self, r: D2D_RECT_F, s: f32) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let ring_r = 5.5 * s;
        let dot_r = 1.3 * s;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            for i in 0..8 {
                let angle =
                    -std::f32::consts::FRAC_PI_2 + (i as f32) * (std::f32::consts::TAU / 8.0);
                let brush = if i < 2 {
                    &self.brushes.accent
                } else {
                    &self.brushes.faint
                };
                self.dc_target.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 {
                            x: cx + angle.cos() * ring_r,
                            y: cy + angle.sin() * ring_r,
                        },
                        radiusX: dot_r,
                        radiusY: dot_r,
                    },
                    brush,
                );
            }
        }
    }
}

impl Drop for D2dSurface {
    fn drop(&mut self) {
        self.release_bitmap();
        if !self.mem_dc.is_invalid() {
            // SAFETY: `mem_dc` es nuestro DC compatible y ya no tiene el DIB seleccionado.
            unsafe {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FadeDir {
    None,
    In,
    Out,
}

pub type ActionSink = Box<dyn Fn(OverlayAction)>;
pub type TimelineSampler = Box<dyn Fn() -> Option<TimelineState>>;

struct OverlayInner {
    hwnd: HWND,
    main_hwnd: HWND,
    host_hwnd: HWND,
    surface: D2dSurface,
    layout: OverlayLayout,
    state: OverlayViewState,
    timeline: TimelineState,
    client_rect: PixelRect,
    alpha: u8,
    fade_dir: FadeDir,
    fade_start: Instant,
    fade_from: u8,
    fade_timer_on: bool,
    autohide_timer_on: bool,
    leave_timer_on: bool,
    tooltip_timer_on: bool,
    timeline_timer_on: bool,
    tooltip_visible: bool,
    tracking_overlay: bool,
    hovered: Option<ControlHit>,
    hover_x: f32,
    dragging: Option<ControlHit>,
    last_vol_send: Instant,
    dirty_raster: bool,
    on_action: ActionSink,
    sampler: Option<TimelineSampler>,
    wheel_rest: i32,
    last_cut: (i32, i32, Vec<PixelRect>),
}

thread_local! {
    static OVERLAY_REGISTRY: RefCell<HashMap<isize, Rc<RefCell<OverlayInner>>>> =
        RefCell::new(HashMap::new());
    static HOST_TO_OVERLAY: RefCell<HashMap<isize, isize>> =
        RefCell::new(HashMap::new());
}

/// Notificación directa desde `win::host_wndproc` cuando el ratón se mueve sobre el vídeo o sale.
pub fn on_host_hover(host: RawHwnd, ev: HostHover) {
    let ov_raw = HOST_TO_OVERLAY.with(|map| map.borrow().get(&host).copied());
    let Some(ov_raw) = ov_raw else {
        return;
    };
    let rc = OVERLAY_REGISTRY.with(|reg| reg.borrow().get(&ov_raw).cloned());
    if let Some(rc) = rc
        && let Ok(mut inner) = rc.try_borrow_mut()
    {
        match ev {
            HostHover::Move => inner.on_video_activity(),
            HostHover::Leave => inner.on_host_leave(),
        }
    }
}

fn raw(h: HWND) -> isize {
    h.0 as isize
}

fn hwnd_from_raw(raw: RawHwnd) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

fn register_class() -> anyhow::Result<()> {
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
    let rc = OVERLAY_REGISTRY.with(|reg| reg.borrow().get(&raw(h)).cloned());
    let Some(rc) = rc else {
        // SAFETY: reenviamos al procedimiento por defecto si la ventana ya se desregistró.
        return unsafe { DefWindowProcW(h, msg, wparam, lparam) };
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            if let Ok(inner) = rc.try_borrow() {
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
            {
                let want_hand = inner.dragging.is_some()
                    || inner.hovered.is_some_and(|hit| {
                        hit != ControlHit::SeekBar || inner.timeline.hi > inner.timeline.lo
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
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_mouse_move(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_overlay_leave();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_lbutton_down(x, y);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_lbutton_up(x, y);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_dblclick(x, y);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_right_click(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = i32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16);
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_wheel(delta);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.dragging = None;
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.on_timer(wparam.0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if let Ok(mut inner) = rc.try_borrow_mut() {
                inner.stop_all_timers();
            }
            OVERLAY_REGISTRY.with(|reg| {
                reg.borrow_mut().remove(&raw(h));
            });
            // SAFETY: reenviamos `WM_NCDESTROY` tras limpiar nuestro registro.
            unsafe { DefWindowProcW(h, msg, wparam, lparam) }
        }
        // SAFETY: reenviamos mensajes no tratados al procedimiento por defecto.
        _ => unsafe { DefWindowProcW(h, msg, wparam, lparam) },
    }
}

fn format_clock(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let sec = s % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{sec:02}")
    } else {
        format!("{m:02}:{sec:02}")
    }
}

fn seek_target(tl: &TimelineState, frac: f32) -> f64 {
    let t = tl.lo + f64::from(frac.clamp(0.0, 1.0)) * (tl.hi - tl.lo);
    if tl.live {
        let min = (tl.buf_lo + CACHE_START_MARGIN_SECS).min(tl.hi);
        let max = (tl.hi - GO_LIVE_MARGIN_SECS).max(min);
        t.clamp(min, max)
    } else {
        t.clamp(tl.lo, tl.hi)
    }
}

fn format_seek_preview(tl: &TimelineState, frac: f32) -> String {
    let target = seek_target(tl, frac);
    if tl.live {
        format!("-{}", format_clock((tl.hi - target).max(0.0)))
    } else {
        format_clock(target)
    }
}

impl OverlayInner {
    fn keep_visible(&self) -> bool {
        self.state.paused || self.state.popup_open() || self.dragging.is_some()
    }

    fn kill_timer(hwnd: HWND, flag: &mut bool, id: usize) {
        if *flag {
            // SAFETY: `hwnd` es nuestra ventana viva y `id` es un temporizador registrado en ella.
            unsafe {
                let _ = KillTimer(Some(hwnd), id);
            }
            *flag = false;
        }
    }

    fn set_timer(hwnd: HWND, flag: &mut bool, id: usize, ms: u32) {
        // SAFETY: `hwnd` es nuestra ventana viva de este hilo.
        unsafe {
            SetTimer(Some(hwnd), id, ms, None);
        }
        *flag = true;
    }

    fn stop_fade_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.fade_timer_on, TIMER_FADE);
    }

    fn start_autohide_timer(&mut self) {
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

    fn stop_autohide_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.autohide_timer_on, TIMER_AUTOHIDE);
    }

    fn start_leave_timer(&mut self) {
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

    fn stop_leave_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.leave_timer_on, TIMER_LEAVE);
    }

    fn start_tooltip_timer(&mut self) {
        Self::set_timer(
            self.hwnd,
            &mut self.tooltip_timer_on,
            TIMER_TOOLTIP,
            TOOLTIP_DELAY_MS,
        );
    }

    fn stop_tooltip_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.tooltip_timer_on, TIMER_TOOLTIP);
    }

    fn start_timeline_timer(&mut self) {
        if self.state.paused && !self.timeline.live {
            self.stop_timeline_timer();
            return;
        }
        if !self.timeline_timer_on && self.alpha > 0 && self.fade_dir != FadeDir::Out {
            Self::set_timer(
                self.hwnd,
                &mut self.timeline_timer_on,
                TIMER_TIMELINE,
                TIMELINE_TICK_MS,
            );
        }
    }

    fn stop_timeline_timer(&mut self) {
        Self::kill_timer(self.hwnd, &mut self.timeline_timer_on, TIMER_TIMELINE);
    }

    fn stop_all_timers(&mut self) {
        self.stop_fade_timer();
        self.stop_autohide_timer();
        self.stop_leave_timer();
        self.stop_tooltip_timer();
        self.stop_timeline_timer();
    }

    fn is_cursor_inside_video_or_overlay(&self) -> bool {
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

    fn on_video_activity(&mut self) {
        self.stop_leave_timer();
        if self.alpha < 255 || self.fade_dir == FadeDir::Out {
            self.show_animated();
        }
        self.start_autohide_timer();
    }

    fn on_host_leave(&mut self) {
        if !self.keep_visible() && self.alpha > 0 {
            self.start_leave_timer();
        }
    }

    fn show_animated(&mut self) {
        if self.alpha == 0
            && let Some(sampler) = &self.sampler
            && let Some(tl) = sampler()
            && tl != self.timeline
        {
            self.timeline = tl;
            self.dirty_raster = true;
        }
        if self.dirty_raster {
            self.rerender_and_push_alpha(self.alpha.max(1));
        }
        // SAFETY: `self.hwnd` es una ventana hija válida; `SW_SHOWNOACTIVATE` no roba el foco.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        self.ensure_z_order();
        self.start_timeline_timer();
        if self.state.reduce_animations {
            self.stop_fade_timer();
            self.fade_dir = FadeDir::None;
            self.push_alpha(255);
        } else if self.alpha < 255 && self.fade_dir != FadeDir::In {
            self.fade_dir = FadeDir::In;
            self.fade_from = self.alpha.max(1);
            self.fade_start = Instant::now();
            if self.alpha == 0 {
                self.push_alpha(1);
            }
            Self::set_timer(self.hwnd, &mut self.fade_timer_on, TIMER_FADE, FADE_TICK_MS);
        }
    }

    fn hide_animated(&mut self) {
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

    fn finish_hide(&mut self) {
        self.fade_dir = FadeDir::None;
        self.stop_all_timers();
        self.tooltip_visible = false;
        self.hovered = None;
        self.push_alpha(0);
        // SAFETY: `self.hwnd` es nuestra ventana hija viva.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn suspend_now(&mut self) {
        if self.dragging.take().is_some() {
            // SAFETY: liberamos captura del ratón si estuviera activa.
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.tracking_overlay = false;
        if self.alpha > 0
            || self.fade_timer_on
            || self.autohide_timer_on
            || self.leave_timer_on
            || self.tooltip_timer_on
            || self.timeline_timer_on
        {
            self.finish_hide();
        }
    }

    fn on_timer(&mut self, id: usize) {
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
                if let Some(sampler) = &self.sampler
                    && let Some(tl) = sampler()
                    && tl != self.timeline
                {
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
                    }
                    self.rerender_and_push_alpha(self.alpha);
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
            _ => {}
        }
    }

    fn ensure_z_order(&self) {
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

    fn push_alpha(&mut self, alpha: u8) {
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
        // SAFETY: `self.hwnd` tiene `WS_EX_LAYERED` y `self.surface.mem_dc` contiene un DIB de
        // 32 bits BGRA premultiplicado de dimensiones exactas `sz`.
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst_pt),
                Some(&sz),
                Some(self.surface.mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn active_tooltip(&self) -> Option<(String, f32)> {
        if let Some(drag) = self.dragging {
            return match drag {
                ControlHit::SeekBar if self.timeline.hi > self.timeline.lo => {
                    let sr = self.layout.seek_rect;
                    let pad = TRACK_PAD_X * self.layout.ppp;
                    let left = sr.left + pad;
                    let right = (sr.right - pad).max(left + 1.0);
                    let px = left + (right - left) * self.timeline.pos_frac.clamp(0.0, 1.0);
                    Some((
                        format_seek_preview(&self.timeline, self.timeline.pos_frac),
                        px,
                    ))
                }
                ControlHit::VolumeSlider => {
                    self.layout.rect_of(ControlHit::VolumeSlider).map(|r| {
                        (
                            format!("Volumen {:.0} %", self.state.volume),
                            (r.left + r.right) * 0.5,
                        )
                    })
                }
                _ => None,
            };
        }
        if !self.tooltip_visible || self.state.popup_open() {
            return None;
        }
        let hit = self.hovered?;
        if hit == ControlHit::SeekBar {
            if self.timeline.hi <= self.timeline.lo {
                return None;
            }
            let sr = self.layout.seek_rect;
            let pad = TRACK_PAD_X * self.layout.ppp;
            let left = sr.left + pad;
            let right = (sr.right - pad).max(left + 1.0);
            let frac = ((self.hover_x - left) / (right - left)).clamp(0.0, 1.0);
            let px = self.hover_x.clamp(left, right);
            return Some((format_seek_preview(&self.timeline, frac), px));
        }
        let r = self.layout.rect_of(hit)?;
        let cx = (r.left + r.right) * 0.5;
        let text = match hit {
            ControlHit::PlayPause => {
                if self.state.paused {
                    "Reanudar (Espacio)".to_string()
                } else {
                    "Pausa (Espacio)".to_string()
                }
            }
            ControlHit::SkipBack => "-10 s (←)".to_string(),
            ControlHit::SkipFwd => "+10 s (→)".to_string(),
            ControlHit::Mute => {
                if self.state.muted || self.state.volume <= 0.0 {
                    "Activar sonido (M)".to_string()
                } else {
                    "Silenciar (M)".to_string()
                }
            }
            ControlHit::VolumeSlider => format!("Volumen {:.0} %", self.state.volume),
            ControlHit::LiveBadge => {
                if self.timeline.at_live {
                    "Estás al día con el directo".to_string()
                } else {
                    "Vas por detrás: pulsa para ir al directo (L)".to_string()
                }
            }
            ControlHit::QualityMenu => format!("Calidad: {}", self.state.quality_label),
            ControlHit::Speed => {
                "Velocidad: clic para cambiar, clic derecho para volver a 1×".to_string()
            }
            ControlHit::Clip => "Guardar clip local (C)".to_string(),
            ControlHit::Pip => "Ventana flotante siempre visible (P)".to_string(),
            ControlHit::Listen => {
                if self.state.listening {
                    "Volver al vídeo (A)".to_string()
                } else {
                    "Sólo audio: escuchar con el chat, gasta menos datos y CPU (A)".to_string()
                }
            }
            ControlHit::Chat => {
                if !self.state.chat_fits {
                    "La ventana es demasiado pequeña para el chat".to_string()
                } else if self.state.chat_shown {
                    "Ocultar chat (H)".to_string()
                } else {
                    "Mostrar chat (H)".to_string()
                }
            }
            ControlHit::Theater => {
                if self.state.theater {
                    "Salir del modo cine (T o Esc)".to_string()
                } else {
                    "Modo cine: sólo vídeo y chat (T)".to_string()
                }
            }
            ControlHit::MoreMenu => "Más controles".to_string(),
            ControlHit::Fullscreen => {
                if self.state.fullscreen {
                    "Salir de pantalla completa (F)".to_string()
                } else {
                    "Pantalla completa (F)".to_string()
                }
            }
            ControlHit::SeekBar => unreachable!(),
        };
        Some((text, cx))
    }

    fn rerender_and_push_alpha(&mut self, alpha: u8) {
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

    fn seek_frac_at(&self, x: f32) -> f32 {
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

    fn volume_at(&self, x: f32) -> f64 {
        let Some(vr) = self.layout.rect_of(ControlHit::VolumeSlider) else {
            return self.state.volume;
        };
        let pad = VOL_PAD_X * self.layout.ppp;
        let left = vr.left + pad;
        let right = (vr.right - pad).max(left + 1.0);
        let frac = ((x - left) / (right - left)).clamp(0.0, 1.0);
        (f64::from(frac) * 130.0).round()
    }

    fn apply_seek_preview(&mut self, frac: f32) {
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

    fn on_mouse_move(&mut self, x: f32, y: f32) {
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

    fn on_overlay_leave(&mut self) {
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

    fn on_lbutton_down(&mut self, x: f32, y: f32) {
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

    fn on_lbutton_up(&mut self, x: f32, _y: f32) {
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

    fn on_dblclick(&mut self, x: f32, y: f32) {
        if self.layout.hit_test(x, y).is_none() {
            (self.on_action)(OverlayAction::VideoDoubleClick);
        }
    }

    fn on_right_click(&mut self, x: f32, y: f32) {
        match self.layout.hit_test(x, y) {
            Some(ControlHit::Speed) => (self.on_action)(OverlayAction::ResetSpeed),
            None => (self.on_action)(OverlayAction::VideoRightClick),
            _ => {}
        }
    }

    fn on_wheel(&mut self, delta: i32) {
        let total = self.wheel_rest + delta;
        self.wheel_rest = total % 120;
        let steps = total / 120;
        if steps != 0 {
            (self.on_action)(OverlayAction::VolumeWheel(steps));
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
        main_raw: RawHwnd,
        host_raw: RawHwnd,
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
        let hwnd = match unsafe {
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
            Ok(h) => h,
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
                // SAFETY: `h` es una ventana hija recién creada de este hilo.
                unsafe {
                    SetWindowLongPtrW(h, GWL_EXSTYLE, WS_EX_LAYERED.0 as isize);
                    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                    anyhow::ensure!(
                        (ex & WS_EX_LAYERED.0) != 0,
                        "no se pudo activar WS_EX_LAYERED en la ventana de controles"
                    );
                }
                h
            }
        };

        let initial_state = OverlayViewState::default();
        let surface = D2dSurface::new(&initial_state)?;
        let layout = OverlayLayout::compute(320, 100, 1.0, &initial_state, true);
        let inner = Rc::new(RefCell::new(OverlayInner {
            hwnd,
            main_hwnd,
            host_hwnd,
            surface,
            layout,
            state: initial_state,
            timeline: TimelineState::default(),
            client_rect: PixelRect {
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
            tooltip_visible: false,
            tracking_overlay: false,
            hovered: None,
            hover_x: 0.0,
            dragging: None,
            last_vol_send: Instant::now(),
            dirty_raster: true,
            on_action,
            sampler,
            wheel_rest: 0,
            last_cut: (0, 0, Vec::new()),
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

    pub fn raw_hwnd(&self) -> RawHwnd {
        raw(self.hwnd)
    }

    pub fn bound_host(&self) -> RawHwnd {
        raw(self.host_hwnd)
    }

    pub fn is_visible(&self) -> bool {
        let inner = self.inner.borrow();
        inner.alpha > 0 || inner.fade_dir == FadeDir::In
    }

    pub fn set_timeline_sampler(&self, sampler: Option<TimelineSampler>) {
        self.inner.borrow_mut().sampler = sampler;
    }

    pub fn rebind_host(&mut self, new_host_raw: RawHwnd) {
        let old_raw = raw(self.host_hwnd);
        if old_raw == new_host_raw {
            return;
        }
        HOST_TO_OVERLAY.with(|map| {
            let mut m = map.borrow_mut();
            m.remove(&old_raw);
            if new_host_raw != 0 {
                m.insert(new_host_raw, raw(self.hwnd));
            }
        });
        self.host_hwnd = hwnd_from_raw(new_host_raw);
        let mut inner = self.inner.borrow_mut();
        inner.host_hwnd = self.host_hwnd;
        inner.ensure_z_order();
    }

    pub fn sync(
        &self,
        rect: PixelRect,
        ppp: f32,
        state: &OverlayViewState,
        timeline: Option<&TimelineState>,
    ) {
        let mut inner = self.inner.borrow_mut();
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
        }
        if pos_changed {
            inner.ensure_z_order();
        }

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
                return;
            }
        }
        if is_paused {
            inner.stop_autohide_timer();
            inner.stop_leave_timer();
            if !inner.timeline.live {
                inner.stop_timeline_timer();
            }
            if !was_paused && inner.alpha < 255 {
                inner.dirty_raster |= size_changed || state_changed || timeline_changed;
                inner.show_animated();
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

    pub fn button_rect_in_main(&self, hit: ControlHit) -> Option<PixelRect> {
        let inner = self.inner.borrow();
        let r = inner.layout.rect_of(hit)?;
        let x = inner.client_rect.x + r.left.round() as i32;
        let y = inner.client_rect.y + r.top.round() as i32;
        let w = (r.right - r.left).round().max(1.0) as i32;
        let h = (r.bottom - r.top).round().max(1.0) as i32;
        Some(PixelRect { x, y, w, h })
    }

    pub fn suspend(&self) {
        self.inner.borrow_mut().suspend_now();
    }

    pub fn update_cut(&self, overlays_in_main: &[PixelRect]) {
        let mut inner = self.inner.borrow_mut();
        if inner.alpha == 0 {
            if !inner.last_cut.2.is_empty() {
                win::cut_holes(raw(self.hwnd), 0, 0, &[]);
                inner.last_cut = (0, 0, Vec::new());
            }
            return;
        }
        let vr = inner.client_rect;
        let holes = win::holes_in(vr, overlays_in_main);
        let want = if holes.is_empty() {
            (0, 0, Vec::new())
        } else {
            (vr.w, vr.h, holes)
        };
        if inner.last_cut != want {
            win::cut_holes(raw(self.hwnd), want.0, want.1, &want.2);
            inner.last_cut = want;
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.stop_all_timers();
        }
        HOST_TO_OVERLAY.with(|map| {
            let mut m = map.borrow_mut();
            if m.get(&raw(self.host_hwnd)).copied() == Some(raw(self.hwnd)) {
                m.remove(&raw(self.host_hwnd));
            }
        });
        OVERLAY_REGISTRY.with(|reg| {
            reg.borrow_mut().remove(&raw(self.hwnd));
        });
        // SAFETY: `self.hwnd` es nuestra ventana hija viva; tras esto no se vuelve a usar.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
