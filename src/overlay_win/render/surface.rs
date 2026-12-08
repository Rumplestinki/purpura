use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1CreateFactory,
    ID2D1DCRenderTarget, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};

use super::brushes::{CachedBrushes, CachedFormats};
use super::icons::CachedIcons;
use crate::overlay_win::layout::OverlayLayout;
use crate::overlay_win::model::{ControlHit, OverlayViewState, TimelineState};

const D2DERR_RECREATE_TARGET: i32 = 0x8899_000Cu32 as i32;

pub(in crate::overlay_win) enum RenderError {
    Recreate(windows::core::Error),
    Other(anyhow::Error),
}

struct MemDcGuard(HDC);

impl MemDcGuard {
    fn create() -> anyhow::Result<Self> {
        // SAFETY: DC de memoria compatible con la pantalla, liberado en `Drop`.
        let dc = unsafe { CreateCompatibleDC(None) };
        anyhow::ensure!(!dc.is_invalid(), "CreateCompatibleDC falló");
        Ok(Self(dc))
    }

    fn dc(&self) -> HDC {
        self.0
    }
}

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` es un DC compatible sin DIB seleccionado (se suelta antes en `D2dSurface::drop`).
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);

impl BitmapGuard {
    fn take(mut self) -> HBITMAP {
        std::mem::take(&mut self.0)
    }
}

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` es un HBITMAP propio no seleccionado en ningún DC.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// Superficie DIB 32bpp premultiplicada + Direct2D/DirectWrite con recursos en caché.
pub(in crate::overlay_win) struct D2dSurface {
    pub(super) d2d_factory: ID2D1Factory,
    pub(super) dwrite_factory: IDWriteFactory,
    pub(super) dc_target: ID2D1DCRenderTarget,
    pub(super) brushes: CachedBrushes,
    pub(super) formats: CachedFormats,
    pub(super) icons: CachedIcons,
    mem_dc: MemDcGuard,
    pub(in crate::overlay_win) bitmap: Option<HBITMAP>,
    pub(super) old_obj: Option<HGDIOBJ>,
    pub(in crate::overlay_win) w: i32,
    pub(in crate::overlay_win) h: i32,
}

impl D2dSurface {
    pub(in crate::overlay_win) fn new(initial_state: &OverlayViewState) -> anyhow::Result<Self> {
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
        let mem_dc = MemDcGuard::create()?;
        let brushes = CachedBrushes::new(&dc_target, initial_state)?;
        let formats = CachedFormats::new(&dwrite_factory, 1.0)?;
        let icons = CachedIcons::new(&d2d_factory, 1.0)?;
        Ok(Self {
            d2d_factory,
            dwrite_factory,
            dc_target,
            brushes,
            formats,
            icons,
            mem_dc,
            bitmap: None,
            old_obj: None,
            w: 0,
            h: 0,
        })
    }

    pub(in crate::overlay_win) fn mem_dc_handle(&self) -> HDC {
        self.mem_dc.dc()
    }

    pub(super) fn ensure_size(&mut self, w: i32, h: i32) -> anyhow::Result<()> {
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
        let bmp = BitmapGuard(unsafe {
            CreateDIBSection(
                Some(self.mem_dc.dc()),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            )?
        });
        anyhow::ensure!(
            !bmp.0.is_invalid(),
            "CreateDIBSection devolvió un bitmap nulo"
        );
        // SAFETY: seleccionamos el DIB recién creado en nuestro DC y guardamos el anterior.
        let old = unsafe { SelectObject(self.mem_dc.dc(), HGDIOBJ(bmp.0.0)) };
        anyhow::ensure!(
            !old.is_invalid() && old.0 as isize != -1,
            "SelectObject falló al seleccionar el DIB"
        );
        self.bitmap = Some(bmp.take());
        self.old_obj = Some(old);
        self.w = w;
        self.h = h;
        Ok(())
    }

    pub(super) fn release_bitmap(&mut self) {
        if let Some(old) = self.old_obj.take() {
            // SAFETY: restauramos el objeto previo antes de borrar el DIB.
            unsafe {
                SelectObject(self.mem_dc.dc(), old);
            }
        }
        if let Some(bmp) = self.bitmap.take() {
            // SAFETY: `bmp` ya no está seleccionado en `self.mem_dc`.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
            }
        }
    }

    pub(super) fn ensure_scale_resources(&mut self, ppp: f32) -> anyhow::Result<()> {
        let want = (ppp.max(0.5) * 1000.0).round() as i32;
        if self.formats.ppp_milli != want {
            self.formats = CachedFormats::new(&self.dwrite_factory, ppp)?;
        }
        if self.icons.ppp_milli != want {
            self.icons = CachedIcons::new(&self.d2d_factory, ppp)?;
        }
        Ok(())
    }

    pub(super) fn measure_text(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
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
    pub(in crate::overlay_win) fn render(
        &mut self,
        layout: &OverlayLayout,
        state: &OverlayViewState,
        timeline: &TimelineState,
        hovered: Option<ControlHit>,
        dragging: Option<ControlHit>,
        tooltip: Option<(&str, f32)>,
    ) -> Result<(), RenderError> {
        self.ensure_size(layout.w, layout.h)
            .map_err(RenderError::Other)?;
        self.ensure_scale_resources(layout.ppp)
            .map_err(RenderError::Other)?;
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
            self.dc_target
                .BindDC(self.mem_dc.dc(), &rc)
                .map_err(RenderError::Recreate)?;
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

            if let Err(e) = self.dc_target.EndDraw(None, None) {
                return if e.code().0 == D2DERR_RECREATE_TARGET {
                    Err(RenderError::Recreate(e))
                } else {
                    Err(RenderError::Other(e.into()))
                };
            }
        }
        Ok(())
    }
}

impl Drop for D2dSurface {
    fn drop(&mut self) {
        // Liberamos el DIB antes de que `MemDcGuard` destruya `mem_dc`.
        self.release_bitmap();
    }
}
