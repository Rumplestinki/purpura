//! Cuadro del buscador de la barra superior, como el de Twitch: campo con borde de acento al
//! enfocarlo y el botón de la lupa pegado a la derecha.

use eframe::egui::{self, Sense};

use super::style;

/// Alto del buscador.
const BOX_H: f32 = 32.0;
/// Ancho del botón de la lupa.
const BUTTON_W: f32 = 38.0;
/// Hueco a la izquierda del texto.
const TEXT_PAD: i8 = 10;

/// Lo que devuelve [`search_box`].
pub struct SearchBox {
    /// El cuadro de texto (todo el campo, no sólo la línea de texto).
    pub edit: egui::Response,
    /// El botón de la lupa.
    pub button: egui::Response,
    /// Rectángulo del conjunto, para colgar debajo una lista.
    pub frame: egui::Rect,
}

/// Buscador de `width` de ancho con el cuadro de texto `id`; si `keep_focus_on_escape`, Esc no
/// le quita el foco (lo usa la lista de sugerencias para cerrarse).
pub fn search_box(
    ui: &mut egui::Ui,
    text: &mut String,
    hint: &str,
    width: f32,
    id: egui::Id,
    keep_focus_on_escape: bool,
) -> SearchBox {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, BOX_H), Sense::hover());
    let split = rect.right() - BUTTON_W;
    let field = egui::Rect::from_min_max(rect.min, egui::pos2(split, rect.bottom()));
    let lupa = egui::Rect::from_min_max(egui::pos2(split, rect.top()), rect.max);
    let r = style::R_CONTROL;
    let left = egui::CornerRadius {
        nw: r,
        sw: r,
        ne: 0,
        se: 0,
    };
    ui.painter().rect_filled(field, left, style::input_bg());
    let button = search_button(ui, lupa, id.with("lupa"));
    let edit = search_text(ui, field, text, hint, id, keep_focus_on_escape);
    let color = if edit.has_focus() {
        style::accent()
    } else {
        style::border()
    };
    let stroke = egui::Stroke::new(1.0, color);
    ui.painter().vline(split, rect.y_range(), stroke);
    ui.painter()
        .rect_stroke(rect, r, stroke, egui::StrokeKind::Inside);
    SearchBox {
        edit,
        button,
        frame: rect,
    }
}

/// Lupa, con las esquinas de la derecha redondeadas.
fn search_button(ui: &egui::Ui, rect: egui::Rect, id: egui::Id) -> egui::Response {
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if resp.hovered() {
        style::hover()
    } else {
        style::panel_hi()
    };
    let r = style::R_CONTROL;
    let right = egui::CornerRadius {
        nw: 0,
        sw: 0,
        ne: r,
        se: r,
    };
    ui.painter().rect_filled(rect, right, fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "🔍\u{FE0E}",
        egui::FontId::proportional(14.0),
        style::TEXT,
    );
    resp.on_hover_text("Buscar")
}

/// Cuadro de texto sin fondo que ocupa todo `field` (un clic en cualquier punto del campo lo
/// enfoca), con el texto centrado en alto.
fn search_text(
    ui: &mut egui::Ui,
    field: egui::Rect,
    text: &mut String,
    hint: &str,
    id: egui::Id,
    keep_focus_on_escape: bool,
) -> egui::Response {
    let pad = egui::Margin::symmetric(TEXT_PAD, 0);
    let edit = egui::TextEdit::singleline(text)
        .id(id)
        .frame(egui::Frame::NONE.inner_margin(pad))
        .hint_text(hint)
        .desired_width(field.width())
        .min_size(field.size())
        .align(egui::Align2::LEFT_CENTER);
    let filter = edit.get_event_filter();
    let edit = edit.event_filter(egui::EventFilter {
        escape: filter.escape || keep_focus_on_escape,
        ..filter
    });
    ui.put(field, edit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_field_is_the_text_box_and_the_button_sits_on_its_right() {
        let ctx = egui::Context::default();
        let mut boxed = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut text = String::new();
            let id = egui::Id::unique("prueba_buscador");
            boxed = Some(search_box(ui, &mut text, "Buscar", 400.0, id, false));
        });
        out.textures_delta.clear();
        let b = boxed.expect("pintado");
        assert_eq!(b.frame.width(), 400.0);
        assert_eq!(b.frame.height(), BOX_H);
        assert_eq!(b.edit.rect.left(), b.frame.left(), "{:?}", b.edit.rect);
        assert_eq!(b.edit.rect.right(), b.button.rect.left());
        assert_eq!(b.edit.rect.height(), BOX_H, "todo el alto se puede pulsar");
        assert_eq!(b.button.rect.right(), b.frame.right());
        assert_eq!(b.button.rect.width(), BUTTON_W);
    }
}
