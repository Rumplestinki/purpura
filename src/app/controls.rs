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

/// Límites y posición de la línea de tiempo: en directo, el búfer de retroceso.
fn timeline(p: &Props, live: bool) -> (f64, f64, f64) {
    if live {
        match (p.cache, p.time_pos) {
            (Some((s, e)), Some(x)) => (s, e, x),
            _ => (0.0, 0.0, 0.0),
        }
    } else {
        (0.0, p.duration.unwrap_or(0.0), p.time_pos.unwrap_or(0.0))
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

        let (lo, hi, pos) = if bar.active {
            timeline(&bar.props, bar.live)
        } else {
            (0.0, 0.0, 0.0)
        };
        seek_bar(ui, &bar, lo, hi, pos, &mut act);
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
                left_group(ui, &bar, lo, hi, pos, &mut act);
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

fn seek_bar(ui: &mut egui::Ui, bar: &Bar, lo: f64, hi: f64, pos: f64, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SEEK_H),
        Sense::click_and_drag(),
    );
    let grow = ui.ctx().animate_bool_with_time(
        resp.id.with("grow"),
        resp.hovered() || resp.dragged(),
        0.1,
    );
    let painter = ui.painter();
    // Margen para que el tirador no se salga por los lados.
    let track = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2((rect.width() - 14.0).max(8.0), 3.0 + 3.0 * grow),
    );
    painter.rect_filled(track, 3, style::panel_hi());
    if hi <= lo {
        return;
    }
    let frac = ((pos - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
    let filled = egui::Rect::from_min_max(
        track.min,
        egui::pos2(track.left() + track.width() * frac, track.bottom()),
    );
    painter.rect_filled(filled, 3, style::accent());
    painter.circle_filled(
        egui::pos2(filled.right(), track.center().y),
        3.0 + 3.5 * grow,
        Color32::WHITE,
    );
    let at =
        |x: f32| lo + f64::from(((x - track.left()) / track.width()).clamp(0.0, 1.0)) * (hi - lo);
    if let Some(ptr) = resp.interact_pointer_pos()
        && (resp.clicked() || resp.drag_stopped())
    {
        let target = at(ptr.x);
        act.push(Box::new(move |a| a.seek_absolute(idx, target)));
    }
    if resp.hovered()
        && let Some(ptr) = resp.hover_pos()
    {
        let t = at(ptr.x);
        let tip = if bar.live {
            format!("-{}", widgets::clock((hi - t).max(0.0)))
        } else {
            widgets::clock(t)
        };
        resp.on_hover_text_at_pointer(tip);
    }
}

fn left_group(ui: &mut egui::Ui, bar: &Bar, lo: f64, hi: f64, pos: f64, act: &mut Vec<Deferred>) {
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
        let behind = (hi - pos).max(0.0);
        let at_live = hi <= 0.0 || behind < 6.0;
        let txt = if at_live {
            RichText::new("● EN DIRECTO").color(style::LIVE)
        } else {
            RichText::new(format!("-{}", widgets::clock(behind))).color(style::WARN)
        };
        let hint = if at_live {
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
        let _ = lo;
        ui.label(
            widgets::dim(format!("{} / {}", widgets::clock(pos), widgets::clock(hi))).size(12.5),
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
}
