//! Rejilla de tarjetas que sólo maqueta las filas a la vista, para las listas que crecen al
//! bajar: el coste de cada fotograma no depende de cuántas tarjetas haya.

use eframe::egui;

use super::widgets;

/// Separación entre filas, la misma que en [`widgets::grid`].
const ROW_GAP: f32 = 14.0;

/// Reparte `count` tarjetas como [`widgets::grid`] y devuelve lo que ocupa una fila con su
/// separación. `card` dibuja la tarjeta `Some(i)`; con `None`, una de muestra con todos sus
/// renglones, que no se ve y da el alto de todas las filas.
pub(super) fn grid(
    ui: &mut egui::Ui,
    min_width: f32,
    max_cols: usize,
    count: usize,
    mut card: impl FnMut(&mut egui::Ui, Option<usize>, f32),
) -> f32 {
    let (cols, width) = widgets::grid_geometry(ui.available_width(), min_width, max_cols);
    let probe = egui::UiBuilder::new()
        .id_salt("muestra")
        .sizing_pass()
        .invisible();
    let mut probe = ui.new_child(probe);
    card(&mut probe, None, width);
    let row_h = probe.min_rect().height().ceil();

    // El id de cada fila no depende de cuántas haya por encima a la vista: las tarjetas
    // conservan el suyo (y su animación y sus clics) al desplazarse.
    let base = ui.scope_id().with("rejilla_virtual");
    let first_y = ui.cursor().top();
    for row in 0..count.div_ceil(cols) {
        let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), row_h));
        ui.add_space(ROW_GAP);
        if !ui.is_rect_visible(rect) {
            continue;
        }
        let cells = egui::UiBuilder::new()
            .scope_id(base.with(row))
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Min));
        let mut cells = ui.new_child(cells);
        cells.spacing_mut().item_spacing.x = widgets::GRID_GAP;
        for i in row * cols..((row + 1) * cols).min(count) {
            card(&mut cells, Some(i), width);
        }
    }
    let rows = count.div_ceil(cols).max(1) as f32;
    if count == 0 {
        row_h
    } else {
        (ui.cursor().top() - first_y) / rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::ImageCache;

    const VIEW_H: f32 = 600.0;
    const ITEMS: usize = 1000;

    struct Frame {
        /// Posición e `Id` de las tarjetas dibujadas.
        drawn: Vec<(usize, egui::Id)>,
        content_h: f32,
    }

    /// Un fotograma de la rejilla dentro de un `ScrollArea` desplazado `offset` px.
    fn frame(ctx: &egui::Context, offset: f32) -> Frame {
        let mut drawn = Vec::new();
        let mut content_h = 0.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, VIEW_H),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let area = egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .vertical_scroll_offset(offset)
                .show(ui, |ui| {
                    grid(ui, 150.0, 12, ITEMS, |ui, index, w| {
                        let (_, resp) =
                            ui.allocate_exact_size(egui::vec2(w, 100.0), egui::Sense::click());
                        if let Some(i) = index {
                            drawn.push((i, resp.id));
                        }
                    });
                });
            content_h = area.content_size.y;
        });
        out.textures_delta.clear();
        Frame { drawn, content_h }
    }

    #[test]
    fn only_the_rows_in_view_are_laid_out() {
        let ctx = egui::Context::default();
        let top = frame(&ctx, 0.0);
        assert_eq!(top.drawn.first().map(|d| d.0), Some(0));
        assert!(top.drawn.len() < 50, "dibujadas {}", top.drawn.len());

        let low = frame(&ctx, 5000.0);
        assert!(low.drawn.len() < 50, "dibujadas {}", low.drawn.len());
        assert!(low.drawn.first().is_some_and(|d| d.0 > 100));
        // El alto total no depende de lo que se vea: la barra y la posición no saltan.
        assert!((low.content_h - top.content_h).abs() < 0.5);
    }

    #[test]
    fn a_card_keeps_its_id_while_scrolling() {
        let ctx = egui::Context::default();
        let top = frame(&ctx, 0.0);
        let low = frame(&ctx, 300.0);
        let shared: Vec<_> = low
            .drawn
            .iter()
            .filter_map(|(i, id)| {
                let before = top.drawn.iter().find(|(j, _)| j == i)?;
                Some((before.1, *id))
            })
            .collect();
        assert!(!shared.is_empty());
        assert!(shared.iter().all(|(a, b)| a == b), "{shared:?}");
    }

    /// Con las carátulas de verdad, la muestra mide lo mismo que la rejilla entera.
    #[test]
    fn rows_are_as_tall_as_in_the_full_grid() {
        let ctx = egui::Context::default();
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mut images = ImageCache::new(reqwest::Client::new(), rt.handle().clone(), ctx.clone());
        let mut heights = (0.0, 0.0, 0.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let full = ui.scope(|ui| {
                widgets::grid(ui, 150.0, 12, 24, |ui, _, w| {
                    widgets::box_art(ui, &mut images, "", "Ajedrez", w);
                });
            });
            let mut row = 0.0;
            let virtual_one = ui.scope(|ui| {
                row = grid(ui, 150.0, 12, 24, |ui, _, w| {
                    widgets::box_art(ui, &mut images, "", "Ajedrez", w);
                });
            });
            heights = (
                full.response.rect.height(),
                virtual_one.response.rect.height(),
                row,
            );
        });
        out.textures_delta.clear();
        let (full, virtualized, row) = heights;
        assert!((full - virtualized).abs() < 4.0, "{full} {virtualized}");
        assert!(row > 150.0, "alto de fila {row}");
    }
}
