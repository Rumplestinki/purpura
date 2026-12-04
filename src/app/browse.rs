//! Barra superior, barra lateral (con mini reproductor) y páginas de navegación.

use std::collections::HashSet;

use eframe::egui::{self, RichText, Sense};

use super::rail::{SideAction, live_menu};
use super::widgets::{self, CardClick, CardData};
use super::{App, ExploreTab, Loadable, Page, style};

/// Si el usuario estrecha la barra lateral por debajo de esto, se reduce a avatares.
const COLLAPSE_BELOW: f32 = 170.0;

/// Caché del recuento exacto de canales seguidos desconectados, invalidada por versión.
#[derive(Debug, Default)]
pub(super) struct OfflineCountCache {
    followed_ver: u64,
    live_ver: u64,
    initialized: bool,
    count: usize,
    rebuilds: usize,
}

impl OfflineCountCache {
    pub(super) fn count(
        &mut self,
        followed_ver: u64,
        live_ver: u64,
        followed: &[helix::FollowedChannel],
        live: &[helix::Stream],
    ) -> usize {
        if self.initialized && self.followed_ver == followed_ver && self.live_ver == live_ver {
            return self.count;
        }
        let live_logins: HashSet<String> =
            live.iter().map(|s| s.user_login.to_lowercase()).collect();
        self.count = followed
            .iter()
            .filter(|c| !live_logins.contains(&c.broadcaster_login.to_lowercase()))
            .count();
        self.followed_ver = followed_ver;
        self.live_ver = live_ver;
        self.initialized = true;
        self.rebuilds += 1;
        self.count
    }
}

#[derive(Default)]
struct SideListActions {
    open: Option<String>,
    mosaic: Option<String>,
    channel_page: Option<String>,
    menu: Option<SideAction>,
}
use crate::helix;
use crate::images::ImgKind;

impl App {
    pub(super) fn draw_top_bar(&mut self, ui: &mut egui::Ui) {
        let resp = egui::Panel::top("top_bar")
            .exact_size(50.0)
            .frame(
                egui::Frame::new()
                    .fill(style::bg())
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if ui
                        .add_enabled(self.can_go_back(), widgets::ghost_button("←", 16.0))
                        .on_hover_text("Atrás (Retroceso)")
                        .clicked()
                    {
                        self.go_back();
                    }
                    ui.label(RichText::new("◆").size(18.0).color(style::accent()));
                    if self.layout.wordmark {
                        ui.label(widgets::heading("Purpura", 18.0));
                    }
                    ui.add_space(if self.layout.wordmark { 14.0 } else { 6.0 });
                    let pages = [("Siguiendo", Page::Following), ("Explorar", Page::Explore)];
                    for (label, page) in pages {
                        if widgets::nav_tab(ui, label, self.page == page, 15.0).clicked() {
                            self.navigate(page);
                        }
                    }
                    ui.add_space(if self.layout.wordmark { 14.0 } else { 6.0 });
                    let room = ui.available_width() - self.top_bar_right_width() - 12.0;
                    let search = widgets::search_field(
                        ui,
                        &mut self.search_input,
                        "🔍",
                        "Buscar canales",
                        room.clamp(120.0, 300.0),
                    );
                    if search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let q = self.search_input.clone();
                        self.run_search(q);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.top_bar_right(ui);
                    });
                });
            });
        let r = resp.response.rect;
        ui.painter().hline(
            r.x_range(),
            r.bottom(),
            egui::Stroke::new(1.0, style::border()),
        );
    }

    /// Ajustes, cuenta y «volver al directo», de derecha a izquierda.
    fn top_bar_right(&mut self, ui: &mut egui::Ui) {
        let settings = widgets::ghost_button("⚙", 17.0).selected(self.page == Page::Settings);
        if ui.add(settings).on_hover_text("Ajustes").clicked() {
            self.navigate(Page::Settings);
        }
        match self.session() {
            Some(s) => {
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
            None => {
                if ui.add(widgets::accent_button("Iniciar sesión")).clicked() {
                    self.navigate(Page::Settings);
                }
            }
        }
        if !self.tiles.is_empty() && self.page != Page::Watch {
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

    /// Ancho aproximado de lo que `top_bar_right` dibuja, para dar el resto al buscador.
    fn top_bar_right_width(&self) -> f32 {
        let mut w = 34.0; // ajustes
        w += match (self.session().is_some(), self.layout.username) {
            (true, true) => 130.0,
            (true, false) => 34.0,
            (false, _) => 120.0,
        };
        if !self.tiles.is_empty() && self.page != Page::Watch {
            w += if self.layout.username { 190.0 } else { 44.0 };
        }
        w
    }

    pub(super) fn mini_rect(&self) -> Option<egui::Rect> {
        self.mini_rect
    }

    pub(super) fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        if self.layout.rail {
            self.draw_rail(ui);
            return;
        }
        let resp = egui::Panel::left(("sidebar", self.sidebar_gen))
            .resizable(true)
            .default_size(self.cfg.sidebar_width)
            .size_range(140.0..=420.0)
            .frame(
                egui::Frame::new()
                    .fill(style::panel())
                    .inner_margin(egui::Margin::symmetric(8, 8)),
            )
            .show(ui, |ui| self.draw_side_lists(ui));
        let w = resp.response.rect.width();
        if super::user_resized(ui.ctx(), w, self.cfg.sidebar_width) {
            let before = *self.sidebar_drag_from.get_or_insert(self.cfg.sidebar_width);
            if w < COLLAPSE_BELOW {
                // Arrastrada casi hasta el borde: se queda sólo con los avatares. Se guarda el
                // ancho de antes del arrastre y el panel cambia de id para recuperarlo al
                // volver a abrirlo.
                self.set_sidebar_collapsed(true);
                self.cfg.sidebar_width = before;
                self.sidebar_gen += 1;
            } else {
                self.cfg.sidebar_width = w;
            }
            self.mark_dirty();
        }
        if !ui.ctx().input(|i| i.pointer.primary_down()) {
            self.sidebar_drag_from = None;
        }
    }

    fn draw_side_lists(&mut self, ui: &mut egui::Ui) {
        let mut actions = SideListActions::default();
        self.draw_side_open_bar(ui, &mut actions);
        let logged_in = self.logged_in();
        egui::ScrollArea::vertical()
            .id_salt("side_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if logged_in {
                    self.draw_side_followed(ui, &mut actions);
                } else {
                    self.draw_side_recent(ui, &mut actions);
                }
            });
        self.apply_side_list_actions(actions);
    }

    fn draw_side_open_bar(&mut self, ui: &mut egui::Ui, actions: &mut SideListActions) {
        let mut collapse = false;
        ui.horizontal(|ui| {
            ui.label(widgets::overline("ABRIR CANAL"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                collapse = ui
                    .add(widgets::ghost_button("«", 15.0))
                    .on_hover_text("Reducir la barra a avatares (o arrastra su borde)")
                    .clicked();
            });
        });
        if collapse {
            self.set_sidebar_collapsed(true);
        }
        let row = egui::vec2(ui.available_width(), 28.0);
        ui.allocate_ui_with_layout(
            row,
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(widgets::ghost_button("⊞", 14.0))
                    .on_hover_text("Añadir al mosaico")
                    .clicked()
                {
                    actions.mosaic = Some(self.open_input.clone());
                }
                let play = ui
                    .add(widgets::ghost_button("▶", 13.0))
                    .on_hover_text("Ver")
                    .clicked();
                let width = ui.available_width();
                let edit =
                    widgets::search_field(ui, &mut self.open_input, "#", "nombre o enlace", width);
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if play || enter {
                    actions.open = Some(self.open_input.clone());
                }
            },
        );
        ui.add_space(6.0);
    }

    fn draw_side_followed(&mut self, ui: &mut egui::Ui, actions: &mut SideListActions) {
        ui.label(widgets::overline(format!(
            "EN DIRECTO · {}",
            self.followed_live.len()
        )));
        if self.followed_live.is_empty() {
            ui.label(widgets::dim("Ninguno de tus canales está en directo.").size(12.0));
        }
        let watching: HashSet<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.source.as_ref().map(|s| s.login().to_lowercase()))
            .collect();
        for s in &self.followed_live {
            let avatar = self
                .avatars
                .get(&s.user_id)
                .map(String::as_str)
                .unwrap_or("");
            let muted = self
                .cfg
                .muted_channels
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&s.user_login));
            let selected = watching.contains(&s.user_login.to_lowercase());
            let r = side_row(
                ui,
                &mut self.images,
                avatar,
                &s.user_name,
                &s.game_name,
                Some(s.viewer_count),
                selected,
            );
            if r.clicked() {
                actions.open = Some(s.user_login.clone());
            }
            if let Some(a) = live_menu(&r, &s.user_login, muted) {
                actions.menu = Some(a);
            }
            r.on_hover_text(&s.title);
        }
        ui.add_space(8.0);
        self.draw_side_offline(ui, actions);
    }

    fn draw_side_offline(&mut self, ui: &mut egui::Ui, actions: &mut SideListActions) {
        let offline_count = self.offline_count_cache.count(
            self.followed_ver,
            self.followed_live_ver,
            &self.followed,
            &self.followed_live,
        );
        egui::CollapsingHeader::new(widgets::overline(format!(
            "DESCONECTADOS · {offline_count}"
        )))
        .id_salt("offline_list")
        .default_open(false)
        .show(ui, |ui| {
            let live_logins: HashSet<String> = self
                .followed_live
                .iter()
                .map(|s| s.user_login.to_lowercase())
                .collect();
            for c in self
                .followed
                .iter()
                .filter(|c| !live_logins.contains(&c.broadcaster_login.to_lowercase()))
            {
                let avatar = self
                    .avatars
                    .get(&c.broadcaster_id)
                    .map(String::as_str)
                    .unwrap_or("");
                let r = side_row(
                    ui,
                    &mut self.images,
                    avatar,
                    &c.broadcaster_name,
                    "",
                    None,
                    false,
                );
                if r.clicked() {
                    actions.channel_page = Some(c.broadcaster_login.clone());
                }
            }
        });
    }

    fn draw_side_recent(&mut self, ui: &mut egui::Ui, actions: &mut SideListActions) {
        ui.label(widgets::overline("RECIENTES"));
        if self.cfg.recent_channels.is_empty() {
            ui.label(widgets::dim("Aún no has visto ningún canal.").size(12.0));
        }
        for c in &self.cfg.recent_channels {
            let r = ui.add(egui::Button::new(RichText::new(c).size(14.0)).frame(false));
            if r.clicked() {
                actions.open = Some(c.clone());
            }
            r.context_menu(|ui| {
                if ui.button("⊞ Añadir al mosaico").clicked() {
                    actions.mosaic = Some(c.clone());
                    ui.close();
                }
            });
        }
        ui.add_space(10.0);
        ui.label(
            widgets::dim("Inicia sesión para ver tus canales seguidos, explorar y recibir avisos.")
                .size(12.0),
        );
    }

    fn apply_side_list_actions(&mut self, actions: SideListActions) {
        if let Some(c) = actions.open {
            self.open_input.clear();
            self.open_live(None, &c);
        }
        if let Some(c) = actions.mosaic {
            self.open_input.clear();
            self.add_to_mosaic(&c);
        }
        if let Some(c) = actions.channel_page {
            self.navigate(Page::Channel(c.to_lowercase()));
        }
        if let Some(a) = actions.menu {
            self.apply_side_action(a);
        }
    }

    // ------------------------------------------------------------ páginas

    fn guest_hero(&mut self, ui: &mut egui::Ui) {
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

    pub(super) fn page_following(&mut self, ui: &mut egui::Ui) {
        if !self.logged_in() {
            egui::ScrollArea::vertical().show(ui, |ui| self.guest_hero(ui));
            return;
        }
        ui.horizontal(|ui| {
            ui.label(widgets::heading("En directo", 22.0));
            widgets::tag(
                ui,
                &self.followed_live.len().to_string(),
                egui::Color32::WHITE,
                style::LIVE,
            );
            ui.label(widgets::dim("de los canales que sigues"));
            if ui
                .add(widgets::ghost_button("⟳", 15.0))
                .on_hover_text("Actualizar")
                .clicked()
            {
                self.poll_followed(true);
            }
        });
        ui.add_space(8.0);
        if let Some(e) = &self.followed_error {
            ui.label(RichText::new(e).color(style::WARN));
        }
        let live = self.followed_live.clone();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if live.is_empty() {
                    widgets::empty_state(
                        ui,
                        "🌙",
                        "Ninguno de tus canales está en directo",
                        "Te avisaremos cuando empiecen. Mientras tanto, mira qué hay en Explorar.",
                    );
                } else {
                    self.stream_grid(ui, &live);
                }
                self.continue_watching(ui);
            });
    }

    /// Vídeos empezados: clic para seguir donde se dejó, clic derecho para quitarlo.
    fn continue_watching(&mut self, ui: &mut egui::Ui) {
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
        widgets::grid(ui, 260.0, items.len(), |ui, i, w| {
            let (e, pos) = &items[i];
            let thumb = e
                .thumbnail_url
                .replace("%{width}", "440")
                .replace("%{height}", "248");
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

    fn stream_grid(&mut self, ui: &mut egui::Ui, streams: &[helix::Stream]) {
        let mut open = None;
        let mut mosaic = None;
        widgets::grid(ui, 280.0, streams.len(), |ui, i, w| {
            let s = &streams[i];
            let thumb = s.thumbnail(440, 248);
            let viewers = helix::compact_number(s.viewer_count);
            let up = helix::uptime(&s.started_at);
            let avatar = self.avatars.get(&s.user_id).cloned().unwrap_or_default();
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
            };
            match widgets::card(ui, &mut self.images, w, &d) {
                CardClick::Open => open = Some(s.user_login.clone()),
                CardClick::Secondary => mosaic = Some(s.user_login.clone()),
                CardClick::None => {}
            }
        });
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
            "🔒",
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

    pub(super) fn page_explore(&mut self, ui: &mut egui::Ui) {
        if !self.logged_in() {
            self.login_required(ui, "explorar categorías y directos populares");
            return;
        }
        ui.horizontal(|ui| {
            for (label, tab) in [
                ("Categorías", ExploreTab::Categories),
                ("Directos populares", ExploreTab::Streams),
            ] {
                if widgets::nav_tab(ui, label, self.explore_tab == tab, 15.0).clicked() {
                    self.explore_tab = tab;
                }
            }
            if ui
                .add(widgets::ghost_button("⟳", 15.0))
                .on_hover_text("Actualizar")
                .clicked()
            {
                self.load_top_games();
                self.load_streams("top".into(), None);
            }
        });
        ui.add_space(10.0);
        match self.explore_tab {
            ExploreTab::Categories => {
                let games = match &self.top_games {
                    Loadable::Ready(g) => g.clone(),
                    Loadable::Failed(e) => {
                        ui.label(RichText::new(e).color(style::WARN));
                        return;
                    }
                    _ => {
                        ui.spinner();
                        return;
                    }
                };
                let mut go = None;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        widgets::grid(ui, 150.0, games.len(), |ui, i, w| {
                            let g = &games[i];
                            let url = g.box_art(188, 250);
                            if widgets::box_art(ui, &mut self.images, &url, &g.name, w) {
                                go = Some(Page::Category {
                                    id: g.id.clone(),
                                    name: g.name.clone(),
                                });
                            }
                        });
                    });
                if let Some(p) = go {
                    self.navigate(p);
                }
            }
            ExploreTab::Streams => {
                let streams = match self.streams.get("top") {
                    Some(Loadable::Ready(s)) => s.clone(),
                    Some(Loadable::Failed(e)) => {
                        ui.label(RichText::new(e).color(style::WARN));
                        return;
                    }
                    _ => {
                        ui.spinner();
                        return;
                    }
                };
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.stream_grid(ui, &streams));
            }
        }
    }

    pub(super) fn page_category(&mut self, ui: &mut egui::Ui, id: &str, name: &str) {
        if !self.logged_in() {
            self.login_required(ui, "ver categorías");
            return;
        }
        ui.horizontal(|ui| {
            widgets::section_title(ui, name);
            if ui.button("⟳").clicked() {
                self.load_streams(id.to_string(), Some(id.to_string()));
            }
        });
        let streams = match self.streams.get(id) {
            Some(Loadable::Ready(s)) => s.clone(),
            Some(Loadable::Failed(e)) => {
                ui.label(RichText::new(e).color(style::WARN));
                return;
            }
            _ => {
                ui.spinner();
                return;
            }
        };
        if streams.is_empty() {
            ui.label(widgets::dim(
                "No hay directos en esta categoría ahora mismo.",
            ));
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.stream_grid(ui, &streams));
    }

    pub(super) fn page_search(&mut self, ui: &mut egui::Ui, query: &str) {
        widgets::section_title(ui, &format!("Resultados para «{query}»"));
        if let Some(login) = super::player::parse_channel(query)
            && ui
                .add(widgets::accent_button(&format!(
                    "▶ Abrir directamente el canal «{login}»"
                )))
                .clicked()
        {
            self.open_live(None, &login);
            return;
        }
        if !self.logged_in() {
            ui.label(widgets::dim(
                "Inicia sesión para buscar canales por nombre parcial, juego o título.",
            ));
            return;
        }
        let results = match &self.search.1 {
            Loadable::Ready(r) => r.clone(),
            Loadable::Failed(e) => {
                ui.label(RichText::new(e).color(style::WARN));
                return;
            }
            Loadable::Loading => {
                ui.spinner();
                return;
            }
            Loadable::Idle => return,
        };
        let mut open = None;
        let mut channel = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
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
                    if resp.clicked() {
                        if r.is_live {
                            open = Some(r.broadcaster_login.clone());
                        } else {
                            channel = Some(r.broadcaster_login.clone());
                        }
                    }
                    ui.add_space(6.0);
                }
                if results.is_empty() {
                    ui.label(widgets::dim("Sin resultados."));
                }
            });
        if let Some(c) = open {
            self.open_live(None, &c);
        }
        if let Some(c) = channel {
            self.navigate(Page::Channel(c));
        }
    }

    pub(super) fn page_channel(&mut self, ui: &mut egui::Ui, login: &str) {
        if !self.logged_in() {
            widgets::section_title(ui, login);
            if ui.add(widgets::accent_button("▶ Ver directo")).clicked() {
                self.open_live(None, login);
            }
            ui.add_space(10.0);
            self.login_required(ui, "ver los vídeos y clips del canal");
            return;
        }
        let data = match self.channel_pages.get(login) {
            Some(Loadable::Ready(d)) => d.clone(),
            Some(Loadable::Failed(e)) => {
                ui.label(RichText::new(e).color(style::WARN));
                if ui.button("Reintentar").clicked() {
                    self.load_channel_page(login.to_string());
                }
                return;
            }
            _ => {
                ui.spinner();
                return;
            }
        };
        let mut watch = false;
        let mut mosaic = false;
        let mut vod: Option<helix::Video> = None;
        let mut clip: Option<helix::Clip> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(style::surface())
                    .stroke(egui::Stroke::new(1.0, style::border()))
                    .corner_radius(style::R_CARD)
                    .inner_margin(egui::Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let av = widgets::avatar(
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
                widgets::grid(ui, 260.0, data.videos.len(), |ui, i, w| {
                    let v = &data.videos[i];
                    let thumb = v.thumbnail(440, 248);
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
                widgets::grid(ui, 220.0, data.clips.len(), |ui, i, w| {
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
                    };
                    if let CardClick::Open = widgets::card(ui, &mut self.images, w, &d) {
                        clip = Some(c.clone());
                    }
                });
            });
        if watch {
            self.open_live(None, login);
        }
        if mosaic {
            self.add_to_mosaic(login);
        }
        if let Some(v) = vod {
            self.open_vod(&v);
        }
        if let Some(c) = clip {
            self.open_clip(&c, login);
        }
    }
}

/// Fila de la barra lateral: avatar, nombre, juego y espectadores.
/// Fila de la barra lateral: avatar, nombre, categoría y espectadores. `selected` marca el
/// canal que se está viendo.
fn side_row(
    ui: &mut egui::Ui,
    images: &mut crate::images::ImageCache,
    avatar: &str,
    name: &str,
    sub: &str,
    viewers: Option<u64>,
    selected: bool,
) -> egui::Response {
    let height = if sub.is_empty() { 38.0 } else { 46.0 };
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("row"), resp.hovered(), 0.1);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(
            rect,
            style::R_CONTROL,
            style::accent_dim().gamma_multiply(0.6),
        );
    } else if t > 0.0 {
        painter.rect_filled(rect, style::R_CONTROL, style::hover().gamma_multiply(t));
    }
    let av = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 22.0, rect.center().y),
        egui::vec2(32.0, 32.0),
    );
    widgets::paint_avatar(ui, images, av, avatar, name);

    let painter = ui.painter();
    let mut right = rect.right() - 8.0;
    if let Some(v) = viewers {
        let count = painter.layout_no_wrap(
            helix::compact_number(v),
            egui::FontId::proportional(12.0),
            style::TEXT_DIM,
        );
        let y = rect.top() + 7.0;
        right -= count.size().x;
        painter.galley(egui::pos2(right, y), count, style::TEXT_DIM);
        painter.circle_filled(egui::pos2(right - 7.0, y + 8.0), 3.5, style::LIVE);
        right -= 16.0;
    }
    let x = av.right() + 10.0;
    let max_w = (right - x).max(10.0);
    let top = if sub.is_empty() {
        rect.center().y - 9.0
    } else {
        rect.top() + 6.0
    };
    let title = truncated(painter, name, style::bold_font(13.5), style::TEXT, max_w);
    painter.galley(egui::pos2(x, top), title, style::TEXT);
    if !sub.is_empty() {
        let width = rect.right() - 8.0 - x;
        let sub = truncated(
            painter,
            sub,
            egui::FontId::proportional(12.0),
            style::TEXT_DIM,
            width,
        );
        painter.galley(egui::pos2(x, top + 19.0), sub, style::TEXT_DIM);
    }
    resp
}

/// Texto de una línea recortado con «…» al ancho dado.
fn truncated(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat::simple(font, color),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    painter.layout_job(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn followed_channel(login: &str) -> helix::FollowedChannel {
        helix::FollowedChannel {
            broadcaster_id: format!("id-{login}"),
            broadcaster_login: login.into(),
            broadcaster_name: login.into(),
        }
    }

    fn live_stream(login: &str) -> helix::Stream {
        helix::Stream {
            user_id: format!("id-{login}"),
            user_login: login.into(),
            user_name: login.into(),
            game_id: String::new(),
            game_name: String::new(),
            title: String::new(),
            viewer_count: 0,
            started_at: String::new(),
            thumbnail_url: String::new(),
        }
    }

    #[test]
    fn offline_count_cache_is_exact_and_rebuilds_only_on_version_change() {
        /// Versión inicial de las listas seguidas y en directo.
        const VER_UNO: u64 = 1;
        /// Versión tras llegar una actualización en directo.
        const VER_DOS: u64 = 2;
        /// Canales seguidos desconectados esperados inicialmente (`beta` y `gamma`).
        const EXPECTED_OFFLINE_FIRST: usize = 2;
        /// Canales seguidos desconectados tras ponerse `beta` en directo (`gamma`).
        const EXPECTED_OFFLINE_SECOND: usize = 1;
        /// Reconstrucciones antes y después de cambiar versión.
        const ONE_REBUILD: usize = 1;
        const TWO_REBUILDS: usize = 2;

        let followed = vec![
            followed_channel("alfa"),
            followed_channel("beta"),
            followed_channel("gamma"),
        ];
        // Incluye un directo cuyo login no aparece aún en `followed`: una resta simple fallaría.
        let mut live = vec![live_stream("ALFA"), live_stream("nuevo_seguido")];
        let mut cache = OfflineCountCache::default();

        assert_eq!(
            cache.count(VER_UNO, VER_UNO, &followed, &live),
            EXPECTED_OFFLINE_FIRST
        );
        assert_eq!(
            cache.count(VER_UNO, VER_UNO, &followed, &live),
            EXPECTED_OFFLINE_FIRST
        );
        assert_eq!(
            cache.rebuilds, ONE_REBUILD,
            "sin cambios de versión no debe recalcular"
        );

        live.push(live_stream("beta"));
        assert_eq!(
            cache.count(VER_UNO, VER_DOS, &followed, &live),
            EXPECTED_OFFLINE_SECOND
        );
        assert_eq!(
            cache.rebuilds, TWO_REBUILDS,
            "al cambiar la versión de directos debe recalcular"
        );
    }
}
