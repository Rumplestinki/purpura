//! Puente entre `App` (`Tile`, `Props`, `ControlSet`) y la capa nativa `overlay_win`.
//!
//! Traduce el estado del reproductor enfocado sólo cuando cambia, calcula el rectángulo
//! físico desde `host_px`, ancla los menús «⚙» y «⋯» en `egui` al botón de la capa y
//! despacha las acciones recibidas desde Win32.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use eframe::egui;

use super::controls::{self, Timeline};
use super::controls_overflow::{self, OverflowPick, OverflowState};
use super::layout::{self, Control, ControlSet, Controls};
use super::quality_menu::{self, MenuPlace, QualityMenu, QualityMenuAction, seen_quality_label};
use super::tile::{Props, Source};
use super::{App, Event, Page, modes, style, widgets};
use crate::overlay_win::{
    ControlHit, OVERLAY_LOGICAL_H, OverlayAction, OverlayViewState, OverlayWindow, TimelineSampler,
    TimelineState,
};
use crate::win::{PixelRect, RawHwnd, VideoMouse};

#[derive(Default)]
struct VideoOverlayController {
    win: Option<OverlayWindow>,
    last_tile_id: u64,
    last_props: Option<Arc<Mutex<Props>>>,
    last_live_cfg: Option<(bool, Option<u32>)>,
    last_rect: Option<PixelRect>,
    last_ppp_milli: i32,
    last_state: Option<OverlayViewState>,
    active: bool,
    drawn_this_frame: bool,
    failed: bool,
}

impl VideoOverlayController {
    fn suspend(&mut self) {
        if self.active
            && let Some(w) = &self.win
        {
            w.suspend();
        }
        if self.win.as_ref().is_some_and(OverlayWindow::is_failed) {
            self.failed = true;
            self.win = None;
        }
        self.active = false;
        self.drawn_this_frame = false;
    }

    fn mark_failed(&mut self) {
        self.failed = true;
        self.active = false;
        self.drawn_this_frame = false;
        self.win = None;
    }
}

thread_local! {
    static CONTROLLERS: RefCell<HashMap<RawHwnd, VideoOverlayController>> =
        RefCell::new(HashMap::new());
}

fn with_controller<R>(main_hwnd: RawHwnd, f: impl FnOnce(&mut VideoOverlayController) -> R) -> R {
    CONTROLLERS.with(|map| {
        let mut m = map.borrow_mut();
        let ctrl = m.entry(main_hwnd).or_default();
        f(ctrl)
    })
}

fn timeline_to_state(tl: Timeline) -> TimelineState {
    let badge_or_clock = if tl.live {
        if tl.at_live {
            "● EN DIRECTO".into()
        } else {
            format!("-{}", widgets::clock((tl.hi - tl.pos).max(0.0)))
        }
    } else if tl.hi > 0.0 {
        format!("{} / {}", widgets::clock(tl.pos), widgets::clock(tl.hi))
    } else {
        String::new()
    };
    TimelineState {
        live: tl.live,
        at_live: tl.at_live,
        lo: tl.lo,
        hi: tl.hi,
        buf_lo: tl.buf_lo,
        pos: tl.pos,
        buf_start_frac: tl.buf_start_frac,
        pos_frac: tl.pos_frac,
        badge_or_clock,
    }
}

fn make_sampler(
    props: Arc<Mutex<Props>>,
    live: bool,
    rewind_minutes: Option<u32>,
) -> TimelineSampler {
    Box::new(move || {
        let p = props.lock().ok()?.clone();
        Some(timeline_to_state(controls::compute_timeline(
            &p,
            live,
            rewind_minutes,
        )))
    })
}

/// Dónde están, en puntos de egui, los botones ⚙ y «⋯» de la capa.
#[derive(Debug, Clone, Copy)]
struct OverlayAnchors {
    quality: egui::Rect,
    more: egui::Rect,
}

fn px_to_egui_rect(r: PixelRect, ppp: f32) -> egui::Rect {
    let inv = 1.0 / ppp.max(0.5);
    egui::Rect::from_min_size(
        egui::pos2(r.x as f32 * inv, r.y as f32 * inv),
        egui::vec2(r.w as f32 * inv, r.h as f32 * inv),
    )
}

impl App {
    fn is_overlay_failed(&self, main_hwnd: RawHwnd) -> bool {
        CONTROLLERS.with(|map| {
            map.borrow()
                .get(&main_hwnd)
                .is_some_and(|c| c.failed || c.win.as_ref().is_some_and(OverlayWindow::is_failed))
        })
    }

    /// ¿Debe sustituirse la barra fija de `egui` por la capa superpuesta sobre el vídeo?
    pub(super) fn overlay_controls_active(&self, focused: usize) -> bool {
        let Some(main_hwnd) = self.main_hwnd else {
            return false;
        };
        !self.is_overlay_failed(main_hwnd)
            && !self.hidden
            && self.pip.is_none()
            && (self.page == Page::Watch || self.fullscreen)
            && !self.listening()
            && self.tiles.get(focused).is_some_and(Self::shows_video)
    }

    pub(super) fn begin_video_overlay_frame(&self) {
        let Some(main_hwnd) = self.main_hwnd else {
            return;
        };
        CONTROLLERS.with(|map| {
            if let Some(ctrl) = map.borrow_mut().get_mut(&main_hwnd) {
                ctrl.drawn_this_frame = false;
            }
        });
    }

    pub(super) fn suspend_video_overlay(&self) {
        let Some(main_hwnd) = self.main_hwnd else {
            return;
        };
        CONTROLLERS.with(|map| {
            if let Some(ctrl) = map.borrow_mut().get_mut(&main_hwnd) {
                ctrl.suspend();
            }
        });
    }

    pub(super) fn destroy_video_overlay(&self) {
        let Some(main_hwnd) = self.main_hwnd else {
            return;
        };
        CONTROLLERS.with(|map| {
            map.borrow_mut().remove(&main_hwnd);
        });
    }

    pub(super) fn overlay_hwnd_for_host(&self, host: RawHwnd) -> Option<RawHwnd> {
        let main_hwnd = self.main_hwnd?;
        CONTROLLERS.with(|map| {
            map.borrow()
                .get(&main_hwnd)
                .and_then(|c| c.win.as_ref())
                .filter(|w| w.bound_host() == host)
                .map(OverlayWindow::raw_hwnd)
        })
    }

    pub(super) fn rebind_overlay_host(&self, old_host: RawHwnd, new_host: RawHwnd) {
        let Some(main_hwnd) = self.main_hwnd else {
            return;
        };
        CONTROLLERS.with(|map| {
            if let Some(ctrl) = map.borrow_mut().get_mut(&main_hwnd)
                && let Some(w) = &mut ctrl.win
                && w.bound_host() == old_host
            {
                w.rebind_host(new_host);
            }
        });
    }

    pub(super) fn update_video_overlay_cut(&self, ctx: &egui::Context, overlays: &[PixelRect]) {
        let Some(main_hwnd) = self.main_hwnd else {
            return;
        };
        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        CONTROLLERS.with(|map| {
            let mut m = map.borrow_mut();
            let Some(ctrl) = m.get_mut(&main_hwnd) else {
                return;
            };
            if !ctrl.drawn_this_frame || self.hidden || minimized {
                ctrl.suspend();
                return;
            }
            if let Some(w) = &ctrl.win {
                w.update_cut(overlays);
            }
        });
    }

    /// Sincroniza la capa de controles con el recuadro enfocado y dibuja los menús «⚙» y «⋯»
    /// en `egui` cuando estén abiertos.
    pub(super) fn sync_video_overlay(&mut self, ctx: &egui::Context, focused: usize) {
        let Some(main_hwnd) = self.main_hwnd else {
            return;
        };
        let Some(t) = self.tiles.get(focused) else {
            self.suspend_video_overlay();
            return;
        };
        let Some(host_px) = t.last_rect else {
            self.suspend_video_overlay();
            return;
        };

        let ppp = ctx.pixels_per_point().max(0.5);
        // El rectángulo físico sale directo del borde inferior de `host_px` sin redondeos aparte.
        let ov_h_px = ((OVERLAY_LOGICAL_H * ppp).round() as i32)
            .min(host_px.h)
            .max(1);
        let ov_px = PixelRect {
            x: host_px.x,
            y: host_px.y + host_px.h - ov_h_px,
            w: host_px.w.max(1),
            h: ov_h_px,
        };

        let tile_id = t.id;
        let host = t.host;
        let props_arc = Arc::clone(&t.props);
        let props = t.props();
        let live = matches!(t.source, Some(Source::Live { .. }));
        let speed =
            matches!(t.source, Some(Source::Vod { .. } | Source::Clip { .. })).then_some(t.speed);
        let listening = t.quality == modes::AUDIO_ONLY;
        let qlabel = seen_quality_label(&t.quality, &t.qualities);
        let rewind_minutes = self.cfg.rewind_window();

        let chat_button = !self.fullscreen && self.focused_chat_login().is_some();
        let chat_shown = !self.cfg.chat_hidden;
        let chat_fits =
            listening || self.layout.chat != layout::ChatPlace::Hidden || self.cfg.chat_hidden;
        let theater_button = !self.fullscreen && self.page == Page::Watch;
        let theater_on = self.theater_active();
        let listen_button = self.can_listen(focused);

        let present = layout::Controls::default()
            .with(Control::Theater, theater_button)
            .with(Control::Chat, chat_button)
            .with(Control::Listen, listen_button)
            .with(Control::Pip, true)
            .with(Control::Speed, speed.is_some())
            .with(Control::Clip, live)
            .with(Control::Volume, true)
            .with(Control::Skip, !live || rewind_minutes.is_some());
        let logical_w = (ov_px.w as f32 / ppp).max(1.0);
        let set = ControlSet::for_width(logical_w, present, true, !self.quality_in_tile_header());

        if !set.more() && controls_overflow::is_open(ctx, focused) {
            egui::Popup::close_id(ctx, controls_overflow::popup_id(focused));
        }

        let (quality_open, more_open) = self.overlay_menus_open(ctx, focused, set.more());
        let palette = style::palette();
        let state = OverlayViewState {
            paused: props.pause,
            muted: props.mute,
            volume: props.volume,
            buffering: props.buffering,
            has_speed: speed.is_some(),
            speed_on: speed.is_some_and(|s| s != 1.0),
            speed_label: speed.map(controls::speed_label).unwrap_or_default(),
            quality_label: qlabel,
            show_quality: !self.quality_in_tile_header(),
            show_quality_label: set.quality_label,
            show_skip: set.bar.has(Control::Skip),
            show_volume: set.bar.has(Control::Volume),
            show_clip: set.bar.has(Control::Clip),
            clip_enabled: rewind_minutes.is_some(),
            show_speed: set.bar.has(Control::Speed),
            show_pip: set.bar.has(Control::Pip),
            show_listen: set.bar.has(Control::Listen),
            show_chat: set.bar.has(Control::Chat),
            show_theater: set.bar.has(Control::Theater),
            show_more: set.more(),
            listening,
            chat_shown,
            chat_fits,
            theater: theater_on,
            fullscreen: self.fullscreen,
            quality_menu_open: quality_open,
            more_menu_open: more_open,
            reduce_animations: !(self.cfg.animations && self.system_animations),
            accent_rgb: [palette.accent.r(), palette.accent.g(), palette.accent.b()],
            surface_rgb: [
                palette.surface.r(),
                palette.surface.g(),
                palette.surface.b(),
            ],
            border_rgb: [
                palette.border_hi.r(),
                palette.border_hi.g(),
                palette.border_hi.b(),
            ],
        };

        let bridge = self.bridge.clone();
        let anchors = with_controller(main_hwnd, |ctrl| {
            if ctrl.failed {
                return None;
            }
            if ctrl.win.is_none() {
                let sampler = make_sampler(Arc::clone(&props_arc), live, rewind_minutes);
                match OverlayWindow::create(
                    main_hwnd,
                    host,
                    Box::new(move |act| bridge.send(Event::Overlay(act))),
                    Some(sampler),
                ) {
                    Ok(ov) => {
                        ctrl.win = Some(ov);
                        ctrl.last_tile_id = tile_id;
                        ctrl.last_props = Some(Arc::clone(&props_arc));
                        ctrl.last_live_cfg = Some((live, rewind_minutes));
                    }
                    Err(e) => {
                        log::warn!(
                            "no se pudo crear la capa de controles sobre el vídeo (se usará la barra integrada): {e:#}"
                        );
                        ctrl.mark_failed();
                        ctx.request_repaint();
                        return None;
                    }
                }
            }

            let ov = ctrl.win.as_mut()?;
            if ov.is_failed() {
                ctrl.mark_failed();
                ctx.request_repaint();
                return None;
            }
            if ov.bound_host() != host {
                ov.rebind_host(host);
            }
            let tile_changed = ctrl.last_tile_id != tile_id;
            let props_changed = ctrl
                .last_props
                .as_ref()
                .is_none_or(|prev| !Arc::ptr_eq(prev, &props_arc));
            let live_cfg_changed = ctrl.last_live_cfg != Some((live, rewind_minutes));
            if tile_changed || props_changed || live_cfg_changed {
                ov.set_timeline_sampler(Some(make_sampler(
                    Arc::clone(&props_arc),
                    live,
                    rewind_minutes,
                )));
                ctrl.last_tile_id = tile_id;
                ctrl.last_props = Some(props_arc);
                ctrl.last_live_cfg = Some((live, rewind_minutes));
            }

            let ppp_milli = (ppp * 1000.0).round() as i32;
            let rect_changed = ctrl.last_rect != Some(ov_px) || ctrl.last_ppp_milli != ppp_milli;
            let state_changed = ctrl.last_state.as_ref() != Some(&state);

            // Sólo empujamos cambios cuando varía el rectángulo, el estado o al entrar en foco;
            // mientras está visible, la propia capa refresca la línea de tiempo a ~3 Hz sin egui.
            let need_timeline = tile_changed
                || props_changed
                || live_cfg_changed
                || !ctrl.active
                || ov.is_suspended();
            if rect_changed || state_changed || need_timeline {
                let timeline_now = (need_timeline || ov.is_visible()).then(|| {
                    timeline_to_state(controls::compute_timeline(&props, live, rewind_minutes))
                });
                ov.sync(ov_px, ppp, &state, timeline_now.as_ref());
                if ov.is_failed() {
                    ctrl.mark_failed();
                    ctx.request_repaint();
                    return None;
                }
                ctrl.last_rect = Some(ov_px);
                ctrl.last_ppp_milli = ppp_milli;
                ctrl.last_state = Some(state);
            }
            ctrl.active = true;
            ctrl.drawn_this_frame = true;

            Some((
                ov.button_rect_in_main(ControlHit::QualityMenu),
                ov.button_rect_in_main(ControlHit::MoreMenu),
            ))
        });

        let Some((q_btn_px, m_btn_px)) = anchors else {
            return;
        };

        let fallback_px = PixelRect {
            x: (ov_px.x + ov_px.w - (40.0 * ppp).round() as i32).max(ov_px.x),
            y: (ov_px.y + ov_px.h - (36.0 * ppp).round() as i32).max(ov_px.y),
            w: (30.0 * ppp).round().max(1.0) as i32,
            h: (30.0 * ppp).round().max(1.0) as i32,
        };
        let anchors = OverlayAnchors {
            quality: px_to_egui_rect(q_btn_px.unwrap_or(fallback_px), ppp),
            more: px_to_egui_rect(m_btn_px.unwrap_or(fallback_px), ppp),
        };
        let overflow_state = OverflowState {
            theater_on,
            chat_shown,
            chat_fits,
            listening,
            speed,
            volume: props.volume,
            clip_enabled: rewind_minutes.is_some(),
        };
        let more = more_open.then_some((set.overflow, overflow_state));
        self.draw_overlay_menus(ctx, focused, anchors, quality_open, more);
    }

    /// Qué menús de la capa están abiertos: ⚙ (salvo en el mosaico, donde la calidad va en
    /// la cabecera del recuadro y su menú es otro) y «⋯» (si hay controles que no caben).
    fn overlay_menus_open(&self, ctx: &egui::Context, focused: usize, more: bool) -> (bool, bool) {
        let quality = !self.quality_in_tile_header() && quality_menu::is_open(ctx, focused);
        (quality, more && controls_overflow::is_open(ctx, focused))
    }

    /// Dibuja en egui, junto a sus botones de la capa, los menús ⚙ y «⋯» que la capa abre con
    /// `Popup::open_id`, y aplica lo elegido en ellos.
    fn draw_overlay_menus(
        &mut self,
        ctx: &egui::Context,
        focused: usize,
        anchors: OverlayAnchors,
        quality_open: bool,
        more: Option<(Controls, OverflowState)>,
    ) {
        if quality_open {
            self.draw_overlay_quality_menu(ctx, focused, anchors.quality);
        }
        if let Some((controls, state)) = more
            && let Some(pick) =
                controls_overflow::draw_at_rect(ctx, anchors.more, focused, controls, &state)
        {
            self.apply_overflow_pick(focused, pick);
        }
    }

    fn draw_overlay_quality_menu(&mut self, ctx: &egui::Context, idx: usize, anchor: egui::Rect) {
        let Some(t) = self.tiles.get(idx) else {
            return;
        };
        let (qualities, current) = (t.qualities.clone(), t.quality.clone());
        let manual = t.manual_quality.clone();
        let menu = QualityMenu {
            tile_idx: idx,
            qualities: &qualities,
            current: &current,
            manual: manual.as_deref(),
            is_live: matches!(t.source, Some(Source::Live { .. })),
            place: MenuPlace::Bar,
            others: None,
        };
        match quality_menu::draw_at_rect(ctx, anchor, menu).action {
            Some(QualityMenuAction::Auto) => self.set_auto_quality(idx),
            Some(QualityMenuAction::Set(q)) => controls::apply_primary_quality(self, idx, &q),
            Some(QualityMenuAction::SetOthers(q)) => self.set_secondary_quality(q),
            None => {}
        }
    }

    fn apply_overflow_pick(&mut self, idx: usize, pick: OverflowPick) {
        let ctx = self.bridge.ctx.clone();
        match pick {
            OverflowPick::Press(Control::Theater) => self.toggle_theater(),
            OverflowPick::Press(Control::Chat) => self.toggle_chat(),
            OverflowPick::Press(Control::Listen) => self.toggle_listen(idx),
            OverflowPick::Press(Control::Pip) => self.toggle_pip(&ctx),
            OverflowPick::Press(Control::Clip) => self.save_clip(idx, None),
            OverflowPick::Press(_) => {}
            OverflowPick::Skip(secs) => self.seek_relative(idx, secs),
            OverflowPick::Volume(vol) => self.set_volume(idx, vol),
            OverflowPick::Speed(speed) => self.set_speed(idx, speed),
        }
    }

    pub(super) fn handle_overlay_action(&mut self, action: OverlayAction) {
        let ctx = self.bridge.ctx.clone();
        let idx = self.focused.min(self.tiles.len().saturating_sub(1));
        match action {
            OverlayAction::ToggleQualityMenu => {
                let id = quality_menu::popup_id(idx);
                let open = egui::Popup::is_id_open(&ctx, id);
                egui::Popup::close_all(&ctx);
                if !open {
                    egui::Popup::open_id(&ctx, id);
                }
            }
            OverlayAction::ToggleMoreMenu => {
                let id = controls_overflow::popup_id(idx);
                let open = egui::Popup::is_id_open(&ctx, id);
                egui::Popup::close_all(&ctx);
                if !open {
                    egui::Popup::open_id(&ctx, id);
                }
            }
            OverlayAction::VideoClick => {
                self.video_gesture(idx, VideoMouse::Click, &ctx);
            }
            OverlayAction::VideoDoubleClick => {
                self.video_gesture(idx, VideoMouse::DoubleClick, &ctx);
            }
            OverlayAction::VideoRightClick => {
                self.video_gesture(idx, VideoMouse::RightClick, &ctx);
            }
            OverlayAction::VolumeWheel(steps) => {
                self.video_gesture(idx, VideoMouse::Wheel(steps), &ctx);
            }
            OverlayAction::SetVolume(vol) => {
                self.set_volume(idx, vol);
            }
            OverlayAction::Unavailable => {
                if let Some(main_hwnd) = self.main_hwnd {
                    with_controller(main_hwnd, |ctrl| {
                        ctrl.suspend();
                        ctrl.mark_failed();
                    });
                }
                ctx.request_repaint();
            }
            other => {
                egui::Popup::close_all(&ctx);
                match other {
                    OverlayAction::TogglePlay => self.player_key(Some(idx), "space", &ctx),
                    OverlayAction::SeekAbsolute(target) => self.seek_absolute(idx, target),
                    OverlayAction::GoLive => self.go_live(idx),
                    OverlayAction::Skip(secs) => self.seek_relative(idx, secs),
                    OverlayAction::ToggleMute => self.player_key(Some(idx), "m", &ctx),
                    OverlayAction::NextSpeed => {
                        if let Some(t) = self.tiles.get(idx) {
                            let next = controls::next_speed(t.speed);
                            self.set_speed(idx, next);
                        }
                    }
                    OverlayAction::ResetSpeed => self.set_speed(idx, 1.0),
                    OverlayAction::SaveClip => self.save_clip(idx, None),
                    OverlayAction::TogglePip => self.toggle_pip(&ctx),
                    OverlayAction::ToggleListen => self.toggle_listen(idx),
                    OverlayAction::ToggleChat => self.toggle_chat(),
                    OverlayAction::ToggleTheater => self.toggle_theater(),
                    OverlayAction::ToggleFullscreen => self.toggle_fullscreen(&ctx),
                    OverlayAction::ToggleQualityMenu
                    | OverlayAction::ToggleMoreMenu
                    | OverlayAction::VideoClick
                    | OverlayAction::VideoDoubleClick
                    | OverlayAction::VideoRightClick
                    | OverlayAction::VolumeWheel(_)
                    | OverlayAction::SetVolume(_)
                    | OverlayAction::Unavailable => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::chat_pause::test_support::test_app;
    use crate::app::tile::tests::new_for_test as test_live_tile;

    /// Botones ⚙ y «⋯» de la capa donde los pone a 1600×900 (área cliente 1584×861).
    fn anchors_1600() -> OverlayAnchors {
        OverlayAnchors {
            quality: egui::Rect::from_min_size(egui::pos2(938.0, 769.0), egui::vec2(96.0, 28.0)),
            more: egui::Rect::from_min_size(egui::pos2(1290.0, 769.0), egui::vec2(32.0, 28.0)),
        }
    }

    fn overflow_state() -> OverflowState {
        OverflowState {
            theater_on: false,
            chat_shown: true,
            chat_fits: true,
            listening: false,
            speed: None,
            volume: 100.0,
            clip_enabled: true,
        }
    }

    /// Un fotograma de lo que `sync_video_overlay` dibuja en egui para la capa: los menús ⚙ y
    /// «⋯» abiertos, junto a sus botones.
    fn overlay_frame(app: &mut App, time: f64, events: Vec<egui::Event>) {
        let ctx = app.bridge.ctx.clone();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1584.0, 861.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        let overflow = Controls::default()
            .with(Control::Theater, true)
            .with(Control::Pip, true);
        let mut out = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            let (quality_open, more_open) = app.overlay_menus_open(&ctx, 0, true);
            let more = more_open.then_some((overflow, overflow_state()));
            app.draw_overlay_menus(&ctx, 0, anchors_1600(), quality_open, more);
        });
        out.textures_delta.clear();
    }

    fn click(pos: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![egui::Event::PointerMoved(pos), button(true), button(false)]
    }

    /// Fallo del ⚙ de la barra del reproductor: el menú se abría y se cerraba en el fotograma
    /// siguiente porque egui lo daba por abandonado. Lo mismo con «⋯».
    #[test]
    fn overlay_menus_stay_open_after_the_click_on_the_overlay_until_a_click_outside() {
        for (action, id) in [
            (OverlayAction::ToggleQualityMenu, quality_menu::popup_id(0)),
            (
                OverlayAction::ToggleMoreMenu,
                controls_overflow::popup_id(0),
            ),
        ] {
            let mut app = test_app();
            app.tiles.push(test_live_tile(1, "ibai"));
            overlay_frame(&mut app, 0.0, vec![]);

            // El clic en el botón de la capa llega como acción de la capa.
            app.handle_overlay_action(action.clone());
            for step in 1..=10 {
                overlay_frame(&mut app, f64::from(step) * 0.05, vec![]);
                assert!(
                    egui::Popup::is_id_open(&app.bridge.ctx, id),
                    "{action:?}: el menú se cerró solo en el fotograma {step}"
                );
            }

            // Un clic fuera (sobre el chat) lo cierra.
            overlay_frame(&mut app, 1.0, click(egui::pos2(1450.0, 300.0)));
            overlay_frame(&mut app, 1.05, vec![]);
            assert!(
                !egui::Popup::is_id_open(&app.bridge.ctx, id),
                "{action:?}: un clic fuera debe cerrarlo"
            );
        }
    }

    #[test]
    fn overlay_has_no_quality_button_in_the_mosaic() {
        let mut app = test_app();
        app.tiles.push(test_live_tile(1, "ibai"));
        app.tiles.push(test_live_tile(2, "auron"));
        egui::Popup::open_id(&app.bridge.ctx, quality_menu::popup_id(0));
        let (quality_open, _) = app.overlay_menus_open(&app.bridge.ctx, 0, false);
        assert!(
            !quality_open,
            "en el mosaico el menú de calidad es el de la cabecera, no el de la capa"
        );
        app.solo = Some(2);
        let (quality_open, _) = app.overlay_menus_open(&app.bridge.ctx, 0, false);
        assert!(quality_open, "en «ver solo este» vuelve el ⚙ de la barra");
    }
}
