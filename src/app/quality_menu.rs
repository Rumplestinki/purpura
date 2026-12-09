//! Menú vertical desplegable de calidad: el del ⚙ de la barra de controles del reproductor y
//! el de la cabecera de cada recuadro del mosaico (una opción por fila, como en Twitch).

use eframe::egui::{self, Color32, Sense};

use super::{modes, style, widgets};
use crate::streamlink;

/// Calidad automática por defecto de Streamlink.
pub(super) const BEST_QUALITY: &str = "best";
/// Alias de Streamlink para la calidad más baja, con el que acaba la cadena de respaldo.
const WORST_QUALITY: &str = "worst";

/// Ancho del contenido del menú vertical de calidad (puntos).
const QUALITY_MENU_W: f32 = 220.0;
/// Separación entre el botón de calidad y el menú emergente (puntos).
const QUALITY_MENU_GAP: f32 = 6.0;
/// Margen interior del marco del menú (puntos).
const QUALITY_MENU_PAD: i8 = 8;
/// Hueco que el menú deja libre respecto al borde del área de contenido hacia el que se abre.
const QUALITY_MENU_EDGE_MARGIN: f32 = 8.0;
/// Alto de cada fila clicable del menú de calidad (puntos).
const QUALITY_ROW_H: f32 = 26.0;
/// Separación vertical entre filas del menú (puntos).
const QUALITY_ROW_GAP: f32 = 2.0;
/// Alto mínimo de la lista con desplazamiento en ventanas muy bajas: dos filas (puntos).
const QUALITY_LIST_MIN_H: f32 = QUALITY_ROW_H * 2.0 + QUALITY_ROW_GAP;
/// Tamaño tipográfico del título del menú.
const QUALITY_HEADING_SIZE: f32 = 13.5;
/// Espacio debajo del título antes de las opciones.
const QUALITY_HEADING_GAP: f32 = 4.0;
/// Desplazamiento horizontal de la marca «✓» dentro de la fila.
const QUALITY_CHECK_X: f32 = 10.0;
/// Desplazamiento horizontal de la etiqueta de calidad dentro de la fila.
const QUALITY_LABEL_X: f32 = 26.0;
/// Tamaño tipográfico de la explicación bajo «Automática» en el menú de un recuadro.
const AUTO_NOTE_SIZE: f32 = 11.5;
/// Espacio bajo la explicación de «Automática», antes de las calidades.
const AUTO_NOTE_GAP: f32 = 4.0;
/// Espacio antes del separador de la sección «Calidad de los demás».
const OTHERS_SECTION_GAP: f32 = 6.0;
/// Qué hace «Automática» en el mosaico.
pub(super) const AUTO_NOTE: &str = "En el mosaico, el directo principal usa tu calidad \
     preferida y los demás la de “Calidad de los demás”.";
/// Calidades para recuadros pequeños, de mayor a menor: las que ofrece «Calidad de los demás»
/// y las de un recuadro mientras no se conocen las de su directo.
pub(super) const SMALL_QUALITIES: [&str; 5] = ["720p60", "720p30", "480p", "360p", "160p"];

/// Dónde está el botón que abre el menú, y con ello hacia dónde se abre y qué ofrece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuPlace {
    /// ⚙ de la barra de controles, abajo: se abre hacia arriba. «Automática (mejor)» es la
    /// mejor calidad y, con una calidad manual en un directo, «Automática» la quita.
    Bar,
    /// Cabecera de un recuadro del mosaico: se abre hacia donde haya más sitio, con
    /// «Automática» (la regla del principal y los demás) y las calidades de ese directo, de
    /// mayor a menor.
    Tile,
}

/// Datos de entrada para dibujar el menú vertical de calidad de un reproductor.
#[derive(Clone, Copy)]
pub(super) struct QualityMenu<'a> {
    pub tile_idx: usize,
    pub qualities: &'a [String],
    /// Calidad que suena ahora.
    pub current: &'a str,
    /// Calidad fijada a mano, si la hay.
    pub manual: Option<&'a str>,
    pub is_live: bool,
    pub place: MenuPlace,
    /// «Calidad de los demás» del mosaico, que sólo lleva el menú de un recuadro: el principal
    /// (modo principal) o el seleccionado (cuadrícula).
    pub others: Option<&'a str>,
}

/// Resultado de dibujar el menú vertical de calidad en un fotograma.
pub(super) struct QualityMenuOutput {
    pub action: Option<QualityMenuAction>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub rect: Option<egui::Rect>,
    /// Rectángulo de la última opción de la lista (la última de «Calidad de los demás» si la
    /// hay), en la posición que ocupa aunque el desplazamiento la deje fuera de la vista.
    #[cfg_attr(not(test), allow(dead_code))]
    pub last_row: Option<egui::Rect>,
    /// Parte visible de la lista de opciones (el recorte del `ScrollArea`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub list_visible: Option<egui::Rect>,
}

/// Acción disparada desde el menú vertical de calidad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QualityMenuAction {
    /// Volver a la calidad automática.
    Auto,
    /// Fijar esta calidad.
    Set(String),
    /// Nueva «Calidad de los demás» del mosaico.
    SetOthers(&'static str),
}

/// Identificador estable del menú de calidad de `tile_idx` (independiente del layout del botón).
pub(super) fn popup_id(tile_idx: usize) -> egui::Id {
    egui::Id::unique(("menu_calidad", tile_idx))
}

/// Indica si el menú vertical de calidad de `tile_idx` está abierto en egui.
pub(super) fn is_open(ctx: &egui::Context, tile_idx: usize) -> bool {
    egui::Popup::is_id_open(ctx, popup_id(tile_idx))
}

/// Cierra el menú vertical de calidad de `tile_idx` si estuviera abierto.
pub(super) fn close(ctx: &egui::Context, tile_idx: usize) {
    egui::Popup::close_id(ctx, popup_id(tile_idx));
}

fn format_quality_label(q: &str, full_auto: bool) -> String {
    match q {
        BEST_QUALITY if full_auto => "Automática (mejor)".into(),
        BEST_QUALITY => "Auto".into(),
        modes::AUDIO_ONLY => "Sólo audio".into(),
        _ if full_auto => q.to_string(),
        _ => q.split(',').next().unwrap_or("").to_string(),
    }
}

/// Etiqueta compacta para el botón de calidad o la cabecera del mosaico.
pub(super) fn quality_label(q: &str) -> String {
    format_quality_label(q, false)
}

/// Etiqueta completa de una calidad dentro del menú vertical desplegable.
fn quality_option_label(q: &str) -> String {
    format_quality_label(q, true)
}

/// Calidad que se ve al pedir `requested` a una fuente con `qualities`: la misma regla con la
/// que se le pide a Streamlink (`streamlink::quality_fallbacks`), la primera de esa cadena que
/// exista, con «best» la más alta y «worst» la más baja. Sin calidades conocidas, la pedida.
pub(super) fn seen_quality<'a>(requested: &'a str, qualities: &'a [String]) -> &'a str {
    if qualities.is_empty() {
        return requested;
    }
    let chain = streamlink::quality_fallbacks(requested);
    chain
        .split(',')
        .map(str::trim)
        .find_map(|q| match q {
            BEST_QUALITY => ranked_end(qualities, true),
            WORST_QUALITY => ranked_end(qualities, false),
            _ => qualities.iter().find(|have| have.as_str() == q),
        })
        .map_or(requested, String::as_str)
}

/// La calidad de vídeo más alta (`best`) o más baja de `qualities`; «Sólo audio» sólo si no
/// hay ninguna de vídeo, como los alias «best» y «worst» de Streamlink.
fn ranked_end(qualities: &[String], best: bool) -> Option<&String> {
    let video = qualities
        .iter()
        .filter(|q| streamlink::quality_rank(q).0 > 0);
    let pick = if best {
        video.max_by_key(|q| streamlink::quality_rank(q))
    } else {
        video.min_by_key(|q| streamlink::quality_rank(q))
    };
    pick.or_else(|| qualities.first())
}

/// Etiqueta del botón de calidad: la calidad que se ve (`seen_quality`), no la pedida.
pub(super) fn seen_quality_label(requested: &str, qualities: &[String]) -> String {
    quality_label(seen_quality(requested, qualities))
}

/// Opción con «✓» en una lista que empieza por «Automática (mejor)»: esa si se pidió «best» y,
/// si no, la calidad que se ve.
fn marked_option<'a>(requested: &'a str, qualities: &'a [String]) -> &'a str {
    if requested == BEST_QUALITY {
        requested
    } else {
        seen_quality(requested, qualities)
    }
}

/// Opciones del menú de la barra: `BEST_QUALITY` primero seguida de las disponibles.
fn quality_options(qualities: &[String]) -> Vec<String> {
    let mut options = Vec::with_capacity(qualities.len() + 1);
    options.push(BEST_QUALITY.to_string());
    for q in qualities {
        if q != BEST_QUALITY {
            options.push(q.clone());
        }
    }
    options
}

/// Opciones de un directo en el menú de su recuadro: sus calidades de mayor a menor, sin
/// «best» ni «Sólo audio» (eso es el modo escucha); mientras no se conocen, unas genéricas.
fn tile_options(qualities: &[String]) -> Vec<String> {
    let known: Vec<String> = qualities
        .iter()
        .filter(|q| q.as_str() != BEST_QUALITY && q.as_str() != modes::AUDIO_ONLY)
        .cloned()
        .collect();
    if known.is_empty() {
        SMALL_QUALITIES.iter().map(|q| (*q).to_string()).collect()
    } else {
        known
    }
}

/// Fila clicable del menú vertical de calidad con marca «✓» en la selección actual.
fn quality_menu_row(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let w = ui.available_width().max(QUALITY_MENU_W);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, QUALITY_ROW_H), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let fill = if resp.hovered() {
        style::hover()
    } else if selected {
        style::highlight_bg()
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(style::R_TAG), fill);
    }
    paint_row_text(ui.painter(), rect, label, selected, resp.hovered());
    resp
}

fn paint_row_text(
    painter: &egui::Painter,
    rect: egui::Rect,
    label: &str,
    selected: bool,
    hovered: bool,
) {
    if selected {
        painter.text(
            egui::pos2(rect.left() + QUALITY_CHECK_X, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "✓",
            style::bold_font(12.5),
            style::accent_soft(),
        );
    }
    let font = if selected {
        style::bold_font(13.0)
    } else {
        egui::FontId::proportional(13.0)
    };
    let color = if selected || hovered {
        style::TEXT
    } else {
        style::TEXT_DIM
    };
    painter.text(
        egui::pos2(rect.left() + QUALITY_LABEL_X, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        color,
    );
}

/// Una fila por opción; la que coincide con `selected` lleva «✓». Devuelve la última fila.
fn draw_option_rows(
    ui: &mut egui::Ui,
    options: Vec<String>,
    selected: Option<&str>,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    let mut last = None;
    for q in options {
        let label = quality_option_label(&q);
        let resp = quality_menu_row(ui, &label, selected == Some(q.as_str()));
        last = Some(resp.rect);
        if resp.clicked() {
            *action = Some(QualityMenuAction::Set(q));
            ui.close();
        }
    }
    last
}

/// Fila «Automática»; `on` si es la que está en uso.
fn draw_auto_row(
    ui: &mut egui::Ui,
    on: bool,
    action: &mut Option<QualityMenuAction>,
) -> egui::Response {
    let resp = quality_menu_row(ui, "Automática", on);
    if resp.clicked() {
        *action = Some(QualityMenuAction::Auto);
        ui.close();
    }
    resp
}

/// Lista del menú de la barra: las calidades (la mejor como «Automática (mejor)») y, con una
/// calidad manual en un directo, «Automática» al final. Devuelve la última fila.
fn draw_bar_list(
    ui: &mut egui::Ui,
    menu: &QualityMenu<'_>,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    let options = quality_options(menu.qualities);
    let marked = marked_option(menu.current, menu.qualities);
    let last = draw_option_rows(ui, options, Some(marked), action);
    if menu.manual.is_none() || !menu.is_live {
        return last;
    }
    let auto = draw_auto_row(ui, false, action)
        .on_hover_text("Quitar la calidad fijada y volver a la automática");
    Some(auto.rect)
}

/// Lista del menú de un recuadro del mosaico: sus calidades y, en uno solo, «Calidad de los
/// demás». Devuelve la última fila.
fn draw_tile_list(
    ui: &mut egui::Ui,
    menu: &QualityMenu<'_>,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    let last = draw_tile_qualities(ui, menu, action);
    match menu.others {
        Some(others) => draw_others_section(ui, others, action),
        None => last,
    }
}

/// En un directo, «Automática» con su regla y sus calidades; en un vídeo, las mismas opciones
/// que en la barra. La marca va en «Automática» si no hay calidad fijada a mano y, si no, en
/// la que se ve. Devuelve la última fila.
fn draw_tile_qualities(
    ui: &mut egui::Ui,
    menu: &QualityMenu<'_>,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    if !menu.is_live {
        let selected = marked_option(menu.current, menu.qualities);
        return draw_option_rows(ui, quality_options(menu.qualities), Some(selected), action);
    }
    let auto = draw_auto_row(ui, menu.manual.is_none(), action);
    auto_note(ui);
    let marked = menu
        .manual
        .map(|_| seen_quality(menu.current, menu.qualities));
    draw_option_rows(ui, tile_options(menu.qualities), marked, action).or(Some(auto.rect))
}

/// Sección «Calidad de los demás»: una fila por calidad, con «✓» en la de ahora. Devuelve la
/// última fila.
fn draw_others_section(
    ui: &mut egui::Ui,
    others: &str,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    ui.add_space(OTHERS_SECTION_GAP);
    ui.separator();
    ui.label(widgets::overline("CALIDAD DE LOS DEMÁS"))
        .on_hover_text("Calidad de los directos que no son el principal (también en Ajustes)");
    let mut last = None;
    for q in SMALL_QUALITIES {
        let resp = quality_menu_row(ui, q, q == others);
        last = Some(resp.rect);
        if resp.clicked() {
            *action = Some(QualityMenuAction::SetOthers(q));
            ui.close();
        }
    }
    last
}

/// Explicación de «Automática» en el mosaico, bajo su fila y alineada con las etiquetas.
fn auto_note(ui: &mut egui::Ui) {
    let wrap = QUALITY_MENU_W - QUALITY_LABEL_X - QUALITY_CHECK_X;
    let font = egui::FontId::proportional(AUTO_NOTE_SIZE);
    let galley = ui
        .painter()
        .layout(AUTO_NOTE.to_owned(), font, style::TEXT_DIM, wrap);
    let size = egui::vec2(QUALITY_MENU_W, galley.size().y + AUTO_NOTE_GAP);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let pos = egui::pos2(rect.left() + QUALITY_LABEL_X, rect.top());
    ui.painter().galley(pos, galley, style::TEXT_DIM);
}

pub(super) fn menu_popup_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::border_hi()))
        .corner_radius(style::R_CARD)
        .shadow(ctx.global_style().visuals.popup_shadow)
        .inner_margin(egui::Margin::same(QUALITY_MENU_PAD))
}

/// Dibuja el menú vertical de calidad junto al botón `anchor`, que lo abre y lo cierra.
pub(super) fn draw(anchor: &egui::Response, menu: QualityMenu<'_>) -> QualityMenuOutput {
    let ctx = anchor.ctx.clone();
    let id = popup_id(menu.tile_idx);
    let was_open = egui::Popup::is_id_open(&ctx, id);
    // Usar `Bool(!was_open)` en vez de `Toggle` marca `just_opened = true` al reabrir
    // justo en el fotograma siguiente a un cierre con Esc y permite alternar al pulsar.
    let open_cmd = anchor
        .clicked()
        .then_some(egui::SetOpenCommand::Bool(!was_open));
    let popup = egui::Popup::from_response(anchor)
        .id(id)
        .open_memory(open_cmd);
    show_popup(popup, &ctx, anchor.rect, menu)
}

/// Dibuja el menú de la barra encima de un rectángulo concreto: el ⚙ de la capa de controles
/// sobre el vídeo, que es otra ventana y abre el menú con `Popup::open_id`.
///
/// `open_memory(None)` mantiene el menú abierto en la memoria de egui en cada fotograma
/// (`keep_popup_open`) y lo cierra con un clic fuera, Esc o al elegir. Sin él, egui lo da por
/// abandonado y lo cierra en el fotograma siguiente al de abrirse.
pub(super) fn draw_at_rect(
    ctx: &egui::Context,
    anchor_rect: egui::Rect,
    menu: QualityMenu<'_>,
) -> QualityMenuOutput {
    let id = popup_id(menu.tile_idx);
    let popup = egui::Popup::new(id, ctx.clone(), anchor_rect, egui::LayerId::background())
        .open_memory(None);
    show_popup(popup, ctx, anchor_rect, menu)
}

fn show_popup(
    popup: egui::Popup<'_>,
    ctx: &egui::Context,
    anchor: egui::Rect,
    menu: QualityMenu<'_>,
) -> QualityMenuOutput {
    let id = popup_id(menu.tile_idx);
    let mut action: Option<QualityMenuAction> = None;
    let frame = menu_popup_frame(ctx);
    let (up, room) = menu_side(menu.place, anchor, ctx.content_rect());
    let room = room - frame.total_margin().sum().y;
    let align = if up {
        egui::RectAlign::TOP_END
    } else {
        egui::RectAlign::BOTTOM_END
    };

    let resp = popup
        .align(align)
        .gap(QUALITY_MENU_GAP)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(frame)
        .show(|ui| draw_menu_body(ui, id, &menu, room, &mut action));

    let (last_row, list_visible) = resp
        .as_ref()
        .map_or((None, None), |r| (r.inner.0, Some(r.inner.1)));
    QualityMenuOutput {
        action,
        rect: resp.map(|r| r.response.rect),
        last_row,
        list_visible,
    }
}

/// Hacia dónde se abre el menú (`true`: hacia arriba) y el alto que puede ocupar (marco
/// incluido) entre el botón y ese borde del área de contenido, sin salirse. El de la barra
/// siempre sube; el de un recuadro va hacia donde haya más sitio.
fn menu_side(place: MenuPlace, anchor: egui::Rect, content: egui::Rect) -> (bool, f32) {
    let margin = QUALITY_MENU_GAP + QUALITY_MENU_EDGE_MARGIN;
    let above = (anchor.top() - content.top() - margin).max(0.0);
    let below = (content.bottom() - anchor.bottom() - margin).max(0.0);
    match place {
        MenuPlace::Bar => (true, above),
        MenuPlace::Tile if below >= above => (false, below),
        MenuPlace::Tile => (true, above),
    }
}

/// Contenido del menú: título y lista. `room` es el alto disponible dentro del marco.
///
/// El `Area` del `Popup` limita su contenido al tamaño del fotograma anterior (y en la pasada
/// de medida, a `default_area_size`), así que el `ScrollArea` no puede tomar su alto de lo que
/// queda libre: se le fija con `min_scrolled_height` el alto real que cabe junto al botón,
/// y sólo se encoge si la lista es más corta. Devuelve la última fila y la parte visible.
fn draw_menu_body(
    ui: &mut egui::Ui,
    id: egui::Id,
    menu: &QualityMenu<'_>,
    room: f32,
    action: &mut Option<QualityMenuAction>,
) -> (Option<egui::Rect>, egui::Rect) {
    ui.set_width(QUALITY_MENU_W);
    ui.spacing_mut().item_spacing.y = QUALITY_ROW_GAP;
    let top = ui.cursor().top();
    ui.label(widgets::heading("Calidad", QUALITY_HEADING_SIZE));
    ui.add_space(QUALITY_HEADING_GAP);
    let list_h = (room - (ui.cursor().top() - top)).max(QUALITY_LIST_MIN_H);
    let list = egui::ScrollArea::vertical()
        .id_salt(("quality_list", id))
        .max_height(list_h)
        .min_scrolled_height(list_h)
        .show(ui, |ui| draw_menu_list(ui, menu, action));
    (list.inner, list.inner_rect)
}

/// Lista del menú según dónde esté su botón. Devuelve el rectángulo de la última fila.
fn draw_menu_list(
    ui: &mut egui::Ui,
    menu: &QualityMenu<'_>,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    ui.set_width(QUALITY_MENU_W);
    ui.spacing_mut().item_spacing.y = QUALITY_ROW_GAP;
    match menu.place {
        MenuPlace::Bar => draw_bar_list(ui, menu, action),
        MenuPlace::Tile => draw_tile_list(ui, menu, action),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click_events(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn input(time: f64, size: egui::Vec2, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
            time: Some(time),
            events,
            ..Default::default()
        }
    }

    fn repaint_delay(out: &egui::FullOutput) -> std::time::Duration {
        out.viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay
    }

    /// Menú de la barra de un directo en automática con `qualities`.
    fn bar_menu<'a>(qualities: &'a [String], current: &'a str) -> QualityMenu<'a> {
        QualityMenu {
            tile_idx: 0,
            qualities,
            current,
            manual: None,
            is_live: true,
            place: MenuPlace::Bar,
            others: None,
        }
    }

    /// Un fotograma con el botón «⚙ Auto» en una barra abajo, como la barra de controles.
    fn run_menu_frame(
        ctx: &egui::Context,
        time: f64,
        size: egui::Vec2,
        events: Vec<egui::Event>,
        qualities: &[String],
    ) -> (egui::Rect, bool, QualityMenuOutput, std::time::Duration) {
        let mut btn_rect = egui::Rect::NOTHING;
        let mut menu_out = empty_output();
        let mut out = ctx.run_ui(input(time, size, events), |ui| {
            egui::Panel::bottom("test_bar").show(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let resp = ui.button("⚙ Auto");
                    btn_rect = resp.rect;
                    menu_out = draw(&resp, bar_menu(qualities, BEST_QUALITY));
                });
            });
        });
        out.textures_delta.clear();
        (btn_rect, is_open(ctx, 0), menu_out, repaint_delay(&out))
    }

    fn empty_output() -> QualityMenuOutput {
        QualityMenuOutput {
            action: None,
            rect: None,
            last_row: None,
            list_visible: None,
        }
    }

    /// Calidades que ofrece un directo de Twitch como el de xqc, como las deja `sort_qualities`.
    fn twitch_qualities() -> Vec<String> {
        [
            "1080p60",
            "720p60",
            "480p30",
            "360p30",
            "160p30",
            "audio_only",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }

    /// Contexto con el estilo real de la app (fuentes, espaciados y duración de animaciones).
    fn app_styled_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        style::apply(&ctx, &crate::config::Config::default());
        ctx
    }

    /// Qué menú se abre: dónde está su botón y, en un recuadro, si lleva «Calidad de los demás».
    #[derive(Clone, Copy)]
    struct Kind {
        place: MenuPlace,
        others: Option<&'static str>,
    }

    const BAR: Kind = Kind {
        place: MenuPlace::Bar,
        others: None,
    };
    const TILE: Kind = Kind {
        place: MenuPlace::Tile,
        others: None,
    };
    const TILE_WITH_OTHERS: Kind = Kind {
        place: MenuPlace::Tile,
        others: Some("480p"),
    };

    /// Un fotograma con el botón de calidad en `btn` (su sitio real) y el menú de `kind`.
    fn run_menu_at(
        ctx: &egui::Context,
        time: f64,
        size: egui::Vec2,
        btn: egui::Rect,
        events: Vec<egui::Event>,
        kind: Kind,
    ) -> (QualityMenuOutput, egui::FullOutput) {
        let qualities = twitch_qualities();
        let menu = QualityMenu {
            place: kind.place,
            others: kind.others,
            ..bar_menu(&qualities, BEST_QUALITY)
        };
        run_menu_with(ctx, time, size, btn, events, menu)
    }

    /// Un fotograma con el botón de calidad en `btn` y el menú `menu`.
    fn run_menu_with(
        ctx: &egui::Context,
        time: f64,
        size: egui::Vec2,
        btn: egui::Rect,
        events: Vec<egui::Event>,
        menu: QualityMenu<'_>,
    ) -> (QualityMenuOutput, egui::FullOutput) {
        let mut menu_out = empty_output();
        let mut out = ctx.run_ui(input(time, size, events), |ui| {
            let resp = ui.put(btn, egui::Button::new("⚙ Auto"));
            menu_out = draw(&resp, menu);
        });
        out.textures_delta.clear();
        (menu_out, out)
    }

    /// Abre el menú de `kind` con un clic y deja pasar varios fotogramas (pasada de medida
    /// del `Popup`, colocación y fundido). Devuelve la salida del último.
    fn open_menu_at(
        ctx: &egui::Context,
        size: egui::Vec2,
        btn: egui::Rect,
        kind: Kind,
    ) -> (QualityMenuOutput, egui::FullOutput) {
        let qualities = twitch_qualities();
        let menu = QualityMenu {
            place: kind.place,
            others: kind.others,
            ..bar_menu(&qualities, BEST_QUALITY)
        };
        open_menu_with(ctx, size, btn, menu)
    }

    /// Abre `menu` con un clic en `btn` y deja pasar varios fotogramas, como `open_menu_at`.
    fn open_menu_with(
        ctx: &egui::Context,
        size: egui::Vec2,
        btn: egui::Rect,
        menu: QualityMenu<'_>,
    ) -> (QualityMenuOutput, egui::FullOutput) {
        let _ = run_menu_with(ctx, 0.0, size, btn, vec![], menu);
        let _ = run_menu_with(ctx, 0.1, size, btn, click_events(btn.center()), menu);
        for t in [0.15, 0.2, 0.6, 1.2] {
            let _ = run_menu_with(ctx, t, size, btn, vec![], menu);
        }
        assert!(is_open(ctx, 0), "el clic debe abrir el menú");
        run_menu_with(ctx, 2.0, size, btn, vec![], menu)
    }

    /// Botón «⚙ Auto» donde lo pone la app a 1600×900 (área cliente 1584×861) con un solo
    /// directo: abajo, a la derecha de la barra de controles.
    fn real_button_1600() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(938.0, 769.0), egui::vec2(56.0, 28.0))
    }

    /// Botón de calidad de la cabecera del recuadro de arriba a la derecha de un mosaico de 4
    /// a 1600×900: arriba del todo, junto a los botones de la cabecera.
    fn real_header_button_1600() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(1012.0, 63.0), egui::vec2(66.0, 20.0))
    }

    /// El mismo botón en un recuadro de la fila de abajo: a media altura de la ventana.
    fn lower_header_button_1600() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(1012.0, 450.0), egui::vec2(66.0, 20.0))
    }

    fn assert_list_whole(out: &QualityMenuOutput, case: &str) -> egui::Rect {
        let menu = out.rect.expect("rectángulo del menú");
        let last = out.last_row.expect("última fila");
        let visible = out.list_visible.expect("parte visible de la lista");
        assert!(
            visible.contains_rect(last) && menu.contains_rect(last),
            "{case}: la última opción {last:?} debe verse entera dentro de la lista visible \
             {visible:?} y del menú {menu:?}"
        );
        menu
    }

    #[test]
    fn bar_menu_shows_every_option_above_the_button_at_real_size() {
        let size = egui::vec2(1584.0, 861.0);
        let btn = real_button_1600();
        let ctx = app_styled_ctx();
        let (out, full) = open_menu_at(&ctx, size, btn, BAR);
        let menu = assert_list_whole(&out, "un solo directo");
        assert!(
            menu.bottom() <= btn.top() + 1.0,
            "{menu:?} encima de {btn:?}"
        );
        assert!(menu.top() >= 0.0, "el menú {menu:?} se sale por arriba");
        assert_eq!(
            repaint_delay(&full),
            std::time::Duration::MAX,
            "con el menú abierto y quieto no debe haber repintados"
        );
    }

    /// Textos pintados en un fotograma.
    fn painted_texts(out: &egui::FullOutput) -> Vec<String> {
        out.shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn tile_menu_opens_below_the_header_button_with_the_rule_and_no_others_section() {
        let size = egui::vec2(1584.0, 861.0);
        let btn = real_header_button_1600();
        let ctx = app_styled_ctx();
        let (out, full) = open_menu_at(&ctx, size, btn, TILE);
        let menu = assert_list_whole(&out, "recuadro del mosaico");
        assert!(
            menu.top() >= btn.bottom() - 1.0,
            "{menu:?} debajo de {btn:?}"
        );
        assert!(
            menu.bottom() <= size.y,
            "el menú {menu:?} se sale por abajo"
        );
        assert_eq!(repaint_delay(&full), std::time::Duration::MAX);

        let texts = painted_texts(&full);
        assert!(
            texts.iter().any(|t| t == "Automática"),
            "debe ofrecer «Automática»: {texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.replace('\n', " ").contains("Calidad de los demás")),
            "bajo «Automática» va la regla del principal y los demás: {texts:?}"
        );
        let others = ["CALIDAD DE LOS DEMÁS", "Los demás del mosaico", "480p"];
        for gone in others
            .into_iter()
            .chain(["Automática (mejor)", "Sólo audio"])
        {
            assert!(
                !texts.iter().any(|t| t == gone),
                "el menú de un recuadro no debe ofrecer «{gone}»: {texts:?}"
            );
        }
    }

    /// Botón de calidad en un área cliente de `size`, igual de cerca del borde de abajo que a
    /// 1600×900 (92 puntos entre su borde superior y el final de la ventana).
    fn button_near_bottom(size: egui::Vec2) -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(700.0, size.y - 92.0), egui::vec2(56.0, 28.0))
    }

    #[test]
    fn bar_menu_scrolls_only_when_it_does_not_fit_and_stays_inside_window() {
        // 1280×460 de ventana (1264×421 de área cliente): todavía cabe entero.
        let size = egui::vec2(1264.0, 421.0);
        let btn = button_near_bottom(size);
        let ctx = app_styled_ctx();
        let (out, _) = open_menu_at(&ctx, size, btn, BAR);
        let menu = assert_list_whole(&out, "ventana de 1280×460");
        assert!(menu.bottom() <= btn.top() + 1.0);

        // 1280×340 de ventana (1264×301): no cabe, así que la lista se desplaza dentro.
        let size = egui::vec2(1264.0, 301.0);
        let btn = button_near_bottom(size);
        let ctx = app_styled_ctx();
        let (out, _) = open_menu_at(&ctx, size, btn, BAR);

        let menu = out.rect.expect("rectángulo del menú");
        let last = out.last_row.expect("última fila");
        let visible = out.list_visible.expect("parte visible de la lista");
        assert!(
            last.bottom() > visible.bottom(),
            "en una ventana baja la lista debe desplazarse: última {last:?}, visible {visible:?}"
        );
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
        assert!(
            screen.contains_rect(menu),
            "el menú {menu:?} no debe salirse de la ventana {screen:?}"
        );
        assert!(
            menu.bottom() <= btn.top() + 1.0,
            "el menú debe seguir encima del botón"
        );
    }

    #[test]
    fn quality_labels_and_list_order() {
        assert_eq!(quality_label(BEST_QUALITY), "Auto");
        assert_eq!(quality_label("audio_only"), "Sólo audio");
        assert_eq!(quality_label("720p60,720p,best"), "720p60");

        assert_eq!(quality_option_label(BEST_QUALITY), "Automática (mejor)");
        assert_eq!(quality_option_label("audio_only"), "Sólo audio");
        assert_eq!(quality_option_label("1080p60"), "1080p60");

        let qs = vec![
            "1080p60".to_string(),
            "720p60".to_string(),
            "audio_only".to_string(),
        ];
        assert_eq!(
            quality_options(&qs),
            vec![BEST_QUALITY, "1080p60", "720p60", "audio_only"]
        );
        // En un recuadro: las del directo de mayor a menor, sin «best» ni «Sólo audio».
        assert_eq!(
            tile_options(&twitch_qualities()),
            vec!["1080p60", "720p60", "480p30", "360p30", "160p30"]
        );
        // Sin sondear todavía: unas genéricas, también de mayor a menor.
        assert_eq!(tile_options(&[]), SMALL_QUALITIES.to_vec());
    }

    #[test]
    fn quality_menu_opens_toggles_selects_and_stays_open_across_resize() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = style::motion_duration(false, 0.1);
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec![
            "1080p60".to_string(),
            "720p60".to_string(),
            "audio_only".to_string(),
        ];

        // Calentamiento en reposo.
        let (btn_rect, open, _, _) = run_menu_frame(&ctx, 0.0, size, vec![], &qualities);
        assert!(!open);
        let _ = run_menu_frame(&ctx, 0.05, size, vec![], &qualities);
        let (_, _, _, idle_delay) = run_menu_frame(&ctx, 0.1, size, vec![], &qualities);
        assert_eq!(idle_delay, std::time::Duration::MAX);

        // Clic en el botón → abre el menú encima y sin repintados en bucle.
        let click = click_events(btn_rect.center());
        let (_, open, _, _) = run_menu_frame(&ctx, 0.2, size, click, &qualities);
        assert!(open);
        let _ = run_menu_frame(&ctx, 0.25, size, vec![], &qualities);
        let (btn_rect, open, out, settled_delay) =
            run_menu_frame(&ctx, 0.3, size, vec![], &qualities);
        assert!(open);
        let menu_rect = out.rect.expect("rectángulo del menú abierto");
        assert!(menu_rect.bottom() <= btn_rect.top() + 1.0);
        assert_eq!(settled_delay, std::time::Duration::MAX);

        // Cambiar el tamaño de ventana o la identidad posicional del botón mantiene el menú abierto.
        let mut alt_open = false;
        let big = egui::vec2(1024.0, 720.0);
        let mut out = ctx.run_ui(input(0.35, big, vec![]), |ui| {
            egui::Panel::bottom("other_mode_bar").show(ui, |ui| {
                let resp = ui.button("⚙ Auto");
                let _ = draw(&resp, bar_menu(&qualities, BEST_QUALITY));
                alt_open = is_open(ui.ctx(), 0);
            });
        });
        out.textures_delta.clear();
        assert!(alt_open, "cambiar de modo o tamaño no debe cerrar el menú");

        // Volver a pulsar el botón de calidad cierra el menú.
        let (_, open, _, _) = run_menu_frame(&ctx, 0.4, big, vec![], &qualities);
        assert!(open);
        let (resized_btn, _, _, _) = run_menu_frame(&ctx, 0.42, big, vec![], &qualities);
        let click = click_events(resized_btn.center());
        let (_, open, _, _) = run_menu_frame(&ctx, 0.44, big, click, &qualities);
        assert!(!open, "volver a pulsar el botón debe cerrar el menú");

        // Reabrir y hacer clic en la segunda opción («1080p60») → aplica calidad y cierra.
        let (btn_rect, _, _, _) = run_menu_frame(&ctx, 0.45, size, vec![], &qualities);
        let click = click_events(btn_rect.center());
        let (_, open, _, _) = run_menu_frame(&ctx, 0.5, size, click, &qualities);
        assert!(open);
        let _ = run_menu_frame(&ctx, 0.55, size, vec![], &qualities);
        let (_, _, out, _) = run_menu_frame(&ctx, 0.6, size, vec![], &qualities);
        let menu_rect = out.rect.expect("rectángulo del menú");
        let second_row_y = menu_rect.top()
            + f32::from(QUALITY_MENU_PAD)
            + 20.0
            + QUALITY_HEADING_GAP
            + QUALITY_ROW_H
            + QUALITY_ROW_GAP
            + QUALITY_ROW_H * 0.5;
        let click = click_events(egui::pos2(menu_rect.center().x, second_row_y));
        let (_, open, out, _) = run_menu_frame(&ctx, 0.65, size, click, &qualities);
        assert_eq!(out.action, Some(QualityMenuAction::Set("1080p60".into())));
        assert!(!open);
    }

    #[test]
    fn overlay_menu_opened_by_id_stays_open_and_closes_on_pick() {
        // Camino de la capa sobre el vídeo: el ⚙ es otra ventana, la app abre el menú con
        // `Popup::open_id` y lo dibuja con `draw_at_rect` mientras siga abierto.
        let ctx = app_styled_ctx();
        let size = egui::vec2(1584.0, 861.0);
        let anchor = real_button_1600();
        let qualities = twitch_qualities();
        let frame = |time: f64, events: Vec<egui::Event>| {
            let mut menu_out = empty_output();
            let mut out = ctx.run_ui(input(time, size, events), |ui| {
                if is_open(ui.ctx(), 0) {
                    menu_out = draw_at_rect(ui.ctx(), anchor, bar_menu(&qualities, "720p60"));
                }
            });
            out.textures_delta.clear();
            menu_out
        };
        let _ = frame(0.0, vec![]);
        egui::Popup::open_id(&ctx, popup_id(0));
        let mut last = empty_output();
        for step in 1..=8 {
            last = frame(f64::from(step) * 0.1, vec![]);
            assert!(
                is_open(&ctx, 0),
                "el menú se cerró solo en el fotograma {step}"
            );
        }
        let row = last.last_row.expect("última fila");
        let picked = frame(1.0, click_events(row.center()));
        assert_eq!(
            picked.action,
            Some(QualityMenuAction::Set("audio_only".into()))
        );
        let _ = frame(1.1, vec![]);
        assert!(!is_open(&ctx, 0), "elegir una calidad cierra el menú");
    }

    #[test]
    fn tile_menu_rows_pick_automatic_or_one_quality_of_that_stream() {
        let ctx = app_styled_ctx();
        let size = egui::vec2(1584.0, 861.0);
        let btn = real_header_button_1600();
        let (out, _) = open_menu_at(&ctx, size, btn, TILE);
        let last = out.last_row.expect("última fila");
        let (picked, _) = run_menu_at(&ctx, 2.1, size, btn, click_events(last.center()), TILE);
        assert_eq!(picked.action, Some(QualityMenuAction::Set("160p30".into())));

        let ctx = app_styled_ctx();
        let (out, _) = open_menu_at(&ctx, size, btn, TILE);
        let menu = out.rect.expect("rectángulo del menú");
        let first_row_y = menu.top()
            + f32::from(QUALITY_MENU_PAD)
            + 20.0
            + QUALITY_HEADING_GAP
            + QUALITY_ROW_H * 0.5;
        let click = click_events(egui::pos2(menu.center().x, first_row_y));
        let (picked, _) = run_menu_at(&ctx, 2.1, size, btn, click, TILE);
        assert_eq!(picked.action, Some(QualityMenuAction::Auto));
    }

    #[test]
    fn others_section_lists_small_qualities_once_and_fits_from_any_row_at_real_size() {
        let size = egui::vec2(1584.0, 861.0);
        for (btn, up) in [
            (real_header_button_1600(), false),
            (lower_header_button_1600(), true),
        ] {
            let ctx = app_styled_ctx();
            let (out, full) = open_menu_at(&ctx, size, btn, TILE_WITH_OTHERS);
            let menu = assert_list_whole(&out, &format!("botón en {btn:?}"));
            if up {
                assert!(
                    menu.bottom() <= btn.top() + 1.0,
                    "{menu:?} sube sobre {btn:?}"
                );
            } else {
                assert!(
                    menu.top() >= btn.bottom() - 1.0,
                    "{menu:?} baja bajo {btn:?}"
                );
            }
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            assert!(screen.contains_rect(menu), "{menu:?} dentro de la ventana");
            let texts = painted_texts(&full);
            let headings = texts
                .iter()
                .filter(|t| *t == "CALIDAD DE LOS DEMÁS")
                .count();
            assert_eq!(headings, 1, "una sola sección de los demás: {texts:?}");
            for q in SMALL_QUALITIES {
                assert!(texts.iter().any(|t| t == q), "falta «{q}»: {texts:?}");
            }

            let last = out.last_row.expect("última fila");
            let click = click_events(last.center());
            let (picked, _) = run_menu_at(&ctx, 2.1, size, btn, click, TILE_WITH_OTHERS);
            assert_eq!(picked.action, Some(QualityMenuAction::SetOthers("160p")));
            assert!(!is_open(&ctx, 0), "elegir la de los demás cierra el menú");
        }
    }

    #[test]
    fn quality_menu_with_motion_settles_to_zero_repaints() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = style::motion_duration(true, 0.1);
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec!["1080p60".to_string(), "720p60".to_string()];

        let (btn_rect, _, _, _) = run_menu_frame(&ctx, 0.0, size, vec![], &qualities);
        let click = click_events(btn_rect.center());
        let _ = run_menu_frame(&ctx, 0.1, size, click, &qualities);
        let _ = run_menu_frame(&ctx, 0.15, size, vec![], &qualities);
        let _ = run_menu_frame(&ctx, 0.35, size, vec![], &qualities);
        let (_, open, _, settled_delay) = run_menu_frame(&ctx, 0.45, size, vec![], &qualities);
        assert!(open);
        assert_eq!(
            settled_delay,
            std::time::Duration::MAX,
            "tras el fundido nativo del Popup no debe haber repintado continuo"
        );
    }

    /// Abre el menú de la barra de un recuadro con calidad manual «720p60» y pulsa su última fila.
    fn click_last_row_with_manual(is_live: bool) -> Option<QualityMenuAction> {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = 0.0;
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec!["1080p60".to_string(), "720p60".to_string()];
        let run = |events: Vec<egui::Event>, time: f64| -> (egui::Rect, QualityMenuOutput) {
            let mut btn_rect = egui::Rect::NOTHING;
            let mut menu_out = empty_output();
            let mut out = ctx.run_ui(input(time, size, events), |ui| {
                egui::Panel::bottom("manual_bar").show(ui, |ui| {
                    let resp = ui.button("⚙ 720p60");
                    btn_rect = resp.rect;
                    let menu = QualityMenu {
                        manual: Some("720p60"),
                        is_live,
                        ..bar_menu(&qualities, "720p60")
                    };
                    menu_out = draw(&resp, menu);
                });
            });
            out.textures_delta.clear();
            (btn_rect, menu_out)
        };
        let (btn_rect, _) = run(vec![], 0.0);
        let _ = run(click_events(btn_rect.center()), 0.1);
        let _ = run(vec![], 0.15);
        let (_, out) = run(vec![], 0.2);
        let last = out.last_row.expect("última fila");
        run(click_events(last.center()), 0.25).1.action
    }

    #[test]
    fn manual_mode_offers_automatic_option_returning_auto_action() {
        assert_eq!(
            click_last_row_with_manual(true),
            Some(QualityMenuAction::Auto)
        );
    }

    #[test]
    fn non_live_manual_mode_hides_automatic_option() {
        assert_eq!(
            click_last_row_with_manual(false),
            Some(QualityMenuAction::Set("720p60".into())),
            "en fuentes no directas la última fila no debe ser Automática"
        );
    }

    /// Calidades del directo de lofigirl: 1080p sin «60» y las demás a 30 fps.
    fn lofi_qualities() -> Vec<String> {
        [
            "1080p",
            "720p30",
            "480p30",
            "360p30",
            "160p30",
            "audio_only",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn seen_quality_is_the_one_streamlink_falls_back_to() {
        let lofi = lofi_qualities();
        // La preferida no existe: se ve, y el botón dice, la primera de la cadena de respaldo.
        assert_eq!(seen_quality("1080p60", &lofi), "1080p");
        assert_eq!(seen_quality_label("1080p60", &lofi), "1080p");
        assert_eq!(seen_quality("720p60", &lofi), "720p30");
        // La preferida existe: sin cambios.
        assert_eq!(seen_quality("720p30", &lofi), "720p30");
        let twitch = twitch_qualities();
        assert_eq!(seen_quality("1080p60", &twitch), "1080p60");
        assert_eq!(seen_quality_label("1080p60", &twitch), "1080p60");
        // «best» («Automática (mejor)»): la más alta.
        assert_eq!(seen_quality(BEST_QUALITY, &lofi), "1080p");
        assert_eq!(seen_quality(BEST_QUALITY, &twitch), "1080p60");
        assert_eq!(seen_quality_label(BEST_QUALITY, &twitch), "1080p60");
        // «worst» es la más baja de vídeo; «Sólo audio» sólo si se pide.
        assert_eq!(seen_quality(WORST_QUALITY, &twitch), "160p30");
        assert_eq!(seen_quality(modes::AUDIO_ONLY, &twitch), modes::AUDIO_ONLY);
        // Sin las calidades del directo todavía: la pedida, como hasta ahora.
        assert_eq!(seen_quality("1080p60", &[]), "1080p60");
        assert_eq!(seen_quality_label(BEST_QUALITY, &[]), "Auto");
    }

    /// Etiquetas de las filas que llevan «✓» (las que están a su altura) en un fotograma.
    fn marked_rows(out: &egui::FullOutput) -> Vec<String> {
        let texts: Vec<(String, egui::Rect)> = out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_string(),
                    egui::Shape::Text(t.clone()).visual_bounding_rect(),
                )),
                _ => None,
            })
            .collect();
        let same_row = |a: egui::Rect, b: egui::Rect| {
            (a.center().y - b.center().y).abs() < QUALITY_ROW_H / 2.0 && b.left() > a.left()
        };
        texts
            .iter()
            .filter(|(t, _)| t == "✓")
            .filter_map(|(_, check)| texts.iter().find(|(t, r)| t != "✓" && same_row(*check, *r)))
            .map(|(t, _)| t.clone())
            .collect()
    }

    #[test]
    fn menu_marks_the_quality_that_is_seen_or_automatic() {
        let lofi = lofi_qualities();
        let size = egui::vec2(1584.0, 861.0);
        // (dónde, pedida, fijada a mano, fila con «✓»)
        let cases = [
            (MenuPlace::Bar, "1080p60", None, "1080p"),
            (MenuPlace::Bar, "720p30", None, "720p30"),
            (MenuPlace::Bar, BEST_QUALITY, None, "Automática (mejor)"),
            (MenuPlace::Bar, "1080p60", Some("1080p60"), "1080p"),
            (MenuPlace::Tile, "1080p60", None, "Automática"),
            (MenuPlace::Tile, "1080p60", Some("1080p60"), "1080p"),
        ];
        for (place, current, manual, want) in cases {
            let btn = match place {
                MenuPlace::Bar => real_button_1600(),
                MenuPlace::Tile => real_header_button_1600(),
            };
            let menu = QualityMenu {
                place,
                manual,
                ..bar_menu(&lofi, current)
            };
            let (_, full) = open_menu_with(&app_styled_ctx(), size, btn, menu);
            assert_eq!(
                marked_rows(&full),
                vec![want.to_string()],
                "{place:?}, pedida {current}, a mano {manual:?}"
            );
        }
    }
}
