use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D1_GRADIENT_STOP};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BRUSH_PROPERTIES, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, ID2D1DCRenderTarget, ID2D1GradientStopCollection,
    ID2D1LinearGradientBrush, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, IDWriteFactory, IDWriteTextFormat,
};
use windows::core::{PCWSTR, w};

use super::{color_f, mix_rgb};
use crate::overlay_win::model::OverlayViewState;

pub(super) struct CachedBrushes {
    pub(super) track: ID2D1SolidColorBrush,
    pub(super) buf: ID2D1SolidColorBrush,
    pub(super) accent: ID2D1SolidColorBrush,
    pub(super) accent_soft: ID2D1SolidColorBrush,
    pub(super) accent_bg: ID2D1SolidColorBrush,
    pub(super) white: ID2D1SolidColorBrush,
    pub(super) text: ID2D1SolidColorBrush,
    pub(super) dim: ID2D1SolidColorBrush,
    pub(super) faint: ID2D1SolidColorBrush,
    pub(super) hover: ID2D1SolidColorBrush,
    pub(super) live: ID2D1SolidColorBrush,
    pub(super) warn: ID2D1SolidColorBrush,
    pub(super) sep: ID2D1SolidColorBrush,
    pub(super) tooltip_bg: ID2D1SolidColorBrush,
    pub(super) tooltip_border: ID2D1SolidColorBrush,
    pub(super) grad_brush: ID2D1LinearGradientBrush,
    pub(super) _grad_stops: ID2D1GradientStopCollection,
    pub(super) accent_rgb: [u8; 3],
    pub(super) surface_rgb: [u8; 3],
    pub(super) border_rgb: [u8; 3],
}

impl CachedBrushes {
    pub(super) fn new(dc: &ID2D1DCRenderTarget, state: &OverlayViewState) -> anyhow::Result<Self> {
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

    pub(super) fn sync_theme(&mut self, state: &OverlayViewState) {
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

pub(super) struct CachedFormats {
    pub(super) ppp_milli: i32,
    pub(super) btn: IDWriteTextFormat,
    pub(super) clock: IDWriteTextFormat,
    pub(super) tip: IDWriteTextFormat,
}

impl CachedFormats {
    pub(super) fn new(dw: &IDWriteFactory, ppp: f32) -> anyhow::Result<Self> {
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
