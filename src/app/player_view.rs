//! Dibujo de las vistas del reproductor: vista principal, pantalla completa, modo flotante, estado e información.

use eframe::egui::{self, Color32, RichText, Sense};

use super::mosaic::TileAction;
use super::tile::{MAX_TILES, Source, Tile, TileStatus};
use super::{App, Page, layout, style, widgets};
use crate::helix;
use crate::streamlink;

impl App {
    pub(super) fn page_empty_watch(&mut self, ui: &mut egui::Ui) {
        widgets::section_title(ui, "Nada en reproducción");
        ui.label(widgets::dim(
            "Abre un canal desde la barra lateral o la página de inicio.",
        ));
    }

    /// Dibuja `add` dentro de `rect` con fondo propio. Se usa en lugar de paneles anidados
    /// porque egui 0.38 coloca mal los paneles inferiores dentro de otro panel.
    pub(super) fn strip(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        fill: Color32,
        margin: egui::Vec2,
        add: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        ui.painter().rect_filled(rect, 0, fill);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(margin))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.set_clip_rect(rect);
        add(self, &mut child);
    }

    pub(super) fn draw_watch(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        // En modo cine no hay franja de información: todo el sitio es para el vídeo.
        let theater = self.theater_active();
        let info_h = if theater { 0.0 } else { layout::INFO_H };
        let about_fits = layout::about_height(full.height());
        let about_h = about_fits.filter(|_| self.cfg.about_open && !theater);
        let login = self
            .tiles
            .get(focused)
            .and_then(|t| t.source.as_ref())
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        let video_room = full.height() - info_h - layout::CONTROLS_H - about_h.unwrap_or(0.0);
        // Un solo vídeo más estrecho que la zona: la información va justo debajo, sin franjas.
        let spare = match (theater, self.tiles.as_slice()) {
            (false, [t]) => {
                let aspect = t
                    .props()
                    .video
                    .filter(|(w, h)| *w > 0 && *h > 0)
                    .map_or(16.0 / 9.0, |(w, h)| w as f32 / h as f32);
                layout::spare_below_video(full.width(), video_room, aspect)
            }
            _ => 0.0,
        };
        let row = |top: f32, h: f32| {
            egui::Rect::from_min_size(egui::pos2(full.left(), top), egui::vec2(full.width(), h))
        };
        let area = row(full.top(), video_room - spare);
        let controls_rect = row(area.bottom(), layout::CONTROLS_H);
        let info_rect = row(controls_rect.bottom(), info_h);
        // «Acerca de» aprovecha también el hueco que sobra bajo el vídeo.
        let about_rect = egui::Rect::from_min_max(
            egui::pos2(full.left(), info_rect.bottom()),
            full.right_bottom(),
        );
        if info_h > 0.0 {
            self.strip(
                ui,
                info_rect,
                style::panel(),
                egui::vec2(12.0, 8.0),
                |a, ui| a.draw_info(ui, focused, about_fits.is_some()),
            );
        }
        if about_h.is_some() && !login.is_empty() {
            self.strip(
                ui,
                about_rect,
                style::bg(),
                egui::vec2(16.0, 12.0),
                |a, ui| a.draw_about_strip(ui, &login),
            );
            ui.painter().hline(
                about_rect.x_range(),
                about_rect.top(),
                egui::Stroke::new(1.0, style::border()),
            );
        }
        self.strip(
            ui,
            controls_rect,
            style::panel(),
            egui::vec2(8.0, 4.0),
            |a, ui| a.draw_controls(ui, focused),
        );
        ui.painter().rect_filled(area, 0, Color32::BLACK);
        self.draw_tiles(ui, area);
        self.end_placement();
    }

    pub(super) fn draw_fullscreen(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let (area, controls_rect) = full.split_top_bottom_at_y(full.bottom() - layout::CONTROLS_H);
        self.strip(
            ui,
            controls_rect,
            Color32::from_rgb(8, 8, 10),
            egui::vec2(8.0, 4.0),
            |a, ui| a.draw_controls(ui, focused),
        );
        ui.painter().rect_filled(area, 0, Color32::BLACK);
        self.draw_tiles(ui, area);
        self.end_placement();
    }

    pub(super) fn draw_pip(&mut self, ui: &mut egui::Ui) {
        self.begin_placement();
        let ctx = ui.ctx().clone();
        let focused = self.focused.min(self.tiles.len().saturating_sub(1));
        egui::Panel::top("pip_bar")
            .exact_size(26.0)
            .frame(
                egui::Frame::new()
                    .fill(style::panel())
                    .inner_margin(egui::Margin::symmetric(6, 2)),
            )
            .show(ui, |ui| {
                let bar = ui.max_rect();
                let drag = ui.interact(bar, egui::Id::unique("pip_drag"), Sense::click_and_drag());
                if drag.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    self.toggle_pip(&ctx);
                }
                ui.horizontal_centered(|ui| {
                    let label = self
                        .tiles
                        .get(focused)
                        .map(|t| t.label())
                        .unwrap_or_default();
                    ui.label(RichText::new(label).family(style::bold()).size(12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("✕")
                            .on_hover_text("Cerrar reproductor")
                            .clicked()
                        {
                            self.toggle_pip(&ctx);
                            self.close_tile(focused);
                        }
                        if ui
                            .small_button("⤢")
                            .on_hover_text("Salir del modo flotante (P)")
                            .clicked()
                        {
                            self.toggle_pip(&ctx);
                        }
                        let p = self
                            .tiles
                            .get(focused)
                            .map(|t| t.props())
                            .unwrap_or_default();
                        if ui.small_button(if p.mute { "🔇" } else { "🔊" }).clicked() {
                            self.player_key(Some(focused), "m", &ctx);
                        }
                        if ui.small_button(if p.pause { "▶" } else { "⏸" }).clicked() {
                            self.player_key(Some(focused), "space", &ctx);
                        }
                    });
                });
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            ui.allocate_rect(area, Sense::hover());
            ui.painter().rect_filled(area, 0, Color32::BLACK);
            if let Some(t) = self.tiles.get(focused) {
                if Self::shows_video(t) {
                    let ppp = ui.ctx().pixels_per_point();
                    self.place(focused, area, ppp);
                } else {
                    let status = status_text(t);
                    ui.painter().text(
                        area.center(),
                        egui::Align2::CENTER_CENTER,
                        status,
                        egui::FontId::proportional(14.0),
                        style::TEXT_DIM,
                    );
                }
            }
        });
        self.end_placement();
    }

    pub(super) fn draw_status(
        &self,
        ui: &mut egui::Ui,
        i: usize,
        rect: egui::Rect,
        action: &mut Option<(usize, TileAction)>,
    ) {
        let t = &self.tiles[i];
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Center)),
        );
        // Textos no seleccionables: así no se quedan los clics de la zona (en el mosaico, un
        // doble clic sobre un directo que está cargando debe llegar a la zona del vídeo).
        child.style_mut().interaction.selectable_labels = false;
        child.add_space((rect.height() / 2.0 - 40.0).max(4.0));
        match &t.status {
            TileStatus::Starting | TileStatus::Idle => {
                widgets::loading(&mut child);
                child.label(widgets::dim(format!("Conectando con {}…", t.label())));
            }
            TileStatus::Playing => {
                if t.props().video.is_none() || !t.props().vid_on {
                    child.label(RichText::new("🎧").size(32.0));
                    child.label(widgets::dim("Sólo audio"));
                } else {
                    widgets::loading(&mut child);
                }
            }
            TileStatus::Offline => {
                child.label(
                    RichText::new(format!("{} no está en directo", t.label()))
                        .size(16.0)
                        .family(style::bold()),
                );
                child.horizontal(|ui| {
                    ui.add_space((rect.width() / 2.0 - 110.0).max(0.0));
                    if ui.button("Ver canal y vídeos").clicked() {
                        *action = Some((i, TileAction::Channel));
                    }
                    if ui.button("Reintentar").clicked() {
                        *action = Some((i, TileAction::Retry));
                    }
                });
            }
            TileStatus::Ended => {
                child.label(
                    RichText::new("El directo terminó o se cortó")
                        .size(16.0)
                        .family(style::bold()),
                );
                if child.button("Reintentar").clicked() {
                    *action = Some((i, TileAction::Retry));
                }
            }
            TileStatus::Error(e) => {
                child.label(
                    RichText::new("No se pudo reproducir")
                        .size(16.0)
                        .family(style::bold())
                        .color(style::WARN),
                );
                child.add(egui::Label::new(widgets::dim(e.as_str())).wrap());
                if child.button("Reintentar").clicked() {
                    *action = Some((i, TileAction::Retry));
                }
            }
        }
    }

    /// `about_fits`: hay alto para desplegar «Acerca de» bajo el vídeo; si no, el botón lleva
    /// a la página del canal.
    fn draw_info(&mut self, ui: &mut egui::Ui, idx: usize, about_fits: bool) {
        let Some(t) = self.tiles.get(idx) else { return };
        let source = t.source.clone();
        let meta = t.meta.clone();
        let status = t.status.clone();
        let video = t.props().video;
        let login = source
            .as_ref()
            .map(|s| s.login().to_string())
            .unwrap_or_default();
        // Los datos del directo actual (espectadores, tiempo, categoría) no describen un VOD
        // ni un clip del mismo canal.
        let info = self
            .stream_info
            .get(&login)
            .cloned()
            .filter(|_| matches!(source, Some(Source::Live { .. })));
        let avatar = self.avatars.get(&login).cloned().unwrap_or_default();
        let mut go_channel = false;
        let mut add_mosaic = false;
        let mut toggle_about = false;
        let mut go_category: Option<(String, String)> = None;
        let set = layout::InfoSet::for_width(ui.available_width());
        let buttons_w = set.buttons_width() + self.show_chat_button_width();
        ui.horizontal(|ui| {
            let r = widgets::avatar(ui, &mut self.images, &avatar, &login, 46.0);
            if matches!(source, Some(Source::Live { .. })) && status == TileStatus::Playing {
                ui.painter().circle_stroke(
                    r.rect.center(),
                    25.5,
                    egui::Stroke::new(2.0, style::LIVE),
                );
            }
            if r.clicked() {
                go_channel = true;
            }
            ui.add_space(4.0);
            // Deja sitio a los botones de la derecha («Mosaico», «Abrir en Twitch», «⇤»).
            let text_w = (ui.available_width() - buttons_w).max(120.0);
            let title = match &source {
                Some(Source::Vod { title, .. }) | Some(Source::Clip { title, .. }) => title.clone(),
                _ => info
                    .as_ref()
                    .map(|s| s.title.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(meta.title.clone()),
            };
            let game = info
                .as_ref()
                .map(|s| s.game_name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or(meta.category.clone());
            let game_id = info
                .as_ref()
                .map(|s| s.game_id.clone())
                .filter(|g| !g.is_empty());
            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                ui.horizontal(|ui| {
                    let name = info
                        .as_ref()
                        .map(|s| s.user_name.clone())
                        .filter(|s| !s.is_empty())
                        .or_else(|| (!meta.author.is_empty()).then(|| meta.author.clone()))
                        .unwrap_or_else(|| login.clone());
                    if ui
                        .add(egui::Label::new(widgets::heading(name, 16.0)).sense(Sense::click()))
                        .on_hover_text("Ver canal, vídeos y clips")
                        .clicked()
                    {
                        go_channel = true;
                    }
                    // El directo ya lo indican el aro rojo del avatar y «EN DIRECTO» en la barra.
                    match &source {
                        Some(Source::Vod { .. }) => {
                            widgets::tag(ui, "VÍDEO", style::TEXT, style::panel_hi());
                        }
                        Some(Source::Clip { .. }) => {
                            widgets::tag(ui, "CLIP", style::TEXT, style::panel_hi());
                        }
                        _ => {}
                    }
                    if set.game && !game.is_empty() {
                        let link = ui.add(
                            egui::Label::new(
                                RichText::new(&game)
                                    .color(style::accent_soft())
                                    .family(style::bold())
                                    .size(13.0),
                            )
                            .sense(Sense::click()),
                        );
                        if let Some(id) = game_id.clone()
                            && link
                                .on_hover_text("Ver más directos de esta categoría")
                                .clicked()
                        {
                            go_category = Some((id, game.clone()));
                        }
                    }
                    if let Some(s) = &info {
                        ui.label(
                            RichText::new(format!("👤 {}", helix::compact_number(s.viewer_count)))
                                .color(style::LIVE)
                                .family(style::bold())
                                .size(13.0),
                        )
                        .on_hover_text("Espectadores");
                        if set.uptime {
                            ui.label(
                                widgets::dim(format!("⏱ {}", helix::uptime(&s.started_at)))
                                    .size(13.0),
                            )
                            .on_hover_text("Tiempo en directo");
                        }
                    }
                    if set.resolution
                        && let Some((w, h)) = video
                    {
                        ui.label(widgets::faint(format!("{w}×{h}")).size(11.5));
                    }
                });
                ui.add(egui::Label::new(RichText::new(&title).color(style::TEXT)).truncate())
                    .on_hover_text(&title);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.show_chat_button(ui);
                if !login.is_empty() {
                    let (twitch, mosaic) = if set.icon_buttons {
                        ("↗", "⊞")
                    } else {
                        ("↗ Twitch", "⊞ Mosaico")
                    };
                    if ui
                        .button(twitch)
                        .on_hover_text("Abrir en Twitch: para seguir, suscribirte o donar bits")
                        .clicked()
                    {
                        let _ = open::that(streamlink::channel_url(&login));
                    }
                    if self.tiles.len() < MAX_TILES
                        && ui
                            .button(mosaic)
                            .on_hover_text("Mosaico: añadir otro directo a la vista")
                            .clicked()
                    {
                        add_mosaic = true;
                    }
                    let open = self.cfg.about_open && about_fits;
                    toggle_about = about_button(ui, set.icon_buttons, open, about_fits);
                }
            });
        });
        if toggle_about {
            if about_fits {
                self.toggle_about();
            } else {
                go_channel = true;
            }
        }
        if go_channel && !login.is_empty() {
            self.navigate(Page::Channel(login));
        }
        if let Some((id, name)) = go_category {
            self.navigate(Page::Category { id, name });
        }
        if add_mosaic {
            self.navigate(Page::Following);
            self.notice(
                "Elige otro directo: clic derecho en una tarjeta para añadirlo al mosaico.",
            );
        }
    }
}

/// Botón «Acerca de» de la franja de información; `fits`: hay alto para desplegarlo bajo el
/// vídeo (si no, lleva a la página del canal). Devuelve si se ha pulsado.
fn about_button(ui: &mut egui::Ui, icon_only: bool, open: bool, fits: bool) -> bool {
    let label = if icon_only { "ℹ" } else { "ℹ Acerca de" };
    let hint = if fits {
        "Acerca de: descripción, redes, horario y etiquetas (I)"
    } else {
        "Acerca de (la ventana es baja: se abre la página del canal)"
    };
    ui.add(egui::Button::new(label).selected(open))
        .on_hover_text(hint)
        .clicked()
}

fn status_text(t: &Tile) -> String {
    match &t.status {
        TileStatus::Starting | TileStatus::Idle => "Conectando…".into(),
        TileStatus::Playing => "Sólo audio".into(),
        TileStatus::Offline => "No está en directo".into(),
        TileStatus::Ended => "El directo terminó".into(),
        TileStatus::Error(_) => "Error de reproducción".into(),
    }
}
