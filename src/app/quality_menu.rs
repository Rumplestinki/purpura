//! Menú vertical desplegable de calidad para la barra de controles del reproductor.

use eframe::egui::{self, Color32, RichText, Sense};

use super::{modes, mosaic, style, widgets};

/// Calidad automática por defecto de Streamlink.
pub(super) const BEST_QUALITY: &str = "best";

/// Ancho del contenido del menú vertical de calidad (puntos).
const QUALITY_MENU_W: f32 = 220.0;
/// Separación entre el botón de calidad y el menú emergente (puntos).
const QUALITY_MENU_GAP: f32 = 6.0;
/// Margen interior del marco del menú (puntos).
const QUALITY_MENU_PAD: i8 = 8;
/// Hueco que el menú deja libre respecto al borde superior del área de contenido (puntos).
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
/// Espacio antes del separador de «Los demás del mosaico».
const QUALITY_SECTION_GAP: f32 = 6.0;
/// Tamaño tipográfico del subtítulo «Los demás del mosaico».
const QUALITY_SUBHEADING_SIZE: f32 = 12.0;
/// Desplazamiento horizontal de la marca «✓» dentro de la fila.
const QUALITY_CHECK_X: f32 = 10.0;
/// Desplazamiento horizontal de la etiqueta de calidad dentro de la fila.
const QUALITY_LABEL_X: f32 = 26.0;

/// Datos de entrada para dibujar el menú vertical de calidad de un reproductor.
pub(super) struct QualityMenu<'a> {
    pub tile_idx: usize,
    pub qualities: &'a [String],
    pub current: &'a str,
    pub manual: bool,
    pub is_live: bool,
    pub others: Option<&'a str>,
}

/// Resultado de dibujar el menú vertical de calidad en un fotograma.
pub(super) struct QualityMenuOutput {
    pub action: Option<QualityMenuAction>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub rect: Option<egui::Rect>,
    /// Rectángulo de la última opción de la lista (la última de «Los demás del mosaico» en el
    /// mosaico), en la posición que ocupa aunque el desplazamiento la deje fuera de la vista.
    #[cfg_attr(not(test), allow(dead_code))]
    pub last_row: Option<egui::Rect>,
    /// Parte visible de la lista de opciones (el recorte del `ScrollArea`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub list_visible: Option<egui::Rect>,
}

/// Acción disparada desde el menú vertical de calidad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QualityMenuAction {
    Auto,
    SetPrimary(String),
    SetSecondary(&'static str),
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

/// Lista de opciones del menú de calidad: `BEST_QUALITY` primero seguida de las disponibles.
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

/// Dibuja las calidades del reproductor y devuelve el rectángulo de la última fila.
fn draw_primary_section(
    ui: &mut egui::Ui,
    qualities: &[String],
    current: &str,
    manual: bool,
    is_live: bool,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    let mut last = None;
    for q in quality_options(qualities) {
        let label = quality_option_label(&q);
        let resp = quality_menu_row(ui, &label, q == current);
        last = Some(resp.rect);
        if resp.clicked() {
            *action = Some(QualityMenuAction::SetPrimary(q));
            ui.close();
        }
    }
    if manual && is_live {
        let resp = quality_menu_row(ui, "Automática", false)
            .on_hover_text("Volver a elegir calidad automáticamente según el tamaño del recuadro");
        last = Some(resp.rect);
        if resp.clicked() {
            *action = Some(QualityMenuAction::Auto);
            ui.close();
        }
    }
    last
}

/// Dibuja «Los demás del mosaico» y devuelve el rectángulo de su última fila.
fn draw_secondary_section(
    ui: &mut egui::Ui,
    others: &str,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    ui.add_space(QUALITY_SECTION_GAP);
    ui.separator();
    ui.add_space(4.0);
    ui.label(
        RichText::new("Los demás del mosaico")
            .family(style::bold())
            .size(QUALITY_SUBHEADING_SIZE)
            .color(style::TEXT_DIM),
    )
    .on_hover_text("Calidad de los directos pequeños del mosaico");
    ui.add_space(QUALITY_ROW_GAP);
    let mut last = None;
    for q in mosaic::SECONDARY_CHOICES.iter().copied() {
        let resp = quality_menu_row(ui, q, q == others);
        last = Some(resp.rect);
        if resp.clicked() {
            *action = Some(QualityMenuAction::SetSecondary(q));
            ui.close();
        }
    }
    last
}

pub(super) fn menu_popup_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::border_hi()))
        .corner_radius(style::R_CARD)
        .shadow(ctx.global_style().visuals.popup_shadow)
        .inner_margin(egui::Margin::same(QUALITY_MENU_PAD))
}

/// Dibuja el menú vertical de calidad anclado encima del botón `anchor`.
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
    show_popup(popup, &ctx, anchor.rect.top(), menu)
}

/// Dibuja el menú vertical de calidad anclado encima de un rectángulo concreto (botón en la capa).
pub(super) fn draw_at_rect(
    ctx: &egui::Context,
    anchor_rect: egui::Rect,
    menu: QualityMenu<'_>,
) -> QualityMenuOutput {
    let id = popup_id(menu.tile_idx);
    let popup = egui::Popup::new(id, ctx.clone(), anchor_rect, egui::LayerId::background());
    show_popup(popup, ctx, anchor_rect.top(), menu)
}

fn show_popup(
    popup: egui::Popup<'_>,
    ctx: &egui::Context,
    anchor_top: f32,
    menu: QualityMenu<'_>,
) -> QualityMenuOutput {
    let id = popup_id(menu.tile_idx);
    let mut action: Option<QualityMenuAction> = None;
    let frame = menu_popup_frame(ctx);
    let room = menu_room_above(anchor_top, ctx.content_rect()) - frame.total_margin().sum().y;

    let resp = popup
        .align(egui::RectAlign::TOP_END)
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

/// Alto que el menú puede ocupar encima del botón (marco incluido) sin salirse por arriba.
fn menu_room_above(anchor_top: f32, content: egui::Rect) -> f32 {
    (anchor_top - QUALITY_MENU_GAP - content.top() - QUALITY_MENU_EDGE_MARGIN).max(0.0)
}

/// Contenido del menú: título y lista. `room` es el alto disponible dentro del marco.
///
/// El `Area` del `Popup` limita su contenido al tamaño del fotograma anterior (y en la pasada
/// de medida, a `default_area_size`), así que el `ScrollArea` no puede tomar su alto de lo que
/// queda libre: se le fija con `min_scrolled_height` el alto real que cabe encima del botón,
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

/// Lista del menú: calidades del reproductor y, en el mosaico, la de los demás.
/// Devuelve el rectángulo de la última fila dibujada.
fn draw_menu_list(
    ui: &mut egui::Ui,
    menu: &QualityMenu<'_>,
    action: &mut Option<QualityMenuAction>,
) -> Option<egui::Rect> {
    ui.set_width(QUALITY_MENU_W);
    ui.spacing_mut().item_spacing.y = QUALITY_ROW_GAP;
    let last_primary = draw_primary_section(
        ui,
        menu.qualities,
        menu.current,
        menu.manual,
        menu.is_live,
        action,
    );
    match menu.others {
        Some(others) => draw_secondary_section(ui, others, action),
        None => last_primary,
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

    fn run_menu_frame(
        ctx: &egui::Context,
        time: f64,
        size: egui::Vec2,
        events: Vec<egui::Event>,
        qualities: &[String],
        current: &str,
        others: Option<&str>,
    ) -> (egui::Rect, bool, QualityMenuOutput, std::time::Duration) {
        let mut btn_rect = egui::Rect::NOTHING;
        let mut menu_out = empty_output();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            egui::Panel::bottom("test_bar").show(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let resp = ui.button("⚙ Auto");
                    btn_rect = resp.rect;
                    menu_out = draw(
                        &resp,
                        QualityMenu {
                            tile_idx: 0,
                            qualities,
                            current,
                            manual: false,
                            is_live: true,
                            others,
                        },
                    );
                });
            });
        });
        out.textures_delta.clear();
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        (btn_rect, is_open(ctx, 0), menu_out, delay)
    }

    fn empty_output() -> QualityMenuOutput {
        QualityMenuOutput {
            action: None,
            rect: None,
            last_row: None,
            list_visible: None,
        }
    }

    /// Calidades que ofrece un directo de Twitch como el de xqc (más «best» al principio).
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

    /// Un fotograma con el botón de calidad en `btn`, su sitio real en la barra de controles.
    fn run_menu_at(
        ctx: &egui::Context,
        time: f64,
        size: egui::Vec2,
        btn: egui::Rect,
        events: Vec<egui::Event>,
        others: Option<&str>,
    ) -> (QualityMenuOutput, std::time::Duration) {
        let qualities = twitch_qualities();
        let mut menu_out = empty_output();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let resp = ui.put(btn, egui::Button::new("⚙ Auto"));
            menu_out = draw(
                &resp,
                QualityMenu {
                    tile_idx: 0,
                    qualities: &qualities,
                    current: BEST_QUALITY,
                    manual: false,
                    is_live: true,
                    others,
                },
            );
        });
        out.textures_delta.clear();
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        (menu_out, delay)
    }

    /// Abre el menú con un clic y deja pasar varios fotogramas (pasada de medida del `Popup`,
    /// colocación y fundido). Devuelve la salida y el retardo de repintado del último.
    fn open_menu_at(
        ctx: &egui::Context,
        size: egui::Vec2,
        btn: egui::Rect,
        others: Option<&str>,
    ) -> (QualityMenuOutput, std::time::Duration) {
        let _ = run_menu_at(ctx, 0.0, size, btn, vec![], others);
        let _ = run_menu_at(ctx, 0.1, size, btn, click_events(btn.center()), others);
        for t in [0.15, 0.2, 0.6, 1.2] {
            let _ = run_menu_at(ctx, t, size, btn, vec![], others);
        }
        assert!(is_open(ctx, 0), "el clic debe abrir el menú");
        run_menu_at(ctx, 2.0, size, btn, vec![], others)
    }

    /// Botón «⚙ Auto» donde lo pone la app a 1600×900 (área cliente 1584×861), en el mosaico
    /// y con un solo directo: abajo, a la derecha de la barra de controles.
    fn real_button_1600() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(938.0, 769.0), egui::vec2(56.0, 28.0))
    }

    fn assert_menu_whole_above_button(out: &QualityMenuOutput, btn: egui::Rect, case: &str) {
        let menu = out.rect.expect("rectángulo del menú");
        let last = out.last_row.expect("última fila");
        let visible = out.list_visible.expect("parte visible de la lista");
        assert!(
            visible.contains_rect(last) && menu.contains_rect(last),
            "{case}: la última opción {last:?} debe verse entera dentro de la lista visible \
             {visible:?} y del menú {menu:?}"
        );
        assert!(
            menu.bottom() <= btn.top() + 1.0,
            "{case}: el menú {menu:?} debe quedar encima del botón {btn:?}"
        );
        assert!(
            menu.top() >= 0.0,
            "{case}: el menú {menu:?} se sale por arriba"
        );
    }

    #[test]
    fn mosaic_menu_shows_every_option_without_scroll_at_real_size() {
        let size = egui::vec2(1584.0, 861.0);
        let btn = real_button_1600();

        let ctx = app_styled_ctx();
        let (out, delay) = open_menu_at(&ctx, size, btn, Some("480p"));
        assert_menu_whole_above_button(&out, btn, "mosaico");
        assert_eq!(
            delay,
            std::time::Duration::MAX,
            "con el menú abierto y quieto no debe haber repintados"
        );

        let ctx = app_styled_ctx();
        let (out, _) = open_menu_at(&ctx, size, btn, None);
        assert_menu_whole_above_button(&out, btn, "un solo directo");
    }

    /// Botón de calidad en un área cliente de `size`, igual de cerca del borde de abajo que a
    /// 1600×900 (92 puntos entre su borde superior y el final de la ventana).
    fn button_near_bottom(size: egui::Vec2) -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(700.0, size.y - 92.0), egui::vec2(56.0, 28.0))
    }

    #[test]
    fn mosaic_menu_scrolls_only_when_it_does_not_fit_and_stays_inside_window() {
        // 1280×560 de ventana (1264×521 de área cliente): todavía cabe entero.
        let size = egui::vec2(1264.0, 521.0);
        let btn = button_near_bottom(size);
        let ctx = app_styled_ctx();
        let (out, _) = open_menu_at(&ctx, size, btn, Some("480p"));
        assert_menu_whole_above_button(&out, btn, "ventana de 1280×560");

        // 1280×460 de ventana (1264×421): no cabe, así que la lista se desplaza dentro.
        let size = egui::vec2(1264.0, 421.0);
        let btn = button_near_bottom(size);
        let ctx = app_styled_ctx();
        let (out, _) = open_menu_at(&ctx, size, btn, Some("480p"));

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
        let (btn_rect, open, _, _) =
            run_menu_frame(&ctx, 0.0, size, vec![], &qualities, "best", Some("480p"));
        assert!(!open);
        let _ = run_menu_frame(&ctx, 0.05, size, vec![], &qualities, "best", Some("480p"));
        let (_, _, _, idle_delay) =
            run_menu_frame(&ctx, 0.1, size, vec![], &qualities, "best", Some("480p"));
        assert_eq!(idle_delay, std::time::Duration::MAX);

        // Clic en el botón → abre el menú encima y sin repintados en bucle.
        let (_, open, _, _) = run_menu_frame(
            &ctx,
            0.2,
            size,
            click_events(btn_rect.center()),
            &qualities,
            "best",
            Some("480p"),
        );
        assert!(open);
        let _ = run_menu_frame(&ctx, 0.25, size, vec![], &qualities, "best", Some("480p"));
        let (btn_rect, open, out, settled_delay) =
            run_menu_frame(&ctx, 0.3, size, vec![], &qualities, "best", Some("480p"));
        assert!(open);
        let menu_rect = out.rect.expect("rectángulo del menú abierto");
        assert!(menu_rect.bottom() <= btn_rect.top() + 1.0);
        assert_eq!(settled_delay, std::time::Duration::MAX);

        // Cambiar el tamaño de ventana o la identidad posicional del botón mantiene el menú abierto.
        let mut alt_open = false;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1024.0, 720.0),
            )),
            time: Some(0.35),
            ..Default::default()
        };
        let mut resized_btn = egui::Rect::NOTHING;
        let mut out = ctx.run_ui(input, |ui| {
            egui::Panel::bottom("other_mode_bar").show(ui, |ui| {
                let resp = ui.button("⚙ Auto");
                resized_btn = resp.rect;
                let _ = draw(
                    &resp,
                    QualityMenu {
                        tile_idx: 0,
                        qualities: &qualities,
                        current: "best",
                        manual: false,
                        is_live: true,
                        others: Some("480p"),
                    },
                );
                alt_open = is_open(ui.ctx(), 0);
            });
        });
        out.textures_delta.clear();
        assert!(alt_open, "cambiar de modo o tamaño no debe cerrar el menú");

        // Volver a pulsar el botón de calidad cierra el menú.
        let (_, open, _, _) = run_menu_frame(
            &ctx,
            0.4,
            egui::vec2(1024.0, 720.0),
            vec![],
            &qualities,
            "best",
            Some("480p"),
        );
        assert!(open);
        let (resized_btn, _, _, _) = run_menu_frame(
            &ctx,
            0.42,
            egui::vec2(1024.0, 720.0),
            vec![],
            &qualities,
            "best",
            Some("480p"),
        );
        let (_, open, _, _) = run_menu_frame(
            &ctx,
            0.44,
            egui::vec2(1024.0, 720.0),
            click_events(resized_btn.center()),
            &qualities,
            "best",
            Some("480p"),
        );
        assert!(!open, "volver a pulsar el botón debe cerrar el menú");

        // Reabrir y hacer clic en la segunda opción («1080p60») → aplica calidad y cierra.
        let (btn_rect, _, _, _) =
            run_menu_frame(&ctx, 0.45, size, vec![], &qualities, "best", Some("480p"));
        let (btn_rect, open, _, _) = run_menu_frame(
            &ctx,
            0.5,
            size,
            click_events(btn_rect.center()),
            &qualities,
            "best",
            Some("480p"),
        );
        assert!(open);
        let _ = run_menu_frame(&ctx, 0.55, size, vec![], &qualities, "best", Some("480p"));
        let (_, _, out, _) =
            run_menu_frame(&ctx, 0.6, size, vec![], &qualities, "best", Some("480p"));
        let menu_rect = out.rect.expect("rectángulo del menú");
        let second_row_y = menu_rect.top()
            + f32::from(QUALITY_MENU_PAD)
            + 20.0
            + QUALITY_HEADING_GAP
            + QUALITY_ROW_H
            + QUALITY_ROW_GAP
            + QUALITY_ROW_H * 0.5;
        let (_, open, out, _) = run_menu_frame(
            &ctx,
            0.65,
            size,
            click_events(egui::pos2(menu_rect.center().x, second_row_y)),
            &qualities,
            "best",
            Some("480p"),
        );
        assert_eq!(
            out.action,
            Some(QualityMenuAction::SetPrimary("1080p60".into()))
        );
        assert!(!open);
        let _ = btn_rect;
    }

    #[test]
    fn mosaic_secondary_section_preserves_order_and_is_fully_visible() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = 0.0;
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec![
            "1080p60".to_string(),
            "720p60".to_string(),
            "480p".to_string(),
            "360p".to_string(),
            "160p".to_string(),
            "audio_only".to_string(),
        ];

        let (btn_rect, _, _, _) =
            run_menu_frame(&ctx, 0.0, size, vec![], &qualities, "best", Some("480p"));
        let _ = run_menu_frame(
            &ctx,
            0.1,
            size,
            click_events(btn_rect.center()),
            &qualities,
            "best",
            Some("480p"),
        );
        let _ = run_menu_frame(&ctx, 0.15, size, vec![], &qualities, "best", Some("480p"));
        let (_, open, out, _) =
            run_menu_frame(&ctx, 0.2, size, vec![], &qualities, "best", Some("480p"));
        assert!(open);
        let menu_rect = out.rect.expect("rectángulo del menú");
        // Todas las opciones primarias (7) + cabecera + separador + título secundario + 5 opciones
        // deben caber sin recorte en 300 px.
        assert!(
            menu_rect.height() > 350.0,
            "la sección secundaria debe mostrarse completa sin quedar oculta: height={}",
            menu_rect.height()
        );
        // La última fila del menú es la última de `SECONDARY_CHOICES` («720p60», sin `.rev()`).
        let last_row_y = menu_rect.bottom() - f32::from(QUALITY_MENU_PAD) - QUALITY_ROW_H * 0.5;
        let (_, open, out, _) = run_menu_frame(
            &ctx,
            0.25,
            size,
            click_events(egui::pos2(menu_rect.center().x, last_row_y)),
            &qualities,
            "best",
            Some("480p"),
        );
        assert_eq!(
            out.action,
            Some(QualityMenuAction::SetSecondary(
                mosaic::SECONDARY_CHOICES.last().expect("opciones")
            ))
        );
        assert!(!open);
    }

    #[test]
    fn quality_menu_with_motion_settles_to_zero_repaints() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = style::motion_duration(true, 0.1);
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec!["1080p60".to_string(), "720p60".to_string()];

        let (btn_rect, _, _, _) =
            run_menu_frame(&ctx, 0.0, size, vec![], &qualities, "best", Some("480p"));
        let _ = run_menu_frame(
            &ctx,
            0.1,
            size,
            click_events(btn_rect.center()),
            &qualities,
            "best",
            Some("480p"),
        );
        let _ = run_menu_frame(&ctx, 0.15, size, vec![], &qualities, "best", Some("480p"));
        let _ = run_menu_frame(&ctx, 0.35, size, vec![], &qualities, "best", Some("480p"));
        let (_, open, _, settled_delay) =
            run_menu_frame(&ctx, 0.45, size, vec![], &qualities, "best", Some("480p"));
        assert!(open);
        assert_eq!(
            settled_delay,
            std::time::Duration::MAX,
            "tras el fundido nativo del Popup no debe haber repintado continuo"
        );
    }

    #[test]
    fn manual_mode_offers_automatic_option_returning_auto_action() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = 0.0;
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec!["1080p60".to_string(), "720p60".to_string()];
        let run_manual = |events: Vec<egui::Event>, time: f64| -> (egui::Rect, QualityMenuOutput) {
            let mut btn_rect = egui::Rect::NOTHING;
            let mut menu_out = empty_output();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::bottom("manual_bar").show(ui, |ui| {
                    let resp = ui.button("⚙ 720p60");
                    btn_rect = resp.rect;
                    menu_out = draw(
                        &resp,
                        QualityMenu {
                            tile_idx: 0,
                            qualities: &qualities,
                            current: "720p60",
                            manual: true,
                            is_live: true,
                            others: None,
                        },
                    );
                });
            });
            out.textures_delta.clear();
            (btn_rect, menu_out)
        };

        let (btn_rect, _) = run_manual(vec![], 0.0);
        let _ = run_manual(click_events(btn_rect.center()), 0.1);
        let _ = run_manual(vec![], 0.15);
        let (_, out) = run_manual(vec![], 0.2);
        let last = out.last_row.expect("última fila debe ser Automática");
        let (_, clicked) = run_manual(click_events(last.center()), 0.25);
        assert_eq!(clicked.action, Some(QualityMenuAction::Auto));
    }

    #[test]
    fn non_live_manual_mode_hides_automatic_option() {
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| {
            s.animation_time = 0.0;
        });
        let size = egui::vec2(800.0, 600.0);
        let qualities = vec!["1080p60".to_string(), "720p60".to_string()];
        let run_vod = |events: Vec<egui::Event>, time: f64| -> (egui::Rect, QualityMenuOutput) {
            let mut btn_rect = egui::Rect::NOTHING;
            let mut menu_out = empty_output();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::bottom("vod_bar").show(ui, |ui| {
                    let resp = ui.button("⚙ 720p60");
                    btn_rect = resp.rect;
                    menu_out = draw(
                        &resp,
                        QualityMenu {
                            tile_idx: 0,
                            qualities: &qualities,
                            current: "720p60",
                            manual: true,
                            is_live: false,
                            others: None,
                        },
                    );
                });
            });
            out.textures_delta.clear();
            (btn_rect, menu_out)
        };

        let (btn_rect, _) = run_vod(vec![], 0.0);
        let _ = run_vod(click_events(btn_rect.center()), 0.1);
        let _ = run_vod(vec![], 0.15);
        let (_, out) = run_vod(vec![], 0.2);
        let last = out
            .last_row
            .expect("última fila debe ser la última calidad");
        let (_, clicked) = run_vod(click_events(last.center()), 0.25);
        assert_eq!(
            clicked.action,
            Some(QualityMenuAction::SetPrimary("720p60".into())),
            "en fuentes no directas la última fila no debe ser Automática"
        );
    }
}
