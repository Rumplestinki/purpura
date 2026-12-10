//! Menú «⋯» de la barra de controles: los controles que no caben en la barra, con su texto
//! y su atajo. Lo comparten la vista normal, la pantalla completa y el modo escucha (todas
//! dibujan la barra con `draw_controls`). También pone el estilo de las filas de los menús
//! de la franja de información («⋮»).

use eframe::egui::{self, Color32, RichText, Sense};

use super::layout::{Control, Controls};
use super::{controls, quality_menu, style, widgets};
use crate::config::REWIND_OFF_HINT;

/// Ancho del contenido del menú.
const MENU_W: f32 = 236.0;
/// Alto de cada fila.
const ROW_H: f32 = 28.0;
/// Separación entre el botón y el menú.
const MENU_GAP: f32 = 6.0;
/// Margen izquierdo del icono y del texto dentro de la fila.
const ICON_X: f32 = 10.0;
const LABEL_X: f32 = 34.0;
/// Ancho de la barra de volumen dentro del menú.
const MENU_VOLUME_W: f32 = 104.0;

/// Estado de los controles que puede necesitar su fila del menú.
pub(super) struct OverflowState {
    pub theater_on: bool,
    pub chat_shown: bool,
    pub chat_fits: bool,
    pub listening: bool,
    pub speed: Option<f64>,
    pub volume: f64,
    /// «Guardar clip» necesita el retroceso encendido.
    pub clip_enabled: bool,
}

/// Lo que se ha elegido en el menú.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum OverflowPick {
    /// Pulsar el control (modos de vista, clip).
    Press(Control),
    Skip(f64),
    Volume(f64),
    Speed(f64),
}

/// Fila de menú: icono, texto y, a la derecha, el atajo. `on` la marca como activa.
pub(super) fn menu_row(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    shortcut: &str,
    on: bool,
) -> egui::Response {
    let w = ui.available_width().max(MENU_W);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, ROW_H), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hovered = resp.hovered() && ui.is_enabled();
    let fill = if hovered {
        style::hover()
    } else if on {
        style::highlight_bg()
    } else {
        Color32::TRANSPARENT
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(style::R_TAG), fill);
    paint_row_texts(ui.painter(), rect, [icon, label, shortcut], on, hovered);
    resp
}

/// Icono, texto y atajo de una fila de menú.
fn paint_row_texts(
    painter: &egui::Painter,
    rect: egui::Rect,
    [icon, label, shortcut]: [&str; 3],
    on: bool,
    hovered: bool,
) {
    let y = rect.center().y;
    let text_color = if on || hovered {
        style::TEXT
    } else {
        style::TEXT_DIM
    };
    painter.text(
        egui::pos2(rect.left() + ICON_X, y),
        egui::Align2::LEFT_CENTER,
        icon,
        egui::FontId::proportional(14.0),
        if on { style::accent_soft() } else { text_color },
    );
    painter.text(
        egui::pos2(rect.left() + LABEL_X, y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        text_color,
    );
    painter.text(
        egui::pos2(rect.right() - ICON_X, y),
        egui::Align2::RIGHT_CENTER,
        shortcut,
        egui::FontId::proportional(12.0),
        style::TEXT_FAINT,
    );
}

fn show_overflow_popup<R>(
    popup: egui::Popup<'_>,
    ctx: &egui::Context,
    body: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    popup
        .align(egui::RectAlign::TOP_END)
        .align_alternatives(&[egui::RectAlign::BOTTOM_END])
        .gap(MENU_GAP)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(quality_menu::menu_popup_frame(ctx))
        .show(|ui| {
            ui.set_width(MENU_W);
            ui.spacing_mut().item_spacing.y = 2.0;
            body(ui)
        })
        .map(|r| r.inner)
}

/// Abre o cierra el menú `id` con los clics de `anchor` y lo dibuja encima, alineado a su
/// derecha (o debajo si arriba no cabe). Devuelve lo que devuelva `body`.
pub(super) fn popup<R>(
    anchor: &egui::Response,
    id: egui::Id,
    body: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    let was_open = egui::Popup::is_id_open(&anchor.ctx, id);
    let open_cmd = anchor
        .clicked()
        .then_some(egui::SetOpenCommand::Bool(!was_open));
    let p = egui::Popup::from_response(anchor)
        .id(id)
        .open_memory(open_cmd);
    show_overflow_popup(p, &anchor.ctx, body)
}

pub(super) fn popup_id(tile_idx: usize) -> egui::Id {
    egui::Id::unique(("menu_mas_controles", tile_idx))
}

pub(super) fn is_open(ctx: &egui::Context, tile_idx: usize) -> bool {
    egui::Popup::is_id_open(ctx, popup_id(tile_idx))
}

fn draw_overflow_body(
    ui: &mut egui::Ui,
    controls: Controls,
    state: &OverflowState,
) -> Option<OverflowPick> {
    ui.label(widgets::heading("Más controles", 13.5));
    ui.add_space(2.0);
    let mut pick = None;
    for c in controls.iter() {
        if let Some(p) = control_rows(ui, c, state) {
            pick = Some(p);
        }
    }
    pick
}

/// Botón «⋯» y su menú con `controls`. Sólo se llama si algún control no cabe.
pub(super) fn draw(
    ui: &mut egui::Ui,
    tile_idx: usize,
    controls: Controls,
    state: &OverflowState,
) -> Option<OverflowPick> {
    let id = popup_id(tile_idx);
    let open = egui::Popup::is_id_open(ui.ctx(), id);
    let anchor = ui
        .add(widgets::ghost_button("⋯", 16.0).selected(open))
        .on_hover_text("Más controles");
    popup(&anchor, id, |ui| draw_overflow_body(ui, controls, state)).flatten()
}

/// Menú «⋯» anclado a un rectángulo concreto (botón en la capa sobre el vídeo, que lo abre
/// con `Popup::open_id`). `open_memory(None)` lo mantiene abierto en la memoria de egui hasta
/// un clic fuera, Esc o elegir; sin él, egui lo cierra en el fotograma siguiente al de abrirse.
pub(super) fn draw_at_rect(
    ctx: &egui::Context,
    anchor_rect: egui::Rect,
    tile_idx: usize,
    controls: Controls,
    state: &OverflowState,
) -> Option<OverflowPick> {
    let id = popup_id(tile_idx);
    let p = egui::Popup::new(id, ctx.clone(), anchor_rect, egui::LayerId::background())
        .open_memory(None);
    show_overflow_popup(p, ctx, |ui| draw_overflow_body(ui, controls, state)).flatten()
}

/// Filas de un control. Los que cambian un valor (volumen, velocidad) dejan el menú abierto;
/// el resto lo cierran.
fn control_rows(ui: &mut egui::Ui, c: Control, s: &OverflowState) -> Option<OverflowPick> {
    match c {
        Control::Skip => skip_rows(ui),
        Control::Volume => volume_row(ui, s.volume),
        Control::Speed => s.speed.and_then(|v| speed_row(ui, v)),
        _ => {
            let (icon, label, key, on) = toggle_texts(c, s);
            let enabled = c != Control::Clip || s.clip_enabled;
            let mut resp = ui
                .add_enabled_ui(enabled, |ui| menu_row(ui, icon, label, key, on))
                .inner
                .on_disabled_hover_text(REWIND_OFF_HINT);
            if c == Control::Chat && !s.chat_fits {
                resp = resp.on_hover_text("La ventana es demasiado pequeña para el chat");
            }
            resp.clicked().then(|| {
                ui.close();
                OverflowPick::Press(c)
            })
        }
    }
}

/// Icono, texto, atajo y si está activo para los controles que se pulsan.
fn toggle_texts(c: Control, s: &OverflowState) -> (&'static str, &'static str, &'static str, bool) {
    match c {
        Control::Theater if s.theater_on => ("▭", "Salir del modo cine", "T", true),
        Control::Theater => ("▭", "Modo cine", "T", false),
        Control::Chat if s.chat_shown && s.chat_fits => ("💬\u{FE0E}", "Ocultar chat", "H", true),
        Control::Chat => ("💬\u{FE0E}", "Mostrar chat", "H", false),
        Control::Listen if s.listening => ("🎧\u{FE0E}", "Volver al vídeo", "A", true),
        Control::Listen => ("🎧\u{FE0E}", "Sólo audio", "A", false),
        Control::Pip => ("⧉", "Ventana flotante", "P", false),
        _ => ("🎬\u{FE0E}", "Guardar clip local", "C", false),
    }
}

fn skip_rows(ui: &mut egui::Ui) -> Option<OverflowPick> {
    let mut pick = None;
    for (icon, label, key, secs) in [
        ("⏪\u{FE0E}", "Retroceder 10 s", "←", -10.0),
        ("⏩\u{FE0E}", "Avanzar 10 s", "→", 10.0),
    ] {
        if menu_row(ui, icon, label, key, false).clicked() {
            pick = Some(OverflowPick::Skip(secs));
        }
    }
    pick
}

/// Volumen: texto, barra y porcentaje en la misma fila; el menú sigue abierto al moverla.
fn volume_row(ui: &mut egui::Ui, volume: f64) -> Option<OverflowPick> {
    let mut vol = volume;
    let changed = ui
        .horizontal(|ui| {
            ui.set_height(ROW_H);
            ui.add_space(ICON_X - ui.spacing().item_spacing.x.min(ICON_X));
            ui.label(
                RichText::new("🔊\u{FE0E}")
                    .size(14.0)
                    .color(style::TEXT_DIM),
            );
            ui.label(RichText::new("Volumen").size(13.0).color(style::TEXT_DIM));
            let slider = widgets::mini_slider(ui, &mut vol, 0.0..=130.0, MENU_VOLUME_W);
            ui.label(widgets::faint(format!("{vol:.0} %")).size(12.0));
            slider.on_hover_text("Volumen (↑ ↓)").changed()
        })
        .inner;
    changed.then_some(OverflowPick::Volume(vol))
}

/// Velocidad: clic para la siguiente, clic derecho para volver a 1×; el menú sigue abierto.
fn speed_row(ui: &mut egui::Ui, speed: f64) -> Option<OverflowPick> {
    let label = format!("Velocidad: {}", controls::speed_label(speed));
    let resp = menu_row(ui, "⏱", &label, "", speed != 1.0)
        .on_hover_text("Clic para cambiar, clic derecho para volver a 1×");
    if resp.clicked() {
        Some(OverflowPick::Speed(controls::next_speed(speed)))
    } else if resp.secondary_clicked() {
        Some(OverflowPick::Speed(1.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> OverflowState {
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

    #[test]
    fn toggle_rows_name_the_action_and_its_shortcut() {
        let s = state();
        assert_eq!(toggle_texts(Control::Theater, &s).1, "Modo cine");
        assert_eq!(toggle_texts(Control::Chat, &s).1, "Ocultar chat");
        let s = OverflowState {
            theater_on: true,
            chat_shown: false,
            listening: true,
            ..state()
        };
        assert_eq!(
            toggle_texts(Control::Theater, &s),
            ("▭", "Salir del modo cine", "T", true)
        );
        assert_eq!(toggle_texts(Control::Chat, &s).1, "Mostrar chat");
        assert_eq!(toggle_texts(Control::Listen, &s).1, "Volver al vídeo");
        assert_eq!(toggle_texts(Control::Clip, &s).2, "C");
        assert_eq!(toggle_texts(Control::Pip, &s).2, "P");
    }
}
