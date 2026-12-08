use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_FIGURE_BEGIN, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1Factory, ID2D1GeometrySink, ID2D1PathGeometry,
    ID2D1SolidColorBrush,
};

use super::surface::D2dSurface;

fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

fn translation(tx: f32, ty: f32) -> Matrix3x2 {
    Matrix3x2 {
        m11: 1.0,
        m12: 0.0,
        m21: 0.0,
        m22: 1.0,
        m31: tx,
        m32: ty,
    }
}

fn rounded(left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        },
        radiusX: radius,
        radiusY: radius,
    }
}

unsafe fn add_polyline(
    sink: &ID2D1GeometrySink,
    pts: &[Vector2],
    begin: D2D1_FIGURE_BEGIN,
    end: D2D1_FIGURE_END,
) {
    if let Some((&first, rest)) = pts.split_first() {
        // SAFETY: `sink` está abierto y pertenece a la geometría en construcción.
        unsafe {
            sink.BeginFigure(first, begin);
            for &p in rest {
                sink.AddLine(p);
            }
            sink.EndFigure(end);
        }
    }
}

fn build_path(
    factory: &ID2D1Factory,
    fill: impl FnOnce(&ID2D1GeometrySink),
) -> anyhow::Result<ID2D1PathGeometry> {
    // SAFETY: `factory` es una factoría Direct2D válida; la geometría se cierra antes de devolverla.
    unsafe {
        let geom = factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        fill(&sink);
        sink.Close()?;
        Ok(geom)
    }
}

pub(super) struct CachedIcons {
    pub(super) ppp_milli: i32,
    play: ID2D1PathGeometry,
    skip_back: ID2D1PathGeometry,
    skip_fwd: ID2D1PathGeometry,
    speaker: ID2D1PathGeometry,
    headphones: ID2D1PathGeometry,
    chat: ID2D1PathGeometry,
}

impl CachedIcons {
    pub(super) fn new(factory: &ID2D1Factory, ppp: f32) -> anyhow::Result<Self> {
        let s = ppp.max(0.5);
        let play = {
            let dx = 5.5 * s;
            let dy = 6.5 * s;
            build_path(factory, |sink| unsafe {
                add_polyline(
                    sink,
                    &[pt(-dx * 0.7, -dy), pt(dx, 0.0), pt(-dx * 0.7, dy)],
                    D2D1_FIGURE_BEGIN_FILLED,
                    D2D1_FIGURE_END_CLOSED,
                );
            })?
        };

        let make_skip = |dir: f32| -> anyhow::Result<ID2D1PathGeometry> {
            let tw = 5.2 * s * dir;
            let th = 4.6 * s;
            build_path(factory, |sink| unsafe {
                for offset in [-3.2 * s * dir, 2.2 * s * dir] {
                    let x0 = offset - tw * 0.5;
                    let x1 = offset + tw * 0.5;
                    add_polyline(
                        sink,
                        &[pt(x0, -th), pt(x1, 0.0), pt(x0, th)],
                        D2D1_FIGURE_BEGIN_FILLED,
                        D2D1_FIGURE_END_CLOSED,
                    );
                }
            })
        };

        let speaker = build_path(factory, |sink| unsafe {
            add_polyline(
                sink,
                &[
                    pt(-5.5 * s, -2.6 * s),
                    pt(-2.4 * s, -2.6 * s),
                    pt(1.5 * s, -6.0 * s),
                    pt(1.5 * s, 6.0 * s),
                    pt(-2.4 * s, 2.6 * s),
                    pt(-5.5 * s, 2.6 * s),
                ],
                D2D1_FIGURE_BEGIN_FILLED,
                D2D1_FIGURE_END_CLOSED,
            );
        })?;

        let headphones = build_path(factory, |sink| unsafe {
            add_polyline(
                sink,
                &[
                    pt(-5.5 * s, 0.5 * s),
                    pt(-5.5 * s, -3.2 * s),
                    pt(-2.6 * s, -5.6 * s),
                    pt(2.6 * s, -5.6 * s),
                    pt(5.5 * s, -3.2 * s),
                    pt(5.5 * s, 0.5 * s),
                ],
                D2D1_FIGURE_BEGIN_HOLLOW,
                D2D1_FIGURE_END_OPEN,
            );
        })?;

        let chat = build_path(factory, |sink| unsafe {
            add_polyline(
                sink,
                &[
                    pt(-6.5 * s, -4.8 * s),
                    pt(6.5 * s, -4.8 * s),
                    pt(6.5 * s, 3.4 * s),
                    pt(0.8 * s, 3.4 * s),
                    pt(-3.2 * s, 6.4 * s),
                    pt(-3.2 * s, 3.4 * s),
                    pt(-6.5 * s, 3.4 * s),
                ],
                D2D1_FIGURE_BEGIN_FILLED,
                D2D1_FIGURE_END_CLOSED,
            );
        })?;

        Ok(Self {
            ppp_milli: (s * 1000.0).round() as i32,
            play,
            skip_back: make_skip(-1.0)?,
            skip_fwd: make_skip(1.0)?,
            speaker,
            headphones,
            chat,
        })
    }
}

impl D2dSurface {
    unsafe fn with_translation(&self, tx: f32, ty: f32, draw: impl FnOnce()) {
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.SetTransform(&translation(tx, ty));
        }
        draw();
        // SAFETY: restauramos la transformación identidad tras dibujar el icono.
        unsafe {
            self.dc_target.SetTransform(&Matrix3x2::identity());
        }
    }

    pub(super) unsafe fn draw_play_icon(&self, r: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: geometría cacheada en `self.icons` dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.with_translation(cx, cy, || {
                self.dc_target.FillGeometry(&self.icons.play, brush, None);
            });
        }
    }

    pub(super) unsafe fn draw_pause_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let w = 3.2 * s;
        let h = 6.2 * s;
        let gap = 2.2 * s;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.FillRoundedRectangle(
                &rounded(cx - gap - w, cy - h, cx - gap, cy + h, 1.0 * s),
                brush,
            );
            self.dc_target.FillRoundedRectangle(
                &rounded(cx + gap, cy - h, cx + gap + w, cy + h, 1.0 * s),
                brush,
            );
        }
    }

    pub(super) unsafe fn draw_skip_icon(
        &self,
        r: D2D_RECT_F,
        forward: bool,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let geom = if forward {
            &self.icons.skip_fwd
        } else {
            &self.icons.skip_back
        };
        // SAFETY: geometría cacheada en `self.icons` dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.with_translation(cx, cy, || {
                self.dc_target.FillGeometry(geom, brush, None);
            });
        }
    }

    pub(super) unsafe fn draw_speaker_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        muted: bool,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5 - 1.5 * s;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.with_translation(cx, cy, || {
                self.dc_target
                    .FillGeometry(&self.icons.speaker, brush, None);
            });

            let stroke = 1.6 * s;
            if muted {
                let x0 = cx + 3.8 * s;
                let x1 = cx + 8.2 * s;
                self.dc_target.DrawLine(
                    pt(x0, cy - 2.4 * s),
                    pt(x1, cy + 2.4 * s),
                    brush,
                    stroke,
                    None,
                );
                self.dc_target.DrawLine(
                    pt(x0, cy + 2.4 * s),
                    pt(x1, cy - 2.4 * s),
                    brush,
                    stroke,
                    None,
                );
            } else {
                for (dx, dy) in [(4.0 * s, 2.8 * s), (6.6 * s, 5.0 * s)] {
                    self.dc_target.DrawLine(
                        pt(cx + dx - 0.6 * s, cy - dy),
                        pt(cx + dx + 0.7 * s, cy),
                        brush,
                        stroke,
                        None,
                    );
                    self.dc_target.DrawLine(
                        pt(cx + dx + 0.7 * s, cy),
                        pt(cx + dx - 0.6 * s, cy + dy),
                        brush,
                        stroke,
                        None,
                    );
                }
            }
        }
    }

    pub(super) unsafe fn draw_clip_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let box_r = rounded(
            cx - 6.5 * s,
            cy - 5.0 * s,
            cx + 6.5 * s,
            cy + 5.5 * s,
            1.5 * s,
        );
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target
                .DrawRoundedRectangle(&box_r, brush, 1.5 * s, None);
            self.dc_target.DrawLine(
                pt(cx - 6.5 * s, cy - 1.4 * s),
                pt(cx + 6.5 * s, cy - 1.4 * s),
                brush,
                1.3 * s,
                None,
            );
            for dx in [-3.2 * s, 0.4 * s, 3.6 * s] {
                self.dc_target.DrawLine(
                    pt(cx + dx, cy - 5.0 * s),
                    pt(cx + dx - 1.6 * s, cy - 1.4 * s),
                    brush,
                    1.3 * s,
                    None,
                );
            }
        }
    }

    pub(super) unsafe fn draw_pip_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.DrawRoundedRectangle(
                &rounded(
                    cx - 7.0 * s,
                    cy - 5.2 * s,
                    cx + 7.0 * s,
                    cy + 5.2 * s,
                    1.5 * s,
                ),
                brush,
                1.5 * s,
                None,
            );
            self.dc_target.FillRoundedRectangle(
                &rounded(cx + 0.5 * s, cy, cx + 5.2 * s, cy + 3.6 * s, 0.8 * s),
                brush,
            );
        }
    }

    pub(super) unsafe fn draw_headphones_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.with_translation(cx, cy, || {
                self.dc_target
                    .DrawGeometry(&self.icons.headphones, brush, 1.6 * s, None);
            });

            for sign in [-1.0f32, 1.0f32] {
                let x = cx + sign * 5.2 * s;
                self.dc_target.FillRoundedRectangle(
                    &rounded(
                        x - 1.6 * s,
                        cy - 0.5 * s,
                        x + 1.6 * s,
                        cy + 5.2 * s,
                        1.2 * s,
                    ),
                    brush,
                );
            }
        }
    }

    pub(super) unsafe fn draw_chat_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5 - 0.5 * s;
        // SAFETY: geometría cacheada en `self.icons` dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.with_translation(cx, cy, || {
                self.dc_target
                    .DrawGeometry(&self.icons.chat, brush, 1.5 * s, None);
            });
        }
    }

    pub(super) unsafe fn draw_theater_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            self.dc_target.DrawRoundedRectangle(
                &rounded(
                    cx - 7.5 * s,
                    cy - 4.6 * s,
                    cx + 7.5 * s,
                    cy + 4.6 * s,
                    1.6 * s,
                ),
                brush,
                1.6 * s,
                None,
            );
        }
    }

    pub(super) unsafe fn draw_more_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let dot_r = 1.55 * s;
        // SAFETY: `dc_target` está dentro de `BeginDraw`/`EndDraw`.
        unsafe {
            for dx in [-4.5 * s, 0.0, 4.5 * s] {
                self.dc_target.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx + dx, cy),
                        radiusX: dot_r,
                        radiusY: dot_r,
                    },
                    brush,
                );
            }
        }
    }

    pub(super) unsafe fn draw_fullscreen_icon(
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
                self.dc_target
                    .DrawLine(pt(x, y), pt(x - sx * dir * arm, y), brush, t, None);
                self.dc_target
                    .DrawLine(pt(x, y), pt(x, y - sy * dir * arm), brush, t, None);
            }
        }
    }
}
