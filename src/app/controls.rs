//! Barra de controles del reproductor. Arriba, la línea de tiempo a todo el ancho; debajo,
//! dos grupos: reproducción, volumen y tiempo a la izquierda; calidad, velocidad, clip y
//! modos de vista a la derecha. El volumen es gris para no confundirlo con la línea de
//! tiempo (violeta). En el mosaico la calidad no va aquí sino en la cabecera de cada recuadro.

use eframe::egui::{self, Color32, RichText, Sense};

use super::controls_overflow::{self, OverflowPick, OverflowState};
use super::layout::{Control, Controls};
use super::player_actions::{CACHE_START_MARGIN_SECS, GO_LIVE_MARGIN_SECS};
use super::quality_menu::{self, MenuPlace, QualityMenu, QualityMenuAction};
use super::tile::{Props, Source, TileStatus};
use super::{App, Page, layout, modes, style, widgets};
use crate::config::REWIND_OFF_HINT;

pub(super) use super::quality_menu::seen_quality_label;

/// Acción diferida: se ejecuta después de dibujar, cuando ya no hay préstamos de la interfaz.
type Deferred = Box<dyn FnOnce(&mut App)>;

/// Alto de la franja de la línea de tiempo.
const SEEK_H: f32 = 12.0;
/// Velocidades de los vídeos y clips (se recorren con cada clic).
pub const SPEEDS: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

/// Siguiente velocidad del ciclo; tras la última vuelve a 1×.
pub fn next_speed(current: f64) -> f64 {
    SPEEDS
        .iter()
        .copied()
        .find(|s| *s > current + 0.01)
        .unwrap_or(1.0)
}

/// «1×», «1,25×», «2×».
pub fn speed_label(speed: f64) -> String {
    let text = format!("{speed}");
    format!("{}×", text.replace('.', ","))
}

/// Margen en segundos respecto al final del búfer para considerar que el directo va al día.
///
/// En directo de baja latencia (`streamlink --twitch-low-latency` + `mpv`), los segmentos HLS
/// llegan en bloques de ~2 s y `cache_end - time_pos` oscila en diente de sierra entre 0,07 s y
/// 2,09 s (p50 = 1,08 s, p95 = 2,07 s, máx = 2,09 s medidos en directo real). Sin baja latencia
/// (180 muestras en directo real), el desfase medido fue min = -1,633 s, p50 = 1,25 s,
/// p90 = 3,333 s, p95 = 3,633 s y máx = 4,15 s. Un margen de 6 s absorbe ambos regímenes y
/// ráfagas puntuales, mantiene el tirador fijo al 100 % y coincide con «● EN DIRECTO»; un salto
/// atrás de 10 s (← / ⏪) lo separa al instante.
const LIVE_EDGE_MARGIN_SECS: f64 = 6.0;

/// Estado calculado de la barra de tiempo para un fotograma.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Timeline {
    /// Extremo izquierdo visible de la barra (segundos).
    pub(super) lo: f64,
    /// Extremo derecho visible de la barra (segundos).
    pub(super) hi: f64,
    /// Inicio del tramo realmente disponible en el búfer (en VOD/clips coincide con `lo`).
    pub(super) buf_lo: f64,
    /// Posición real del reproductor (segundos).
    pub(super) pos: f64,
    /// Fracción [0, 1] donde empieza el tramo disponible del búfer (0.0 en VOD/clips).
    pub(super) buf_start_frac: f32,
    /// Fracción [0, 1] del tirador y del tramo reproducido (1.0 en el borde del directo).
    pub(super) pos_frac: f32,
    /// Indica si la reproducción va al día con el borde del directo.
    pub(super) at_live: bool,
    /// `true` en directos; `false` en VOD y clips.
    pub(super) live: bool,
}

/// Acción al pulsar sobre la línea de tiempo.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SeekAction {
    GoLive,
    Seek(f64),
}

impl Timeline {
    /// Directo sin retroceso: línea fija, sin tirador, clic ni tooltip.
    fn is_fixed_line(&self) -> bool {
        self.live && self.hi <= self.lo
    }

    fn empty() -> Self {
        Self {
            lo: 0.0,
            hi: 0.0,
            buf_lo: 0.0,
            pos: 0.0,
            buf_start_frac: 0.0,
            pos_frac: 0.0,
            at_live: true,
            live: false,
        }
    }

    /// Instante correspondiente a una fracción [0, 1] sobre la barra visible.
    fn time_at(&self, frac: f32) -> f64 {
        self.lo + f64::from(frac.clamp(0.0, 1.0)) * (self.hi - self.lo)
    }

    /// Destino de salto al pulsar la barra en `frac`: respeta los márgenes del búfer en directo.
    fn seek_target(&self, frac: f32) -> f64 {
        let t = self.time_at(frac);
        if self.live {
            let min = (self.buf_lo + CACHE_START_MARGIN_SECS).min(self.hi);
            let max = (self.hi - GO_LIVE_MARGIN_SECS).max(min);
            t.clamp(min, max)
        } else {
            t.clamp(self.lo, self.hi)
        }
    }

    /// Acción exacta al pulsar la barra en `frac`: en el borde del directo vuelve al directo.
    fn click_action(&self, frac: f32) -> SeekAction {
        if self.live && self.time_at(frac) >= self.hi - GO_LIVE_MARGIN_SECS {
            SeekAction::GoLive
        } else {
            SeekAction::Seek(self.seek_target(frac))
        }
    }
}

/// Línea de un directo con el retroceso apagado: no hay tramo que recorrer (`lo == hi`), pero
/// se sigue sabiendo si va al día.
fn fixed_live_line(cache_end: f64, pos: f64) -> Timeline {
    Timeline {
        lo: cache_end,
        hi: cache_end,
        buf_lo: cache_end,
        pos,
        buf_start_frac: 0.0,
        pos_frac: 1.0,
        at_live: cache_end - pos < LIVE_EDGE_MARGIN_SECS,
        live: true,
    }
}

fn compute_live_timeline(p: &Props, rewind_minutes: Option<u32>) -> Timeline {
    let (Some((cache_start, cache_end)), Some(pos)) = (p.cache, p.time_pos) else {
        return Timeline::empty();
    };
    if cache_end <= 0.0 || cache_end < cache_start {
        return Timeline::empty();
    }
    let Some(rewind_minutes) = rewind_minutes else {
        return fixed_live_line(cache_end, pos);
    };
    let window = f64::from(rewind_minutes.max(1)) * 60.0;
    let hi = cache_end;
    let lo = cache_start.min(hi - window);
    let span = (hi - lo).max(f64::EPSILON);
    let buf_lo = cache_start.clamp(lo, hi);
    let buf_start_frac = ((buf_lo - lo) / span).clamp(0.0, 1.0) as f32;
    let behind = (hi - pos).max(0.0);
    let at_live = behind < LIVE_EDGE_MARGIN_SECS;
    let pos_frac = if at_live {
        1.0
    } else {
        (((pos - lo) / span) as f32).clamp(buf_start_frac, 1.0)
    };
    Timeline {
        lo,
        hi,
        buf_lo,
        pos,
        buf_start_frac,
        pos_frac,
        at_live,
        live: true,
    }
}

fn compute_vod_timeline(p: &Props) -> Timeline {
    let hi = p.duration.unwrap_or(0.0).max(0.0);
    let pos = p.time_pos.unwrap_or(0.0);
    let pos_frac = if hi > 0.0 {
        (pos / hi).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    Timeline {
        lo: 0.0,
        hi,
        buf_lo: 0.0,
        pos,
        buf_start_frac: 0.0,
        pos_frac,
        at_live: false,
        live: false,
    }
}

/// Límites y posición de la línea de tiempo: en directo, al menos `rewind_minutes` y todo el
/// búfer accesible cuando supera la ventana (con `None`, una línea fija); en VOD y clips, de
/// `0` a `duration`.
pub(super) fn compute_timeline(p: &Props, live: bool, rewind_minutes: Option<u32>) -> Timeline {
    if live {
        compute_live_timeline(p, rewind_minutes)
    } else {
        compute_vod_timeline(p)
    }
}

/// Texto del tooltip al pasar el puntero sobre la línea de tiempo (limitado al tramo saltable).
fn seek_tooltip(tl: &Timeline, frac: f32) -> String {
    let t = tl.seek_target(frac);
    if tl.live {
        format!("-{}", widgets::clock((tl.hi - t).max(0.0)))
    } else {
        widgets::clock(t)
    }
}

/// Qué se puede hacer con el reproductor, calculado antes de dibujar.
struct Bar {
    idx: usize,
    /// Se puede recorrer: siempre en vídeos y clips; en directos, con el retroceso encendido.
    rewind: bool,
    /// Hay algo reproduciéndose (o a punto). Sin vídeo (desconectado, error) sólo quedan
    /// los botones de distribución: ni «EN DIRECTO», ni tiempo, ni calidad.
    active: bool,
    props: Props,
    live: bool,
    speed: Option<f64>,
    quality: String,
    manual: Option<String>,
    /// Lleva el ⚙ de calidad: no en el mosaico, donde va en la cabecera de cada recuadro.
    quality_button: bool,
    listening: bool,
    set: layout::ControlSet,
    chat_button: bool,
    chat_shown: bool,
    chat_fits: bool,
    theater_button: bool,
    theater_on: bool,
    listen_button: bool,
}

impl Bar {
    /// Controles que existen ahora (en la barra o en «⋯»). Sin vídeo (desconectado, error)
    /// sólo quedan los de distribución.
    fn present(&self) -> Controls {
        let on = self.active;
        Controls::default()
            .with(Control::Theater, self.theater_button)
            .with(Control::Chat, self.chat_button)
            .with(Control::Listen, self.listen_button)
            .with(Control::Pip, true)
            .with(Control::Speed, on && self.speed.is_some())
            .with(Control::Clip, on && self.live)
            .with(Control::Volume, on)
            .with(Control::Skip, on && self.rewind)
    }

    fn shows(&self, c: Control) -> bool {
        self.set.bar.has(c)
    }

    fn overflow_state(&self) -> OverflowState {
        OverflowState {
            theater_on: self.theater_on,
            chat_shown: self.chat_shown,
            chat_fits: self.chat_fits,
            listening: self.listening,
            speed: self.speed,
            volume: self.props.volume,
            clip_enabled: self.rewind,
        }
    }
}

impl App {
    fn build_bar(&self, ui: &egui::Ui, idx: usize) -> Option<Bar> {
        let t = self.tiles.get(idx)?;
        let listening = t.quality == modes::AUDIO_ONLY;
        let mut bar = Bar {
            idx,
            rewind: self.tile_rewind(idx).is_some(),
            active: matches!(t.status, TileStatus::Playing | TileStatus::Starting),
            props: t.props(),
            live: matches!(t.source, Some(Source::Live { .. })),
            speed: matches!(t.source, Some(Source::Vod { .. } | Source::Clip { .. }))
                .then_some(t.speed),
            quality: t.quality.clone(),
            manual: t.manual_quality.clone(),
            quality_button: !self.quality_in_tile_header(),
            listening,
            set: layout::ControlSet::for_width(0.0, Controls::default(), false, false),
            // En pantalla completa no hay chat ni modo cine que cambiar.
            chat_button: !self.fullscreen && self.focused_chat_login().is_some(),
            chat_shown: !self.cfg.chat_hidden,
            chat_fits: listening
                || self.layout.chat != layout::ChatPlace::Hidden
                || self.cfg.chat_hidden,
            theater_button: !self.fullscreen && self.page == Page::Watch,
            theater_on: self.theater_active(),
            listen_button: self.can_listen(idx),
        };
        let (w, present) = (ui.available_width(), bar.present());
        bar.set = layout::ControlSet::for_width(w, present, bar.active, bar.quality_button);
        Some(bar)
    }

    pub(super) fn draw_controls(&mut self, ui: &mut egui::Ui, idx: usize) {
        let Some(bar) = self.build_bar(ui, idx) else {
            return;
        };
        let qualities = self.tiles[idx].qualities.clone();
        let mut act: Vec<Deferred> = Vec::new();
        let tl = if bar.active {
            compute_timeline(&bar.props, bar.live, self.tile_rewind(idx))
        } else {
            Timeline::empty()
        };
        seek_bar(ui, &bar, tl, &mut act);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if bar.active {
                left_group(ui, &bar, tl, &mut act);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let menu = QualityMenu {
                    tile_idx: idx,
                    qualities: &qualities,
                    current: &bar.quality,
                    manual: bar.manual.as_deref(),
                    is_live: bar.live,
                    place: MenuPlace::Bar,
                    others: None,
                };
                right_group(ui, &bar, menu, &mut act);
            });
        });
        for f in act {
            f(self);
        }
    }
}

fn paint_seek_track(ui: &egui::Ui, track: egui::Rect, tl: Timeline, live: bool, grow: f32) {
    let painter = ui.painter();
    painter.rect_filled(track, 3, style::panel_hi());
    if tl.is_fixed_line() {
        painter.rect_filled(track, 3, style::accent());
    }
    if tl.hi <= tl.lo {
        return;
    }
    let buf_x = track.left() + track.width() * tl.buf_start_frac;
    let pos_x = track.left() + track.width() * tl.pos_frac;
    if live && track.right() > buf_x {
        let available = egui::Rect::from_min_max(egui::pos2(buf_x, track.top()), track.max);
        painter.rect_filled(available, 3, style::border_hi());
    }
    if pos_x > buf_x {
        let filled = egui::Rect::from_min_max(
            egui::pos2(buf_x, track.top()),
            egui::pos2(pos_x, track.bottom()),
        );
        painter.rect_filled(filled, 3, style::accent());
    }
    painter.circle_filled(
        egui::pos2(pos_x, track.center().y),
        3.0 + 3.5 * grow,
        Color32::WHITE,
    );
}

fn seek_bar(ui: &mut egui::Ui, bar: &Bar, tl: Timeline, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    let sense = if tl.is_fixed_line() {
        Sense::hover()
    } else {
        Sense::click_and_drag()
    };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), SEEK_H), sense);
    let grow = ui.ctx().animate_bool_with_time(
        resp.id.with("grow"),
        !tl.is_fixed_line() && (resp.hovered() || resp.dragged()),
        style::motion(0.1),
    );
    // Margen para que el tirador no se salga por los lados.
    let track = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2((rect.width() - 14.0).max(8.0), 3.0 + 3.0 * grow),
    );
    paint_seek_track(ui, track, tl, bar.live, grow);
    if tl.hi <= tl.lo {
        return;
    }
    let frac_at = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0);
    if let Some(ptr) = resp.interact_pointer_pos()
        && (resp.clicked() || resp.drag_stopped())
    {
        match tl.click_action(frac_at(ptr.x)) {
            SeekAction::GoLive => act.push(Box::new(move |a| a.go_live(idx))),
            SeekAction::Seek(target) => act.push(Box::new(move |a| a.seek_absolute(idx, target))),
        }
    }
    if resp.hovered()
        && let Some(ptr) = resp.hover_pos()
    {
        resp.on_hover_text_at_pointer(seek_tooltip(&tl, frac_at(ptr.x)));
    }
}

fn draw_volume_controls(ui: &mut egui::Ui, bar: &Bar, act: &mut Vec<Deferred>) {
    let (idx, p) = (bar.idx, &bar.props);
    let muted = p.mute || p.volume <= 0.0;
    if ui
        .add(widgets::ghost_button(
            if muted {
                "🔇\u{FE0E}"
            } else {
                "🔊\u{FE0E}"
            },
            15.0,
        ))
        .on_hover_text("Silenciar (M)")
        .clicked()
    {
        act.push(Box::new(move |a| {
            a.player_key(Some(idx), "m", &a.bridge.ctx.clone())
        }));
    }
    if bar.shows(Control::Volume) {
        let mut vol = p.volume;
        let slider = widgets::mini_slider(ui, &mut vol, 0.0..=130.0, layout::VOLUME_W)
            .on_hover_text(format!("Volumen {vol:.0} %"));
        if slider.changed() {
            act.push(Box::new(move |a| a.set_volume(idx, vol)));
        }
        ui.add_space(6.0);
    }
}

fn draw_live_or_clock(ui: &mut egui::Ui, bar: &Bar, tl: Timeline, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    if !bar.live {
        ui.label(
            widgets::dim(format!(
                "{} / {}",
                widgets::clock(tl.pos),
                widgets::clock(tl.hi)
            ))
            .size(12.5),
        );
        return;
    }
    let behind = (tl.hi - tl.pos).max(0.0);
    let txt = if tl.at_live {
        RichText::new("● EN DIRECTO").color(style::LIVE)
    } else {
        RichText::new(format!("-{}", widgets::clock(behind))).color(style::WARN)
    };
    let hint = if tl.at_live {
        "Estás al día con el directo"
    } else {
        "Vas por detrás: pulsa para ir al directo (L)"
    };
    if ui
        .add(egui::Button::new(txt.family(style::bold()).size(12.5)).frame(false))
        .on_hover_text(hint)
        .clicked()
    {
        act.push(Box::new(move |a| a.go_live(idx)));
    }
}

fn left_group(ui: &mut egui::Ui, bar: &Bar, tl: Timeline, act: &mut Vec<Deferred>) {
    let (idx, p) = (bar.idx, &bar.props);
    let play = if p.pause { "▶" } else { "⏸" };
    if ui
        .add(widgets::ghost_button(play, 15.0))
        .on_hover_text("Pausa (Espacio)")
        .clicked()
    {
        act.push(Box::new(move |a| {
            a.player_key(Some(idx), "space", &a.bridge.ctx.clone())
        }));
    }
    if bar.shows(Control::Skip) {
        for (label, secs, hint) in [
            ("⏪\u{FE0E}", -10.0, "-10 s (←)"),
            ("⏩\u{FE0E}", 10.0, "+10 s (→)"),
        ] {
            if ui
                .add(widgets::ghost_button(label, 14.0))
                .on_hover_text(hint)
                .clicked()
            {
                act.push(Box::new(move |a| a.seek_relative(idx, secs)));
            }
        }
    }
    draw_volume_controls(ui, bar, act);
    draw_live_or_clock(ui, bar, tl, act);
    if p.buffering {
        widgets::loading(ui);
    }
}

/// Botón de icono que se queda marcado mientras su modo está activo; devuelve si se pulsó.
fn toggle_icon(ui: &mut egui::Ui, icon: &str, size: f32, on: bool, tip: &str) -> bool {
    let b = widgets::ghost_button(icon, size).selected(on);
    ui.add(b).on_hover_text(tip).clicked()
}

/// Modos de vista, de derecha a izquierda: pantalla completa, «⋯» (si algo no cabe), cine,
/// chat, sólo audio y ventana flotante.
fn view_mode_buttons(ui: &mut egui::Ui, bar: &Bar, act: &mut Vec<Deferred>) {
    if ui
        .add(widgets::ghost_button("⛶", 15.0))
        .on_hover_text("Pantalla completa (F)")
        .clicked()
    {
        act.push(Box::new(|a| a.toggle_fullscreen(&a.bridge.ctx.clone())));
    }
    if bar.set.more()
        && let Some(pick) =
            controls_overflow::draw(ui, bar.idx, bar.set.overflow, &bar.overflow_state())
    {
        act.push(overflow_action(bar.idx, pick));
    }
    for c in [Control::Theater, Control::Chat, Control::Listen] {
        if bar.shows(c) && mode_toggle(ui, bar, c) {
            act.push(control_action(bar.idx, c));
        }
    }
    if bar.shows(Control::Pip)
        && ui
            .add(widgets::ghost_button("⧉", 15.0))
            .on_hover_text("Ventana flotante siempre visible (P)")
            .clicked()
    {
        act.push(control_action(bar.idx, Control::Pip));
    }
}

/// Botón de modo cine, chat o sólo audio, marcado mientras está activo; devuelve si se pulsó.
fn mode_toggle(ui: &mut egui::Ui, bar: &Bar, c: Control) -> bool {
    let (icon, size, on, tip) = match c {
        Control::Theater if bar.theater_on => ("▭", 16.0, true, "Salir del modo cine (T o Esc)"),
        Control::Theater => ("▭", 16.0, false, "Modo cine: sólo vídeo y chat (T)"),
        Control::Chat if !bar.chat_fits => (
            "💬\u{FE0E}",
            14.0,
            false,
            "La ventana es demasiado pequeña para el chat",
        ),
        Control::Chat => ("💬\u{FE0E}", 14.0, bar.chat_shown, chat_tip(bar.chat_shown)),
        _ if bar.listening => ("🎧\u{FE0E}", 14.0, true, "Volver al vídeo (A)"),
        _ => (
            "🎧\u{FE0E}",
            14.0,
            false,
            "Sólo audio: escuchar con el chat, gasta menos datos y CPU (A)",
        ),
    };
    toggle_icon(ui, icon, size, on, tip)
}

fn chat_tip(shown: bool) -> &'static str {
    if shown {
        "Ocultar chat (H)"
    } else {
        "Mostrar chat (H)"
    }
}

/// Lo que hace pulsar un control que se pulsa (en la barra o en «⋯»).
fn control_action(idx: usize, c: Control) -> Deferred {
    match c {
        Control::Theater => Box::new(|a| a.toggle_theater()),
        Control::Chat => Box::new(|a| a.toggle_chat()),
        Control::Listen => Box::new(move |a| a.toggle_listen(idx)),
        Control::Pip => Box::new(|a| a.toggle_pip(&a.bridge.ctx.clone())),
        Control::Clip => Box::new(move |a| a.save_clip(idx, None)),
        Control::Speed | Control::Volume | Control::Skip => Box::new(|_| {}),
    }
}

/// Lo elegido en el menú «⋯», como acción diferida.
fn overflow_action(idx: usize, pick: OverflowPick) -> Deferred {
    match pick {
        OverflowPick::Press(c) => control_action(idx, c),
        OverflowPick::Skip(secs) => Box::new(move |a| a.seek_relative(idx, secs)),
        OverflowPick::Volume(vol) => Box::new(move |a| a.set_volume(idx, vol)),
        OverflowPick::Speed(speed) => Box::new(move |a| a.set_speed(idx, speed)),
    }
}

fn push_quality_action(idx: usize, action: QualityMenuAction, act: &mut Vec<Deferred>) {
    match action {
        QualityMenuAction::Auto => {
            act.push(Box::new(move |a| a.set_auto_quality(idx)));
        }
        QualityMenuAction::Set(q) => {
            act.push(Box::new(move |a| apply_primary_quality(a, idx, &q)));
        }
        QualityMenuAction::SetOthers(q) => {
            act.push(Box::new(move |a| a.set_secondary_quality(q)));
        }
    }
}

/// Fija la calidad manual del recuadro `idx`; con un único reproductor también actualiza la preferida.
pub(super) fn apply_primary_quality(a: &mut App, idx: usize, q: &str) {
    if a.tiles.len() == 1 {
        a.cfg.preferred_quality = q.to_string();
        a.mark_dirty();
    }
    a.set_manual_quality(idx, q);
}

/// Grupo derecho, de derecha a izquierda: modos de vista | calidad, velocidad y clip.
fn right_group(ui: &mut egui::Ui, bar: &Bar, menu: QualityMenu<'_>, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    view_mode_buttons(ui, bar, act);
    if !bar.active {
        return;
    }
    group_separator(ui);
    if bar.shows(Control::Clip)
        && ui
            .add_enabled(bar.rewind, widgets::ghost_button("🎬\u{FE0E}", 14.0))
            .on_hover_text("Guardar clip local (C)")
            .on_disabled_hover_text(REWIND_OFF_HINT)
            .clicked()
    {
        act.push(control_action(idx, Control::Clip));
    }
    if let Some(speed) = bar.speed.filter(|_| bar.shows(Control::Speed)) {
        let b = widgets::ghost_button(speed_label(speed), 13.0).selected(speed != 1.0);
        let resp = ui
            .add(b)
            .on_hover_text("Velocidad: clic para cambiar, clic derecho para volver a 1×");
        if resp.clicked() {
            act.push(Box::new(move |a| a.set_speed(idx, next_speed(speed))));
        } else if resp.secondary_clicked() {
            act.push(Box::new(move |a| a.set_speed(idx, 1.0)));
        }
    }
    if !bar.quality_button {
        return;
    }
    let qlabel = seen_quality_label(&bar.quality, menu.qualities);
    let qtext = if bar.set.quality_label {
        format!("⚙ {qlabel}")
    } else {
        "⚙".to_string()
    };
    let open = quality_menu::is_open(ui.ctx(), idx);
    let qbtn = ui
        .add(widgets::ghost_button(qtext, 13.0).selected(open))
        .on_hover_text(format!("Calidad: {qlabel}"));
    if let Some(action) = quality_menu::draw(&qbtn, menu).action {
        push_quality_action(idx, action, act);
    }
}

fn group_separator(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 20.0), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        egui::Stroke::new(1.0, style::border_hi()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_cycles_and_wraps_to_normal() {
        assert_eq!(next_speed(1.0), 1.25);
        assert_eq!(next_speed(1.75), 2.0);
        assert_eq!(next_speed(2.0), 1.0);
        assert_eq!(next_speed(0.5), 1.0);
        assert_eq!(speed_label(1.0), "1×");
        assert_eq!(speed_label(1.25), "1,25×");
        assert_eq!(speed_label(2.0), "2×");
    }

    #[test]
    fn live_timeline_at_edge_snaps_to_one() {
        let p = Props {
            cache: Some((100.0, 400.0)),
            time_pos: Some(398.5),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, Some(5));
        assert_eq!(tl.pos_frac, 1.0);
        assert!(tl.at_live);
        assert_eq!(tl.lo, 100.0);
        assert_eq!(tl.hi, 400.0);
        assert_eq!(tl.buf_start_frac, 0.0);
    }

    #[test]
    fn live_timeline_with_30s_buffer_at_edge_snaps_to_one_and_marks_buffer_start() {
        let p = Props {
            cache: Some((0.0, 30.0)),
            time_pos: Some(28.5),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, Some(5));
        assert_eq!(tl.pos_frac, 1.0);
        assert!(tl.at_live);
        assert_eq!(tl.lo, -270.0);
        assert_eq!(tl.hi, 30.0);
        assert!(
            (tl.buf_start_frac - 0.9).abs() < 1e-5,
            "got {}",
            tl.buf_start_frac
        );
    }

    #[test]
    fn live_timeline_rewound_60s_in_300s_window_returns_expected_fraction() {
        let p_full = Props {
            cache: Some((100.0, 400.0)),
            time_pos: Some(340.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p_full, true, Some(5));
        assert!(!tl.at_live);
        assert!((tl.pos_frac - 0.8).abs() < 1e-5, "got {}", tl.pos_frac);
        assert_eq!(tl.buf_start_frac, 0.0);

        // Con búfer parcial de 120 s dentro de la ventana de 300 s y retroceso de 60 s.
        let p_partial = Props {
            cache: Some((0.0, 120.0)),
            time_pos: Some(60.0),
            ..Props::default()
        };
        let tl_partial = compute_timeline(&p_partial, true, Some(5));
        assert!(!tl_partial.at_live);
        assert!((tl_partial.buf_start_frac - 0.6).abs() < 1e-5);
        assert!((tl_partial.pos_frac - 0.8).abs() < 1e-5);
    }

    #[test]
    fn live_timeline_allows_full_buffer_when_buffer_exceeds_window() {
        let p = Props {
            cache: Some((0.0, 480.0)),
            time_pos: Some(30.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, Some(5));
        assert_eq!(tl.lo, 0.0);
        assert_eq!(tl.hi, 480.0);
        assert_eq!(tl.buf_start_frac, 0.0);
        assert!(!tl.at_live);
        assert!(
            (tl.pos_frac - (30.0 / 480.0)).abs() < 1e-5,
            "got {}",
            tl.pos_frac
        );
        assert!((tl.seek_target(30.0 / 480.0) - 30.0).abs() < 1e-4);
        // Retroceso de 7:30 en un búfer de 8 min con ventana de 5: el punto, la etiqueta y el
        // clic en esa zona coinciden (antes el punto se quedaba clavado a la izquierda).
        assert_eq!(seek_tooltip(&tl, tl.pos_frac), "-07:30");
        assert!(
            matches!(tl.click_action(tl.pos_frac), SeekAction::Seek(t) if (t - 30.0).abs() < 1e-3)
        );
        assert!(
            matches!(tl.click_action(0.0), SeekAction::Seek(t) if t == CACHE_START_MARGIN_SECS)
        );

        let edge = Props {
            cache: Some((0.0, 480.0)),
            time_pos: Some(478.5),
            ..Props::default()
        };
        let tl_edge = compute_timeline(&edge, true, Some(5));
        assert!(tl_edge.at_live);
        assert_eq!(tl_edge.pos_frac, 1.0);
    }

    #[test]
    fn live_timeline_seek_margins_tooltip_and_edge_cases() {
        let p = Props {
            cache: Some((10.0, 40.0)),
            time_pos: Some(39.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, Some(5));
        // Ventana [-260, 40], búfer [10, 40]: márgenes 10.5 ..= 38.5.
        assert_eq!(tl.seek_target(0.0), 10.5);
        assert_eq!(tl.seek_target(0.2), 10.5);
        assert!((tl.seek_target(0.95) - 25.0).abs() < 1e-5);
        assert_eq!(tl.seek_target(1.0), 38.5);
        assert_eq!(tl.click_action(0.0), SeekAction::Seek(10.5));
        assert_eq!(tl.click_action(1.0), SeekAction::GoLive);
        assert!(matches!(tl.click_action(0.95), SeekAction::Seek(t) if (t - 25.0).abs() < 1e-5));

        // El tooltip limita tiempos fuera del búfer para no mostrar «-05:00» inalcanzables.
        assert_eq!(seek_tooltip(&tl, 0.0), "-00:29");
        assert_eq!(seek_tooltip(&tl, 0.95), "-00:15");
        assert_eq!(seek_tooltip(&tl, 1.0), "-00:01");

        // rewind_minutes en extremos (0 y 60), búfer invertido y pos > hi.
        let min_win = compute_timeline(
            &Props {
                cache: Some((0.0, 30.0)),
                time_pos: Some(15.0),
                ..Props::default()
            },
            true,
            Some(0),
        );
        assert_eq!(min_win.lo, -30.0);

        let hour_win = compute_timeline(
            &Props {
                cache: Some((0.0, 30.0)),
                time_pos: Some(15.0),
                ..Props::default()
            },
            true,
            Some(60),
        );
        assert_eq!(hour_win.lo, -3570.0);

        let inverted = compute_timeline(
            &Props {
                cache: Some((50.0, 40.0)),
                time_pos: Some(40.0),
                ..Props::default()
            },
            true,
            Some(5),
        );
        assert_eq!(inverted, Timeline::empty());

        let ahead = compute_timeline(
            &Props {
                cache: Some((0.0, 400.0)),
                time_pos: Some(405.0),
                ..Props::default()
            },
            true,
            Some(5),
        );
        assert!(ahead.at_live);
        assert_eq!(ahead.pos_frac, 1.0);
    }

    #[test]
    fn live_timeline_without_rewind_is_a_fixed_line_that_cannot_go_back() {
        let at_edge = Props {
            cache: Some((10.0, 400.0)),
            time_pos: Some(398.0),
            ..Props::default()
        };
        let tl = compute_timeline(&at_edge, true, None);
        assert!(tl.is_fixed_line() && tl.at_live);
        assert_eq!(tl.pos_frac, 1.0);
        assert_eq!(tl.buf_lo, tl.hi, "no hay tramo hacia atrás");

        // Atrasado tras un corte: se sigue viendo que va por detrás.
        let behind = Props {
            time_pos: Some(370.0),
            ..at_edge
        };
        let tl = compute_timeline(&behind, true, None);
        assert!(tl.is_fixed_line() && !tl.at_live);
        assert_eq!(widgets::clock(tl.hi - tl.pos), "00:30");

        // VOD y clips no cambian.
        let vod = Props {
            duration: Some(120.0),
            time_pos: Some(30.0),
            ..Props::default()
        };
        assert_eq!(
            compute_timeline(&vod, false, None),
            compute_timeline(&vod, false, Some(5))
        );
    }

    #[test]
    fn live_bar_only_offers_skips_with_rewind_on() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        app.tiles
            .push(crate::app::tile::tests::new_for_test(1, "ibai"));
        for rewind in [false, true] {
            app.cfg.rewind_enabled = rewind;
            egui::__run_test_ui(|ui| {
                let bar = app.build_bar(ui, 0).expect("barra");
                assert_eq!(bar.present().has(Control::Skip), rewind);
                assert!(
                    bar.present().has(Control::Clip),
                    "el botón sale desactivado"
                );
                assert_eq!(bar.overflow_state().clip_enabled, rewind);
            });
        }
    }

    #[test]
    fn video_bar_keeps_its_skips_with_rewind_off() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        let mut tile = crate::app::tile::tests::new_for_test(1, "ibai");
        tile.source = Some(Source::Vod {
            id: "123".into(),
            login: "ibai".into(),
            title: "VOD".into(),
        });
        app.tiles.push(tile);
        assert!(!app.cfg.rewind_enabled);
        egui::__run_test_ui(|ui| {
            let bar = app.build_bar(ui, 0).expect("barra");
            assert!(bar.present().has(Control::Skip));
        });
    }

    #[test]
    fn vod_timeline_behavior_is_unchanged() {
        let p = Props {
            duration: Some(120.0),
            time_pos: Some(30.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, false, Some(5));
        assert_eq!(tl.lo, 0.0);
        assert_eq!(tl.hi, 120.0);
        assert_eq!(tl.buf_start_frac, 0.0);
        assert!((tl.pos_frac - 0.25).abs() < 1e-5);
        assert!(!tl.at_live);
        assert!((tl.seek_target(0.5) - 60.0).abs() < 1e-5);
        assert_eq!(tl.click_action(1.0), SeekAction::Seek(120.0));
        assert_eq!(seek_tooltip(&tl, 0.5), "01:00");
    }

    #[test]
    fn live_timeline_without_cache_or_pos_is_empty() {
        let p = Props {
            cache: None,
            time_pos: Some(10.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, Some(5));
        assert!(tl.hi <= tl.lo);
        assert!(tl.at_live);
    }
}
