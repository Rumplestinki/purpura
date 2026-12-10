//! Barra superior y páginas de navegación.

use std::collections::HashMap;
use std::time::Instant;

use eframe::egui::{self, RichText, Sense};

use super::search_suggest::channel_pick;
use super::widgets::{self, CardClick, CardData};
use super::{App, ExploreTab, Loadable, Page, style};
use crate::config;
use crate::helix;
use crate::images::{ImageCache, ImgKind};

/// Ancho del desplegable de idioma en Explorar y categorías.
const LANGUAGE_COMBO_WIDTH: f32 = 168.0;

fn explore_language_text(language: Option<&str>) -> String {
    format!("Idioma: {}", config::explore_language_label(language))
}

fn empty_streams_message(in_category: bool, language: Option<&str>) -> Option<&'static str> {
    if language.is_some() {
        Some("No hay directos en este idioma ahora mismo.")
    } else if in_category {
        Some("No hay directos en esta categoría ahora mismo.")
    } else {
        None
    }
}

impl App {
    pub(super) fn mini_rect(&self) -> Option<egui::Rect> {
        self.mini_rect
    }

    // ------------------------------------------------------------ páginas

    pub(super) fn guest_hero(&mut self, ui: &mut egui::Ui) {
        ui.add_space(20.0);
        ui.label(
            RichText::new("Bienvenido a Purpura")
                .size(26.0)
                .family(style::bold()),
        );
        ui.label(widgets::dim("Directos de Twitch con poco consumo: vídeo nativo con mpv, chat ligero y funciones extra."));
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.open_input)
                    .hint_text("Escribe un canal, p. ej. ibai")
                    .desired_width(320.0)
                    .font(egui::TextStyle::Heading),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add(widgets::accent_button("▶ Ver directo")).clicked() || enter {
                let c = self.open_input.clone();
                self.open_input.clear();
                self.open_live(None, &c);
            }
        });
        if !self.cfg.recent_channels.is_empty() {
            ui.add_space(10.0);
            ui.label(widgets::dim("Recientes:"));
            let mut open = None;
            ui.horizontal_wrapped(|ui| {
                for c in &self.cfg.recent_channels {
                    if ui.button(c).clicked() {
                        open = Some(c.clone());
                    }
                }
            });
            if let Some(c) = open {
                self.open_live(None, &c);
            }
        }
        ui.add_space(24.0);
        egui::Frame::new()
            .fill(style::panel())
            .corner_radius(8)
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.label(RichText::new("Conecta tu cuenta de Twitch").family(style::bold()).size(16.0));
                ui.label(widgets::dim("Verás tus canales seguidos, podrás escribir en el chat, explorar categorías, ver vídeos y clips y recibir avisos cuando alguien entre en directo."));
                ui.add_space(6.0);
                if ui.add(widgets::accent_button("Iniciar sesión")).clicked() {
                    self.navigate(Page::Settings);
                }
            });
    }

    /// Vídeos empezados: clic para seguir donde se dejó, clic derecho para quitarlo.
    pub(super) fn continue_watching(&mut self, ui: &mut egui::Ui) {
        let items: Vec<(crate::history::VodEntry, f64)> =
            crate::history::in_progress(&self.cfg.vod_history, &self.cfg.vod_positions)
                .into_iter()
                .map(|(e, p)| (e.clone(), p))
                .collect();
        if items.is_empty() {
            return;
        }
        ui.add_space(14.0);
        widgets::section_title(ui, "Continuar viendo");
        let mut open = None;
        let mut forget = None;
        widgets::grid(ui, 260.0, 6, items.len(), |ui, i, w| {
            let (e, pos) = &items[i];
            let thumb = e
                .thumbnail_url
                .replace("%{width}", "384")
                .replace("%{height}", "216");
            let total = helix::parse_duration(&e.duration);
            let left = total
                .map(|t| format!("quedan {}", widgets::clock((t - pos).max(0.0))))
                .unwrap_or_else(|| format!("en {}", widgets::clock(*pos)));
            let d = CardData {
                thumb: &thumb,
                kind: ImgKind::Thumbnail,
                title: &e.title,
                line1: &e.login,
                line2: &left,
                badge: None,
                corner: Some(e.duration.clone()),
                live: false,
                avatar: None,
                progress: total.map(|t| (pos / t).clamp(0.0, 1.0) as f32),
                favorite: false,
                tags: &[],
            };
            match widgets::card(ui, &mut self.images, w, &d) {
                CardClick::Open => open = Some(e.to_video()),
                CardClick::Secondary => forget = Some(e.id.clone()),
                CardClick::None => {}
            }
        });
        ui.label(
            widgets::faint("Clic derecho en un vídeo para quitarlo de esta lista.").size(11.5),
        );
        if let Some(v) = open {
            self.open_vod(&v);
        }
        if let Some(id) = forget {
            crate::history::forget(&mut self.cfg.vod_history, &id);
            self.cfg.vod_positions.remove(&id);
            self.mark_dirty();
            self.notice("Vídeo quitado de «Continuar viendo».");
        }
    }

    pub(super) fn stream_grid(
        &mut self,
        ui: &mut egui::Ui,
        streams: &[helix::Stream],
        show_favorites: bool,
    ) {
        let mut open = None;
        let mut mosaic = None;
        widgets::grid(ui, 280.0, 6, streams.len(), |ui, i, w| {
            let s = &streams[i];
            let favorite = show_favorites && self.is_favorite(&s.user_login);
            match stream_card_click(ui, &mut self.images, &self.avatars, s, w, favorite) {
                CardClick::Open => open = Some(s.user_login.clone()),
                CardClick::Secondary => mosaic = Some(s.user_login.clone()),
                CardClick::None => {}
            }
        });
        self.handle_stream_card_actions(open, mosaic);
    }

    pub(super) fn handle_stream_card_actions(
        &mut self,
        open: Option<String>,
        mosaic: Option<String>,
    ) {
        if let Some(c) = open {
            self.open_live(None, &c);
        }
        if let Some(c) = mosaic {
            self.add_to_mosaic(&c);
            self.notice(format!("{c} añadido al mosaico"));
        }
    }

    fn login_required(&mut self, ui: &mut egui::Ui, what: &str) {
        widgets::empty_state(
            ui,
            "🔒\u{FE0E}",
            &format!("Inicia sesión para {what}"),
            "La API oficial de Twitch necesita una cuenta para estas consultas. Ver directos por nombre funciona sin sesión.",
        );
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            if ui.add(widgets::accent_button("Iniciar sesión")).clicked() {
                self.navigate(Page::Settings);
            }
        });
    }

    /// Desplegable de filtro de idioma; al cambiar persiste la preferencia y carga la nueva clave.
    fn explore_language_combo(
        &mut self,
        ui: &mut egui::Ui,
        id_salt: &str,
        game_id: Option<&str>,
        reload: bool,
    ) {
        let mut changed = false;
        let selected_text = explore_language_text(self.cfg.explore_language.as_deref());
        egui::ComboBox::from_id_salt(id_salt)
            .selected_text(selected_text)
            .width(LANGUAGE_COMBO_WIDTH)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.cfg.explore_language.is_none(), "Todos")
                    .clicked()
                    && self.cfg.explore_language.is_some()
                {
                    self.cfg.explore_language = None;
                    changed = true;
                }
                for &(code, label) in config::EXPLORE_LANGUAGES {
                    let is_selected = self.cfg.explore_language.as_deref() == Some(code);
                    if ui.selectable_label(is_selected, label).clicked() && !is_selected {
                        self.cfg.explore_language = Some(code.to_string());
                        changed = true;
                    }
                }
            });
        if changed {
            self.mark_dirty();
            // En «Categorías» sólo se guarda el idioma: no hay directos que recargar.
            if reload {
                self.ensure_streams_loaded(game_id, Instant::now());
            }
        }
    }

    pub(super) fn page_explore(&mut self, ui: &mut egui::Ui) {
        if !self.logged_in() {
            widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                self.login_required(ui, "explorar categorías y canales en directo");
            });
            return;
        }
        widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
            ui.label(widgets::heading("Explorar", 28.0));
            ui.add_space(6.0);
            let mut explore_tabs = widgets::TabGroup::new(egui::Id::unique("explore_tabs"));
            ui.horizontal(|ui| {
                for (label, tab) in [
                    ("Categorías", ExploreTab::Categories),
                    ("Canales en directo", ExploreTab::Streams),
                ] {
                    if widgets::nav_tab(ui, &mut explore_tabs, label, self.explore_tab == tab, 15.0)
                        .clicked()
                    {
                        self.explore_tab = tab;
                        if tab == ExploreTab::Streams {
                            self.ensure_streams_loaded(None, Instant::now());
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // El idioma sólo filtra directos: en «Categorías» no hay nada que filtrar.
                    if self.explore_tab == ExploreTab::Streams {
                        self.explore_language_combo(ui, "explore_language", None, true);
                    }
                    if ui
                        .add(widgets::ghost_button("⟳", 15.0))
                        .on_hover_text("Actualizar")
                        .clicked()
                    {
                        self.load_top_games();
                        let lang = self.cfg.explore_language.clone();
                        let key = super::feeds::streams_cache_key(None, lang.as_deref());
                        self.load_streams(key, None, lang);
                    }
                });
            });
            explore_tabs.finish(ui);
        });
        ui.add_space(10.0);
        // El cuerpo entero va dentro de la misma columna centrada que la cabecera, como en
        // Inicio y Siguiendo: así cargando, error y vacío empiezan en el borde del título y no
        // en el de la ventana, sin envolver cada estado por separado. La barra de
        // desplazamiento sigue en el borde de la ventana (el `centered` va dentro del
        // `ScrollArea`).
        match self.explore_tab {
            ExploreTab::Categories => {
                let top_games = self.top_games.clone();
                let mut go = None;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        widgets::centered(ui, style::CONTENT_MAX_W, |ui| match &top_games {
                            Loadable::Ready(games) => {
                                widgets::grid(ui, 150.0, 12, games.len(), |ui, i, w| {
                                    let g = &games[i];
                                    let url = g.box_art(188, 250);
                                    if widgets::box_art(ui, &mut self.images, &url, &g.name, w) {
                                        go = Some(Page::Category {
                                            id: g.id.clone(),
                                            name: g.name.clone(),
                                        });
                                    }
                                });
                            }
                            Loadable::Failed(e) => {
                                ui.label(RichText::new(e).color(style::WARN));
                            }
                            Loadable::Loading | Loadable::Idle => widgets::loading(ui),
                        });
                    });
                if let Some(p) = go {
                    self.navigate(p);
                }
            }
            ExploreTab::Streams => {
                let key =
                    super::feeds::streams_cache_key(None, self.cfg.explore_language.as_deref());
                let streams = self.streams.get(&key).cloned();
                let empty_msg = empty_streams_message(false, self.cfg.explore_language.as_deref());
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        widgets::centered(ui, style::CONTENT_MAX_W, |ui| match &streams {
                            Some(Loadable::Ready(list)) => {
                                if list.is_empty()
                                    && let Some(msg) = empty_msg
                                {
                                    ui.label(widgets::dim(msg));
                                }
                                self.stream_grid(ui, list, false);
                            }
                            Some(Loadable::Failed(e)) => {
                                ui.label(RichText::new(e).color(style::WARN));
                            }
                            _ => widgets::loading(ui),
                        });
                    });
            }
        }
    }

    pub(super) fn page_category(&mut self, ui: &mut egui::Ui, id: &str, name: &str) {
        if !self.logged_in() {
            widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                self.login_required(ui, "ver categorías");
            });
            return;
        }
        widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
            ui.horizontal(|ui| {
                widgets::section_title(ui, name);
                if ui.button("⟳").clicked() {
                    let lang = self.cfg.explore_language.clone();
                    let key = super::feeds::streams_cache_key(Some(id), lang.as_deref());
                    self.load_streams(key, Some(id.to_string()), lang);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.explore_language_combo(ui, "category_language", Some(id), true);
                });
            });
        });
        // Igual que en Explorar: el cuerpo (cargando, error, vacío y la rejilla) va dentro de la
        // columna centrada de la cabecera, y el desplazamiento queda en el borde de la ventana.
        let key = super::feeds::streams_cache_key(Some(id), self.cfg.explore_language.as_deref());
        let streams = self.streams.get(&key).cloned();
        let empty_msg = empty_streams_message(true, self.cfg.explore_language.as_deref());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| match &streams {
                    Some(Loadable::Ready(list)) => {
                        if list.is_empty()
                            && let Some(msg) = empty_msg
                        {
                            ui.label(widgets::dim(msg));
                        }
                        self.stream_grid(ui, list, false);
                    }
                    Some(Loadable::Failed(e)) => {
                        ui.label(RichText::new(e).color(style::WARN));
                    }
                    _ => widgets::loading(ui),
                });
            });
    }

    pub(super) fn page_search(&mut self, ui: &mut egui::Ui, query: &str) {
        let mut direct = None;
        widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
            widgets::section_title(ui, &format!("Resultados para «{query}»"));
            if let Some(login) = super::tile::parse_channel(query)
                && ui
                    .add(widgets::accent_button(&format!(
                        "▶ Abrir directamente el canal «{login}»"
                    )))
                    .clicked()
            {
                direct = Some(login);
            }
        });
        if let Some(login) = direct {
            self.open_live(None, &login);
            return;
        }
        if !self.logged_in() {
            widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                ui.label(widgets::dim(
                    "Inicia sesión para buscar canales por nombre parcial, juego o título.",
                ));
            });
            return;
        }
        let results = match &self.search.1 {
            Loadable::Ready(r) => r.clone(),
            Loadable::Failed(e) => {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    ui.label(RichText::new(e).color(style::WARN));
                });
                return;
            }
            Loadable::Loading => {
                widgets::centered(ui, style::CONTENT_MAX_W, widgets::loading);
                return;
            }
            Loadable::Idle => return,
        };
        let mut pick = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    for r in &results {
                        let row = ui.horizontal(|ui| {
                            widgets::image(
                                ui,
                                &mut self.images,
                                &r.thumbnail_url,
                                ImgKind::Avatar,
                                egui::vec2(44.0, 44.0),
                                22,
                            );
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&r.display_name)
                                            .family(style::bold())
                                            .size(15.0),
                                    );
                                    if r.is_live {
                                        widgets::live_pill(ui, "EN DIRECTO");
                                    }
                                });
                                let sub = if r.game_name.is_empty() {
                                    r.title.clone()
                                } else {
                                    format!("{} · {}", r.game_name, r.title)
                                };
                                ui.add(egui::Label::new(widgets::dim(sub)).truncate());
                            });
                        });
                        let resp = ui.interact(
                            row.response.rect,
                            egui::Id::unique(("search_row", &r.id)),
                            Sense::click(),
                        );
                        if resp.hovered() {
                            ui.painter().rect_stroke(
                                row.response.rect.expand(2.0),
                                4,
                                egui::Stroke::new(1.0, style::accent()),
                                egui::StrokeKind::Outside,
                            );
                        }
                        // Clic: ver o página del canal; clic derecho: al mosaico si está en directo.
                        let secondary = resp.secondary_clicked();
                        if secondary || resp.clicked() {
                            let (login, name) = (&r.broadcaster_login, &r.display_name);
                            pick = Some(channel_pick(login, name, r.is_live, secondary));
                        }
                        ui.add_space(6.0);
                    }
                    if results.is_empty() {
                        ui.label(widgets::dim("Sin resultados."));
                    }
                });
            });
        if let Some(pick) = pick {
            self.apply_search_pick(pick);
        }
    }

    pub(super) fn page_channel(&mut self, ui: &mut egui::Ui, login: &str) {
        if !self.logged_in() {
            widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                widgets::section_title(ui, login);
                if ui.add(widgets::accent_button("▶ Ver directo")).clicked() {
                    self.open_live(None, login);
                }
                ui.add_space(10.0);
                self.login_required(ui, "ver los vídeos y clips del canal");
            });
            return;
        }
        let state = self.channel_pages.get(login).cloned();
        let mut retry = false;
        let mut watch = false;
        let mut mosaic = false;
        let mut toggle_fav = false;
        let is_fav = self.is_favorite(login);
        let mut vod: Option<helix::Video> = None;
        let mut clip: Option<helix::Clip> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::centered(ui, style::CONTENT_MAX_W, |ui| {
                    let data = match &state {
                        Some(Loadable::Ready(d)) => d,
                        Some(Loadable::Failed(e)) => {
                            ui.label(RichText::new(e).color(style::WARN));
                            retry = ui.button("Reintentar").clicked();
                            return;
                        }
                        _ => {
                            widgets::loading(ui);
                            return;
                        }
                    };
                    egui::Frame::new()
                        .fill(style::surface())
                        .stroke(egui::Stroke::new(1.0, style::border()))
                        .corner_radius(style::R_CARD)
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let av = widgets::avatar_large(
                                    ui,
                                    &mut self.images,
                                    &data.user.profile_image_url,
                                    &data.user.display_name,
                                    76.0,
                                );
                                if data.stream.is_some() {
                                    ui.painter().circle_stroke(
                                        av.rect.center(),
                                        40.0,
                                        egui::Stroke::new(2.5, style::LIVE),
                                    );
                                }
                                ui.add_space(8.0);
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(widgets::heading(&data.user.display_name, 24.0));
                                        if data.stream.is_some() {
                                            widgets::live_pill(ui, "EN DIRECTO");
                                        }
                                    });
                                    if let Some(s) = &data.stream {
                                        ui.label(RichText::new(&s.title).color(style::TEXT));
                                        ui.label(widgets::dim(format!(
                                            "{} · 👁 {} · {}",
                                            s.game_name,
                                            helix::compact_number(s.viewer_count),
                                            helix::uptime(&s.started_at)
                                        )));
                                    } else {
                                        ui.label(widgets::dim("Desconectado"));
                                    }
                                });
                            });
                            ui.horizontal(|ui| {
                                if data.stream.is_some() {
                                    if ui.add(widgets::accent_button("▶ Ver directo")).clicked() {
                                        watch = true;
                                    }
                                    if ui.button("⊞ Añadir al mosaico").clicked() {
                                        mosaic = true;
                                    }
                                }
                                let fav_btn = if is_fav {
                                    egui::Button::new(
                                        RichText::new("★ Favorito")
                                            .color(style::WARN)
                                            .family(style::bold()),
                                    )
                                    .stroke(egui::Stroke::new(1.0, style::WARN.gamma_multiply(0.6)))
                                } else {
                                    egui::Button::new("☆ Favorito")
                                };
                                if ui
                                    .add(fav_btn)
                                    .on_hover_text(if is_fav {
                                        "Quitar de favoritos"
                                    } else {
                                        "Fijar arriba en la barra lateral y Siguiendo"
                                    })
                                    .clicked()
                                {
                                    toggle_fav = true;
                                }
                                if ui
                                    .button("Abrir en Twitch")
                                    .on_hover_text("Seguir, suscribirse, bits…")
                                    .clicked()
                                {
                                    let _ = open::that(crate::streamlink::channel_url(login));
                                }
                            });
                        });
                    ui.add_space(12.0);
                    egui::Frame::new()
                        .fill(style::panel())
                        .stroke(egui::Stroke::new(1.0, style::border()))
                        .corner_radius(style::R_CARD)
                        .inner_margin(egui::Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.draw_about(ui, login);
                        });
                    ui.add_space(14.0);
                    widgets::section_title(ui, "Vídeos recientes");
                    if data.videos.is_empty() {
                        ui.label(widgets::dim("Este canal no tiene vídeos guardados."));
                    }
                    widgets::grid(ui, 260.0, usize::MAX, data.videos.len(), |ui, i, w| {
                        let v = &data.videos[i];
                        let thumb = v.thumbnail(384, 216);
                        let date = v.created_at.get(..10).unwrap_or("").to_string();
                        let line1 = format!("{} · 👁 {}", date, helix::compact_number(v.view_count));
                        let position = self.cfg.vod_positions.get(&v.id).copied();
                        let resume = position
                            .map(|p| format!("Continuar en {}", widgets::clock(p)))
                            .unwrap_or_default();
                        let progress = position
                            .zip(helix::parse_duration(&v.duration))
                            .map(|(p, total)| (p / total).clamp(0.0, 1.0) as f32);
                        let d = CardData {
                            thumb: &thumb,
                            kind: ImgKind::Thumbnail,
                            title: &v.title,
                            line1: &line1,
                            line2: &resume,
                            badge: None,
                            corner: Some(v.duration.clone()),
                            live: false,
                            avatar: None,
                            progress,
                            favorite: false,
                            tags: &[],
                        };
                        if let CardClick::Open = widgets::card(ui, &mut self.images, w, &d) {
                            vod = Some(v.clone());
                        }
                    });
                    ui.add_space(10.0);
                    widgets::section_title(ui, "Clips más vistos (30 días)");
                    if data.clips.is_empty() {
                        ui.label(widgets::dim("Sin clips recientes."));
                    }
                    widgets::grid(ui, 220.0, usize::MAX, data.clips.len(), |ui, i, w| {
                        let c = &data.clips[i];
                        let line1 = format!(
                            "👁 {} · por {}",
                            helix::compact_number(c.view_count),
                            c.creator_name
                        );
                        let d = CardData {
                            thumb: &c.thumbnail_url,
                            kind: ImgKind::Thumbnail,
                            title: &c.title,
                            line1: &line1,
                            line2: "",
                            badge: None,
                            corner: Some(format!("{:.0} s", c.duration)),
                            live: false,
                            avatar: None,
                            progress: None,
                            favorite: false,
                            tags: &[],
                        };
                        if let CardClick::Open = widgets::card(ui, &mut self.images, w, &d) {
                            clip = Some(c.clone());
                        }
                    });
                });
            });
        if retry {
            self.load_channel_page(login.to_string());
        }
        if watch {
            self.open_live(None, login);
        }
        if mosaic {
            self.add_to_mosaic(login);
        }
        if toggle_fav {
            self.toggle_favorite(login);
        }
        if let Some(v) = vod {
            self.open_vod(&v);
        }
        if let Some(c) = clip {
            self.open_clip(&c, login);
        }
    }
}

/// Dibuja la tarjeta de un directo y devuelve el clic realizado.
pub(super) fn stream_card_click(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    avatars: &HashMap<String, String>,
    s: &helix::Stream,
    width: f32,
    favorite: bool,
) -> CardClick {
    let thumb = if s.thumbnail_url.is_empty() || s.thumbnail_url.contains("404_processing") {
        String::new()
    } else {
        s.thumbnail(384, 216)
    };
    let viewers = helix::compact_number(s.viewer_count);
    let up = helix::uptime(&s.started_at);
    let avatar = avatars.get(&s.user_id).cloned().unwrap_or_default();
    let d = CardData {
        thumb: &thumb,
        kind: ImgKind::Thumbnail,
        title: &s.title,
        line1: &s.user_name,
        line2: &s.game_name,
        badge: Some("EN DIRECTO".into()),
        corner: Some(if up.is_empty() {
            viewers
        } else {
            format!("{viewers} · {up}")
        }),
        live: true,
        avatar: Some((&avatar, &s.user_name)),
        progress: None,
        favorite,
        tags: &s.tags,
    };
    widgets::card(ui, images, width, &d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_streams_message_distinguishes_language_filter_and_category() {
        assert_eq!(
            empty_streams_message(false, Some("es")),
            Some("No hay directos en este idioma ahora mismo.")
        );
        assert_eq!(
            empty_streams_message(true, Some("es")),
            Some("No hay directos en este idioma ahora mismo.")
        );
        assert_eq!(
            empty_streams_message(true, None),
            Some("No hay directos en esta categoría ahora mismo.")
        );
        assert_eq!(empty_streams_message(false, None), None);
    }

    #[test]
    fn explore_language_text_formats_selected_language_or_todos() {
        assert_eq!(explore_language_text(None), "Idioma: Todos");
        assert_eq!(explore_language_text(Some("es")), "Idioma: Español");
        assert_eq!(explore_language_text(Some("pt")), "Idioma: Português");
        assert_eq!(explore_language_text(Some("ko")), "Idioma: 한국어");
        assert_eq!(explore_language_text(Some("invalid")), "Idioma: Todos");
    }
}
