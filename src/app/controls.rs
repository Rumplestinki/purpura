//! Barra de controles del reproductor. Arriba, la línea de tiempo a todo el ancho; debajo,
//! dos grupos: reproducción, volumen y tiempo a la izquierda; calidad, velocidad, clip y
//! modos de vista a la derecha. El volumen es gris para no confundirlo con la línea de
//! tiempo (violeta).

use eframe::egui::{self, Color32, RichText, Sense};

use super::tile::{Props, Source, TileStatus};
use super::{App, Page, layout, modes, mosaic, style, widgets};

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
/// 2,09 s (p50 = 1,08 s, p95 = 2,07 s, máx = 2,09 s medidos en directo real). Un margen de 6 s
/// absorbe ese desfase y ráfagas puntuales sin baja latencia, mantiene el tirador fijo al 100 %
/// y coincide con el indicador «● EN DIRECTO»; un salto atrás de 10 s (← / ⏪) lo separa al instante.
const LIVE_EDGE_MARGIN_SECS: f64 = 6.0;

/// Estado calculado de la barra de tiempo para un fotograma.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Timeline {
    /// Extremo izquierdo visible de la barra (segundos).
    lo: f64,
    /// Extremo derecho visible de la barra (segundos).
    hi: f64,
    /// Inicio del tramo realmente disponible en el búfer (en VOD/clips coincide con `lo`).
    buf_lo: f64,
    /// Posición real del reproductor (segundos).
    pos: f64,
    /// Fracción [0, 1] donde empieza el tramo disponible del búfer (0.0 en VOD/clips).
    buf_start_frac: f32,
    /// Fracción [0, 1] del tirador y del tramo reproducido (1.0 en el borde del directo).
    pos_frac: f32,
    /// Indica si la reproducción va al día con el borde del directo.
    at_live: bool,
}

impl Timeline {
    fn empty() -> Self {
        Self {
            lo: 0.0,
            hi: 0.0,
            buf_lo: 0.0,
            pos: 0.0,
            buf_start_frac: 0.0,
            pos_frac: 0.0,
            at_live: true,
        }
    }

    /// Instante correspondiente a una fracción [0, 1] sobre la barra visible (para tooltip).
    fn time_at(&self, frac: f32) -> f64 {
        self.lo + f64::from(frac.clamp(0.0, 1.0)) * (self.hi - self.lo)
    }

    /// Destino de salto al pulsar la barra en `frac`: en directo se limita al inicio del búfer.
    fn seek_target(&self, frac: f32) -> f64 {
        self.time_at(frac).clamp(self.buf_lo, self.hi)
    }
}

/// Límites y posición de la línea de tiempo: en directo, ventana fija de `rewind_minutes`
/// anclada al final del búfer; en VOD y clips, de `0` a `duration`.
fn compute_timeline(p: &Props, live: bool, rewind_minutes: u32) -> Timeline {
    if live {
        let (Some((cache_start, cache_end)), Some(pos)) = (p.cache, p.time_pos) else {
            return Timeline::empty();
        };
        if cache_end <= 0.0 || cache_end < cache_start {
            return Timeline::empty();
        }
        let window = f64::from(rewind_minutes.max(1)) * 60.0;
        let hi = cache_end;
        let lo = hi - window;
        let buf_lo = cache_start.clamp(lo, hi);
        let buf_start_frac = ((buf_lo - lo) / window).clamp(0.0, 1.0) as f32;
        let behind = (hi - pos).max(0.0);
        let at_live = behind < LIVE_EDGE_MARGIN_SECS;
        let pos_frac = if at_live {
            1.0
        } else {
            (((pos - lo) / window) as f32).clamp(buf_start_frac, 1.0)
        };
        Timeline {
            lo,
            hi,
            buf_lo,
            pos,
            buf_start_frac,
            pos_frac,
            at_live,
        }
    } else {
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
        }
    }
}

/// Qué se puede hacer con el reproductor, calculado antes de dibujar.
struct Bar {
    idx: usize,
    /// Hay algo reproduciéndose (o a punto). Sin vídeo (desconectado, error) sólo quedan
    /// los botones de distribución: ni «EN DIRECTO», ni tiempo, ni calidad.
    active: bool,
    props: Props,
    live: bool,
    speed: Option<f64>,
    quality: String,
    listening: bool,
    set: layout::ControlSet,
    chat_button: bool,
    chat_shown: bool,
    chat_fits: bool,
    theater_button: bool,
    theater_on: bool,
    listen_button: bool,
}

impl App {
    pub(super) fn draw_controls(&mut self, ui: &mut egui::Ui, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        let listening = t.quality == modes::AUDIO_ONLY;
        let bar = Bar {
            idx,
            active: matches!(t.status, TileStatus::Playing | TileStatus::Starting),
            props: t.props(),
            live: matches!(t.source, Some(Source::Live { .. })),
            speed: matches!(t.source, Some(Source::Vod { .. } | Source::Clip { .. }))
                .then_some(t.speed),
            quality: t.quality.clone(),
            listening,
            set: layout::ControlSet::for_width(ui.available_width()),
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
        let show_quality = t.show_quality;
        let qualities = t.qualities.clone();
        // En el mosaico, también la calidad de los demás.
        let others = (self.tiles.len() > 1).then(|| self.cfg.secondary_quality.clone());
        let mut act: Vec<Deferred> = Vec::new();

        let tl = if bar.active {
            compute_timeline(&bar.props, bar.live, self.cfg.rewind_minutes)
        } else {
            Timeline::empty()
        };
        seek_bar(ui, &bar, tl, &mut act);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if show_quality {
                quality_row(
                    ui,
                    idx,
                    &qualities,
                    &bar.quality,
                    others.as_deref(),
                    &mut act,
                );
                return;
            }
            if bar.active {
                left_group(ui, &bar, tl, &mut act);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                right_group(ui, &bar, &mut act);
            });
        });
        for f in act {
            f(self);
        }
    }
}

fn seek_bar(ui: &mut egui::Ui, bar: &Bar, tl: Timeline, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SEEK_H),
        Sense::click_and_drag(),
    );
    let grow = ui.ctx().animate_bool_with_time(
        resp.id.with("grow"),
        resp.hovered() || resp.dragged(),
        style::motion(0.1),
    );
    let painter = ui.painter();
    // Margen para que el tirador no se salga por los lados.
    let track = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2((rect.width() - 14.0).max(8.0), 3.0 + 3.0 * grow),
    );
    painter.rect_filled(track, 3, style::panel_hi());
    if tl.hi <= tl.lo {
        return;
    }
    let buf_x = track.left() + track.width() * tl.buf_start_frac;
    let pos_x = track.left() + track.width() * tl.pos_frac;
    if bar.live && track.right() > buf_x {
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
    let frac_at = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0);
    if let Some(ptr) = resp.interact_pointer_pos()
        && (resp.clicked() || resp.drag_stopped())
    {
        let target = tl.seek_target(frac_at(ptr.x));
        act.push(Box::new(move |a| a.seek_absolute(idx, target)));
    }
    if resp.hovered()
        && let Some(ptr) = resp.hover_pos()
    {
        let t = tl.time_at(frac_at(ptr.x));
        let tip = if bar.live {
            format!("-{}", widgets::clock((tl.hi - t).max(0.0)))
        } else {
            widgets::clock(t)
        };
        resp.on_hover_text_at_pointer(tip);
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
    if bar.set.skip {
        for (label, secs, hint) in [("⏪", -10.0, "-10 s (←)"), ("⏩", 10.0, "+10 s (→)")] {
            if ui
                .add(widgets::ghost_button(label, 14.0))
                .on_hover_text(hint)
                .clicked()
            {
                act.push(Box::new(move |a| a.seek_relative(idx, secs)));
            }
        }
    }
    let muted = p.mute || p.volume <= 0.0;
    if ui
        .add(widgets::ghost_button(if muted { "🔇" } else { "🔊" }, 15.0))
        .on_hover_text("Silenciar (M)")
        .clicked()
    {
        act.push(Box::new(move |a| {
            a.player_key(Some(idx), "m", &a.bridge.ctx.clone())
        }));
    }
    if bar.set.volume_slider {
        let mut vol = p.volume;
        let slider = widgets::mini_slider(ui, &mut vol, 0.0..=130.0, layout::VOLUME_W)
            .on_hover_text(format!("Volumen {vol:.0} %"));
        if slider.changed() {
            act.push(Box::new(move |a| a.set_volume(idx, vol)));
        }
        ui.add_space(6.0);
    }
    if bar.live {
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
    } else {
        ui.label(
            widgets::dim(format!(
                "{} / {}",
                widgets::clock(tl.pos),
                widgets::clock(tl.hi)
            ))
            .size(12.5),
        );
    }
    if p.buffering {
        widgets::loading(ui);
    }
}

/// Grupo derecho, de derecha a izquierda: modos de vista | calidad, velocidad y clip.
fn right_group(ui: &mut egui::Ui, bar: &Bar, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    if ui
        .add(widgets::ghost_button("⛶", 15.0))
        .on_hover_text("Pantalla completa (F)")
        .clicked()
    {
        act.push(Box::new(|a| a.toggle_fullscreen(&a.bridge.ctx.clone())));
    }
    if bar.theater_button {
        let tip = if bar.theater_on {
            "Salir del modo cine (T o Esc)"
        } else {
            "Modo cine: sólo vídeo y chat (T)"
        };
        let b = widgets::ghost_button("▭", 16.0).selected(bar.theater_on);
        if ui.add(b).on_hover_text(tip).clicked() {
            act.push(Box::new(|a| a.toggle_theater()));
        }
    }
    if bar.chat_button {
        let tip = if !bar.chat_fits {
            "La ventana es demasiado pequeña para el chat"
        } else if bar.chat_shown {
            "Ocultar chat (H)"
        } else {
            "Mostrar chat (H)"
        };
        let b = widgets::ghost_button("💬", 14.0).selected(bar.chat_shown && bar.chat_fits);
        if ui.add(b).on_hover_text(tip).clicked() {
            act.push(Box::new(|a| a.toggle_chat()));
        }
    }
    if bar.listen_button {
        let tip = if bar.listening {
            "Volver al vídeo (A)"
        } else {
            "Sólo audio: escuchar con el chat, gasta menos datos y CPU (A)"
        };
        let b = widgets::ghost_button("🎧", 14.0).selected(bar.listening);
        if ui.add(b).on_hover_text(tip).clicked() {
            act.push(Box::new(move |a| a.toggle_listen(idx)));
        }
    }
    if bar.set.pip
        && ui
            .add(widgets::ghost_button("⧉", 15.0))
            .on_hover_text("Ventana flotante siempre visible (P)")
            .clicked()
    {
        act.push(Box::new(|a| a.toggle_pip(&a.bridge.ctx.clone())));
    }
    if !bar.active {
        return;
    }
    group_separator(ui);
    if bar.set.clip
        && bar.live
        && ui
            .add(widgets::ghost_button("🎬", 14.0))
            .on_hover_text("Guardar clip local (C)")
            .clicked()
    {
        act.push(Box::new(move |a| a.save_clip(idx, None)));
    }
    if let Some(speed) = bar.speed {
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
    let qlabel = quality_label(&bar.quality);
    let qtext = if bar.set.quality_label {
        format!("⚙ {qlabel}")
    } else {
        "⚙".to_string()
    };
    if ui
        .add(widgets::ghost_button(qtext, 13.0))
        .on_hover_text(format!("Calidad: {qlabel}"))
        .clicked()
    {
        act.push(Box::new(move |a| a.tiles[idx].show_quality = true));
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

pub(super) fn quality_label(q: &str) -> String {
    match q {
        "best" => "Auto".into(),
        modes::AUDIO_ONLY => "Sólo audio".into(),
        _ => q.split(',').next().unwrap_or("").to_string(),
    }
}

/// Fila de calidades del reproductor. En el mosaico (`others`) añade la de los demás.
fn quality_row(
    ui: &mut egui::Ui,
    idx: usize,
    qualities: &[String],
    current: &str,
    others: Option<&str>,
    act: &mut Vec<Deferred>,
) {
    if ui.add(widgets::ghost_button("✕", 13.0)).clicked() {
        act.push(Box::new(move |a| a.tiles[idx].show_quality = false));
    }
    ui.label(widgets::dim("Calidad:"));
    let mut options = vec!["best".to_string()];
    options.extend(qualities.iter().cloned());
    // Con muchas calidades o ventana estrecha, la fila se desplaza en horizontal.
    egui::ScrollArea::horizontal()
        .id_salt("quality_options")
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for q in options {
                    let label = match q.as_str() {
                        "best" => "Auto (mejor)".to_string(),
                        "audio_only" => "Sólo audio".into(),
                        _ => q.clone(),
                    };
                    if ui.selectable_label(q == current, label).clicked() {
                        act.push(Box::new(move |a| {
                            // Sólo el que tiene el foco (o un vídeo suelto) cambia la preferida;
                            // otro del mosaico cambia sólo él.
                            if idx == a.focused || a.tiles.len() == 1 {
                                a.cfg.preferred_quality = q.clone();
                                a.mark_dirty();
                            }
                            a.set_quality(idx, &q);
                        }));
                    }
                }
                if let Some(others) = others {
                    group_separator(ui);
                    ui.label(widgets::dim("Los demás:"))
                        .on_hover_text("Calidad de los directos pequeños del mosaico");
                    for q in mosaic::SECONDARY_CHOICES {
                        if ui.selectable_label(q == others, q).clicked() {
                            act.push(Box::new(move |a| a.set_secondary_quality(q)));
                        }
                    }
                }
            });
        });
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
    fn quality_labels_are_short() {
        assert_eq!(quality_label("best"), "Auto");
        assert_eq!(quality_label("audio_only"), "Sólo audio");
        assert_eq!(quality_label("720p60,720p,best"), "720p60");
    }

    #[test]
    fn live_timeline_at_edge_snaps_to_one() {
        let p = Props {
            cache: Some((0.0, 400.0)),
            time_pos: Some(398.5),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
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
        let tl = compute_timeline(&p, true, 5);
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
            cache: Some((0.0, 400.0)),
            time_pos: Some(340.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p_full, true, 5);
        assert!(!tl.at_live);
        assert!((tl.pos_frac - 0.8).abs() < 1e-5, "got {}", tl.pos_frac);
        assert_eq!(tl.buf_start_frac, 0.0);

        // Con búfer parcial de 120 s dentro de la ventana de 300 s y retroceso de 60 s.
        let p_partial = Props {
            cache: Some((0.0, 120.0)),
            time_pos: Some(60.0),
            ..Props::default()
        };
        let tl_partial = compute_timeline(&p_partial, true, 5);
        assert!(!tl_partial.at_live);
        assert!((tl_partial.buf_start_frac - 0.6).abs() < 1e-5);
        assert!((tl_partial.pos_frac - 0.8).abs() < 1e-5);
    }

    #[test]
    fn live_timeline_click_before_buffer_clamps_to_buffer_start() {
        let p = Props {
            cache: Some((10.0, 40.0)),
            time_pos: Some(39.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
        // Ventana [-260, 40], búfer [10, 40] (desde frac 0.9 hasta 1.0).
        assert_eq!(tl.seek_target(0.2), 10.0);
        assert_eq!(tl.seek_target(0.0), 10.0);
        assert!((tl.seek_target(0.95) - 25.0).abs() < 1e-5);
        assert_eq!(tl.seek_target(1.0), 40.0);
    }

    #[test]
    fn vod_timeline_behavior_is_unchanged() {
        let p = Props {
            duration: Some(120.0),
            time_pos: Some(30.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, false, 5);
        assert_eq!(tl.lo, 0.0);
        assert_eq!(tl.hi, 120.0);
        assert_eq!(tl.buf_start_frac, 0.0);
        assert!((tl.pos_frac - 0.25).abs() < 1e-5);
        assert!(!tl.at_live);
        assert!((tl.seek_target(0.5) - 60.0).abs() < 1e-5);
    }

    #[test]
    fn live_timeline_without_cache_or_pos_is_empty() {
        let p = Props {
            cache: None,
            time_pos: Some(10.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
        assert!(tl.hi <= tl.lo);
        assert!(tl.at_live);
    }
}
