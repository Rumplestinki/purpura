use windows::Foundation::Numerics::Vector2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN,
};
use windows::Win32::Graphics::Direct2D::{D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1SolidColorBrush};

use super::surface::D2dSurface;

impl D2dSurface {
    pub(super) unsafe fn draw_play_icon(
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

    pub(super) unsafe fn draw_skip_icon(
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

    pub(super) unsafe fn draw_speaker_icon(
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

    pub(super) unsafe fn draw_clip_icon(
        &self,
        r: D2D_RECT_F,
        s: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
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

    pub(super) unsafe fn draw_pip_icon(&self, r: D2D_RECT_F, s: f32, brush: &ID2D1SolidColorBrush) {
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

    pub(super) unsafe fn draw_headphones_icon(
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

    pub(super) unsafe fn draw_chat_icon(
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
                        point: Vector2 { x: cx + dx, y: cy },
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
}
