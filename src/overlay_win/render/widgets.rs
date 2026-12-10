use windows::Foundation::Numerics::Vector2;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;

use super::surface::D2dSurface;
use crate::overlay_win::layout::OverlayLayout;
use crate::overlay_win::model::{ControlHit, OverlayViewState, TimelineState};
use crate::overlay_win::{TRACK_PAD_X, VOL_PAD_X};

impl D2dSurface {
    pub(super) unsafe fn draw_seek_bar(
        &self,
        layout: &OverlayLayout,
        timeline: &TimelineState,
        hovered: Option<ControlHit>,
        dragging: Option<ControlHit>,
    ) {
        let s = layout.ppp;
        let sr = layout.seek_rect;
        let fixed = timeline.is_fixed_line();
        let active = !fixed
            && (hovered == Some(ControlHit::SeekBar) || dragging == Some(ControlHit::SeekBar));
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
                if fixed {
                    &self.brushes.accent
                } else {
                    &self.brushes.track
                },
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
    pub(super) unsafe fn draw_control(
        &self,
        hit: ControlHit,
        r: D2D_RECT_F,
        s: f32,
        state: &OverlayViewState,
        timeline: &TimelineState,
        hovered: Option<ControlHit>,
        dragging: Option<ControlHit>,
    ) {
        let disabled = hit == ControlHit::Clip && !state.clip_enabled;
        let is_hover = hovered == Some(hit) && hit != ControlHit::VolumeSlider && !disabled;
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

            let fg = if disabled || (hit == ControlHit::Chat && !state.chat_fits) {
                &self.brushes.faint
            } else if is_on && !is_hover {
                &self.brushes.accent_soft
            } else {
                &self.brushes.text
            };

            match hit {
                ControlHit::PlayPause => {
                    if state.paused {
                        self.draw_play_icon(r, fg);
                    } else {
                        self.draw_pause_icon(r, s, fg);
                    }
                }
                ControlHit::SkipBack => self.draw_skip_icon(r, false, fg),
                ControlHit::SkipFwd => self.draw_skip_icon(r, true, fg),
                ControlHit::Mute => {
                    let muted = state.muted || state.volume <= 0.0;
                    self.draw_speaker_icon(r, s, muted, fg);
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
                ControlHit::Listen => self.draw_headphones_icon(r, s, fg),
                ControlHit::Chat => self.draw_chat_icon(r, s, fg),
                ControlHit::Theater => self.draw_theater_icon(r, s, fg),
                ControlHit::MoreMenu => self.draw_more_icon(r, s, fg),
                ControlHit::Fullscreen => self.draw_fullscreen_icon(r, s, state.fullscreen, fg),
                ControlHit::SeekBar => {}
            }
        }
    }

    pub(super) unsafe fn draw_volume_slider(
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

    pub(super) unsafe fn draw_tooltip(&self, layout: &OverlayLayout, text: &str, anchor_cx: f32) {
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

    pub(super) unsafe fn draw_text(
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

    pub(super) unsafe fn draw_buffering_ring(&self, r: D2D_RECT_F, s: f32) {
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
