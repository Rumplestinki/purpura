use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use super::model::{ControlHit, OverlayViewState, TimelineState};
use super::{
    BOTTOM_PAD, BTN_GAP, BTN_SIZE, CACHE_START_MARGIN_SECS, GO_LIVE_MARGIN_SECS, PAD_X,
    QUALITY_ICON_BTN_W, QUALITY_LABEL_BTN_W, ROW_GAP, SEEK_H, SEP_W, SPEED_BTN_W, VOL_SLIDER_W,
};

#[derive(Debug, Default, Clone)]
pub(super) struct OverlayLayout {
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) ppp: f32,
    pub(super) grad_top: f32,
    pub(super) hit_top: f32,
    pub(super) seek_rect: D2D_RECT_F,
    pub(super) clock_rect: Option<D2D_RECT_F>,
    pub(super) buffering_rect: Option<D2D_RECT_F>,
    pub(super) separator_x: Option<f32>,
    pub(super) row_top: f32,
    pub(super) row_bottom: f32,
    pub(super) items: Vec<(ControlHit, D2D_RECT_F)>,
}

/// Ancho del ⚙ de calidad, o `None` si la barra no lo lleva (en el mosaico la calidad va en la
/// cabecera de cada recuadro).
fn quality_button_w(state: &OverlayViewState, s: f32) -> Option<f32> {
    if !state.show_quality {
        return None;
    }
    let w = if state.show_quality_label {
        QUALITY_LABEL_BTN_W
    } else {
        QUALITY_ICON_BTN_W
    };
    Some(w * s)
}

impl OverlayLayout {
    pub(super) fn compute(w: i32, h: i32, ppp: f32, state: &OverlayViewState, live: bool) -> Self {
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
        if let Some(q_w) = quality_button_w(state, s) {
            push_right(&mut rx, ControlHit::QualityMenu, q_w);
        }
        let right_edge = rx.max(pad_x);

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

    pub(super) fn hit_test(&self, px: f32, py: f32) -> Option<ControlHit> {
        for (hit, r) in self.items.iter().rev() {
            if px >= r.left && px <= r.right && py >= r.top && py <= r.bottom {
                return Some(*hit);
            }
        }
        None
    }

    pub(super) fn rect_of(&self, target: ControlHit) -> Option<D2D_RECT_F> {
        self.items
            .iter()
            .find(|(h, _)| *h == target)
            .map(|(_, r)| *r)
    }
}

pub(super) fn format_clock(secs: f64) -> String {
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

pub(super) fn seek_target(tl: &TimelineState, frac: f32) -> f64 {
    let t = tl.lo + f64::from(frac.clamp(0.0, 1.0)) * (tl.hi - tl.lo);
    if tl.live {
        let min = (tl.buf_lo + CACHE_START_MARGIN_SECS).min(tl.hi);
        let max = (tl.hi - GO_LIVE_MARGIN_SECS).max(min);
        t.clamp(min, max)
    } else {
        t.clamp(tl.lo, tl.hi)
    }
}

pub(super) fn format_seek_preview(tl: &TimelineState, frac: f32) -> String {
    let target = seek_target(tl, frac);
    if tl.live {
        format!("-{}", format_clock((tl.hi - target).max(0.0)))
    } else {
        format_clock(target)
    }
}
