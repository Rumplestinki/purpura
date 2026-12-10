//! Barra superior: logo y pestañas a la izquierda, buscador centrado como en Twitch y, a la
//! derecha, «Volver a …», la cuenta y los ajustes.

use eframe::egui::{self, RichText, Sense};

use super::{App, Page, style, widgets};

/// Alto de la barra.
const BAR_H: f32 = 50.0;
/// Ancho máximo del buscador.
const SEARCH_MAX_W: f32 = 400.0;
/// Por debajo de este ancho no se pinta el buscador: no cabría sin pisar los botones.
const SEARCH_MIN_W: f32 = 120.0;
/// Separación mínima entre el buscador y los grupos de los lados.
const SEARCH_GAP: f32 = 12.0;

/// Hueco en x del buscador: centrado en la barra (`bar`) si cabe y, si no, lo más centrado
/// posible sin pisar el grupo de la izquierda (acaba en `left_end`) ni el de la derecha
/// (empieza en `right_start`). `None` si quedan menos de [`SEARCH_MIN_W`] píxeles.
pub(super) fn search_slot(
    bar: egui::Rangef,
    left_end: f32,
    right_start: f32,
) -> Option<egui::Rangef> {
    let (lo, hi) = (left_end + SEARCH_GAP, right_start - SEARCH_GAP);
    let width = (hi - lo).min(SEARCH_MAX_W);
    if width < SEARCH_MIN_W {
        return None;
    }
    // `max` después de `min`: si el hueco justo cabe, gana el borde izquierdo.
    let x = (bar.center() - width / 2.0).min(hi - width).max(lo);
    Some(egui::Rangef::new(x, x + width))
}

/// Pinta `add` sobre toda la barra con `layout` y devuelve lo que ocupó.
fn bar_group(
    ui: &mut egui::Ui,
    bar: egui::Rect,
    layout: egui::Layout,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Rect {
    let builder = egui::UiBuilder::new().max_rect(bar).layout(layout);
    ui.scope_builder(builder, add).response.rect
}

impl App {
    /// La derecha se pinta primero para saber dónde empieza; luego la izquierda y, en medio,
    /// el buscador.
    pub(super) fn draw_top_bar(&mut self, ui: &mut egui::Ui) {
        let resp = egui::Panel::top("top_bar")
            .exact_size(BAR_H)
            .frame(
                egui::Frame::new()
                    .fill(style::bg())
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                let bar = ui.max_rect();
                let rtl = egui::Layout::right_to_left(egui::Align::Center);
                let right = bar_group(ui, bar, rtl, |ui| self.top_bar_right(ui));
                let ltr = egui::Layout::left_to_right(egui::Align::Center);
                let left = bar_group(ui, bar, ltr, |ui| self.top_bar_left(ui));
                if let Some(slot) = search_slot(bar.x_range(), left.right(), right.left()) {
                    self.top_bar_search(ui, egui::Rect::from_x_y_ranges(slot, bar.y_range()));
                }
            });
        let r = resp.response.rect;
        ui.painter().hline(
            r.x_range(),
            r.bottom(),
            egui::Stroke::new(1.0, style::border()),
        );
    }

    /// Logo (lleva a Inicio) y pestañas «Siguiendo» y «Explorar».
    fn top_bar_left(&mut self, ui: &mut egui::Ui) {
        self.top_bar_logo(ui);
        let gap = if self.layout.wordmark { 14.0 } else { 6.0 };
        ui.add_space(gap);
        let mut nav_tabs = widgets::TabGroup::new(egui::Id::unique("top_nav_tabs"));
        let pages = [("Siguiendo", Page::Following), ("Explorar", Page::Explore)];
        for (label, page) in pages {
            if widgets::nav_tab(ui, &mut nav_tabs, label, self.page == page, 15.0).clicked() {
                self.navigate(page);
            }
        }
        nav_tabs.finish(ui);
    }

    /// «◆ Purpura» con fondo al pasar el ratón; un clic lleva a Inicio.
    fn top_bar_logo(&mut self, ui: &mut egui::Ui) {
        let bg_idx = ui.painter().add(egui::Shape::Noop);
        let logo_frame = egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new("◆").size(18.0).color(style::accent()));
                    if self.layout.wordmark {
                        ui.label(widgets::heading("Purpura", 18.0));
                    }
                });
            });
        let logo_rect = logo_frame.response.rect;
        let logo = ui
            .interact(logo_rect, egui::Id::unique("top_bar_logo"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Inicio");
        let t = ui.ctx().animate_bool_with_time(
            logo.id.with("hover"),
            logo.hovered(),
            style::motion(0.12),
        );
        if t > 0.0 {
            let fill = style::hover().gamma_multiply(t);
            let shape = egui::Shape::rect_filled(logo_rect, style::R_CONTROL, fill);
            ui.painter().set(bg_idx, shape);
        }
        if logo.clicked() {
            self.navigate(Page::Home);
        }
    }

    /// Buscador con sugerencias en `rect`.
    fn top_bar_search(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let builder = egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center));
        let pick = ui
            .scope_builder(builder, |ui| self.top_search(ui, rect.width()))
            .inner;
        if let Some(pick) = pick {
            let ctx = ui.ctx().clone();
            self.apply_top_search(&ctx, pick);
        }
    }

    /// Ajustes, cuenta y «volver al directo», de derecha a izquierda.
    fn top_bar_right(&mut self, ui: &mut egui::Ui) {
        let has_update = self.has_update_indicator();
        let settings = widgets::ghost_button("⚙", 17.0).selected(self.page == Page::Settings);
        let settings_resp = ui.add(settings);
        if has_update {
            let dot = settings_resp.rect.right_top() + egui::vec2(-5.0, 5.0);
            ui.painter().circle_filled(dot, 4.5, style::bg());
            ui.painter().circle_filled(dot, 3.2, style::accent());
        }
        let settings_tip = if has_update {
            "Ajustes · actualización disponible"
        } else {
            "Ajustes"
        };
        if settings_resp.on_hover_text(settings_tip).clicked() {
            self.navigate(Page::Settings);
        }
        self.top_bar_account(ui);
        if !self.tiles.is_empty() && self.page != Page::Watch {
            self.top_bar_back_to_live(ui);
        }
    }

    /// Avatar (y nombre, si cabe) de la sesión, o «Iniciar sesión» («Entrar» en ventanas
    /// estrechas, para dejar sitio al buscador).
    fn top_bar_account(&mut self, ui: &mut egui::Ui) {
        let Some(s) = self.session() else {
            let label = if self.layout.username {
                "Iniciar sesión"
            } else {
                "Entrar"
            };
            let button = ui.add(widgets::accent_button(label));
            if button.on_hover_text("Iniciar sesión con Twitch").clicked() {
                self.navigate(Page::Settings);
            }
            return;
        };
        if !self.avatars.contains_key(&s.user_id) {
            self.request_avatars(vec![s.user_id.clone()]);
        }
        let url = self.avatars.get(&s.user_id).cloned().unwrap_or_default();
        let show_name = self.layout.username;
        let chip = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if show_name {
                ui.label(widgets::dim(&s.login).size(13.0));
            }
            widgets::avatar(ui, &mut self.images, &url, &s.login, 26.0);
        });
        chip.response
            .on_hover_text("Tu cuenta · Ajustes para cerrar sesión");
    }

    /// «▶ Volver a …»: vuelve al directo que se está viendo desde otra página.
    fn top_bar_back_to_live(&mut self, ui: &mut egui::Ui) {
        let label = self
            .tiles
            .get(self.focused)
            .and_then(|t| t.source.as_ref())
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        ui.add_space(6.0);
        let text = if self.layout.username {
            format!("▶  Volver a {label}")
        } else {
            "▶".to_string()
        };
        let back = egui::Button::new(
            RichText::new(text)
                .family(style::bold())
                .color(style::accent_soft()),
        )
        .stroke(egui::Stroke::new(1.0, style::accent_dim()));
        if ui
            .add(back)
            .on_hover_text(format!("Volver a {label}"))
            .clicked()
        {
            self.navigate(Page::Watch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Barra de una ventana de `width` (márgenes de 10 px a cada lado).
    fn bar(width: f32) -> egui::Rangef {
        egui::Rangef::new(10.0, width - 10.0)
    }

    #[test]
    fn wide_window_centers_a_400_px_field_in_the_bar() {
        let slot = search_slot(bar(2560.0), 330.0, 2250.0).expect("cabe");
        assert_eq!(slot.span(), SEARCH_MAX_W);
        assert!((slot.center() - 1280.0).abs() < 0.01, "{slot:?}");
    }

    #[test]
    fn min_window_fills_the_gap_without_touching_either_side() {
        // 640 px con sesión y un directo abierto (medido): «◆» y pestañas acaban en 289; «▶»,
        // avatar y ⚙ empiezan en 525.
        let (left_end, right_start) = (289.0, 525.0);
        let slot = search_slot(bar(640.0), left_end, right_start).expect("cabe");
        assert!(slot.min >= left_end + SEARCH_GAP, "{slot:?}");
        assert!(slot.max <= right_start - SEARCH_GAP, "{slot:?}");
        assert_eq!(slot.span(), right_start - left_end - 2.0 * SEARCH_GAP);
    }

    #[test]
    fn a_wide_right_side_pushes_the_field_left_of_center() {
        // Sin sesión y con «Volver a …»: la derecha empieza antes del centro más 200 px.
        let slot = search_slot(bar(1280.0), 300.0, 800.0).expect("cabe");
        assert_eq!(slot.max, 800.0 - SEARCH_GAP);
        assert_eq!(slot.span(), SEARCH_MAX_W);
        assert!(slot.min >= 300.0 + SEARCH_GAP);
    }

    #[test]
    fn a_wide_left_side_pushes_the_field_right_of_center() {
        let slot = search_slot(bar(1280.0), 700.0, 1260.0).expect("cabe");
        assert_eq!(slot.min, 700.0 + SEARCH_GAP);
        assert!(slot.max <= 1260.0 - SEARCH_GAP);
    }

    #[test]
    fn no_field_when_less_than_the_minimum_fits() {
        assert!(search_slot(bar(640.0), 300.0, 300.0 + 2.0 * SEARCH_GAP + 119.0).is_none());
        assert!(search_slot(bar(640.0), 300.0, 300.0 + 2.0 * SEARCH_GAP + 120.0).is_some());
        assert!(
            search_slot(bar(640.0), 500.0, 400.0).is_none(),
            "grupos solapados"
        );
    }

    /// Dibuja la app con la ventana de `width` × 760 y devuelve el buscador entero (campo y
    /// lupa) y los demás controles de la barra (lo que se puede pulsar en sus 50 px).
    fn draw_bar(app: &mut App, width: f32) -> (egui::Rect, Vec<egui::Rect>) {
        let ctx = app.bridge.ctx.clone();
        for time in [0.0, 0.1] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 760.0),
                )),
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear();
        }
        let field = egui::Id::unique("top_search");
        let lupa = field.with("lupa");
        let edit = ctx.read_response(field).expect("campo").rect;
        let button = ctx.read_response(lupa).expect("lupa").rect;
        let search = egui::Rect::from_x_y_ranges(edit.left()..=button.right(), button.y_range());
        let others = ctx.viewport(|v| {
            v.this_pass
                .widgets
                .layers()
                .flat_map(|(_, ws)| ws.iter())
                .filter(|w| w.sense.senses_click() && w.rect.bottom() <= BAR_H)
                .filter(|w| w.id != field && w.id != lupa)
                .map(|w| w.rect)
                .collect()
        });
        (search, others)
    }

    fn assert_free(search: egui::Rect, others: &[egui::Rect]) {
        assert!(others.len() >= 4, "logo, pestañas y ajustes: {others:?}");
        for r in others {
            assert!(!r.intersects(search), "{r:?} pisa el buscador {search:?}");
        }
    }

    #[test]
    fn bar_at_2560_centers_a_400_px_search_box() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        let (search, others) = draw_bar(&mut app, 2560.0);
        assert!((search.width() - SEARCH_MAX_W).abs() < 0.5, "{search:?}");
        assert!((search.center().x - 1280.0).abs() < 0.5, "{search:?}");
        assert_free(search, &others);
    }

    #[test]
    fn bar_at_640_shrinks_the_box_between_both_sides() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        app.tiles
            .push(crate::app::tile::tests::new_for_test(1, "ibai"));
        app.page = Page::Following;
        let (search, others) = draw_bar(&mut app, 640.0);
        assert!(search.width() >= SEARCH_MIN_W, "{search:?}");
        assert!(search.width() < SEARCH_MAX_W, "{search:?}");
        assert!(search.right() < 640.0, "{search:?}");
        assert_free(search, &others);
    }

    #[test]
    fn bar_has_no_back_arrow() {
        let mut app = crate::app::chat_pause::test_support::test_app();
        app.navigate(Page::Explore);
        let ctx = app.bridge.ctx.clone();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 760.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        let arrow = out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.text() == "←",
            _ => false,
        });
        assert!(!arrow, "la barra ya no lleva «←»");
    }
}
