//! Barra lateral con el buscador rápido, canales seguidos y recientes.

use std::collections::HashSet;

use eframe::egui::{self, RichText, Sense};

use super::rail::{SideAction, live_menu};
use super::widgets;
use super::{App, Page, style};
use crate::helix;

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

impl App {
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
                    actions.mosaic = Some(self.open_channel_target());
                }
                let play = ui
                    .add(widgets::ghost_button("▶", 13.0))
                    .on_hover_text("Ver")
                    .clicked();
                let width = ui.available_width();
                let field = self.open_channel_field(ui, width, row.x);
                if play {
                    actions.open = Some(self.open_channel_target());
                } else if let Some(c) = field.chosen {
                    actions.open = Some(c);
                }
            },
        );
        self.open_channel_hint(ui);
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
            let favorite = super::events::is_favorite(&s.user_login, &self.cfg.favorite_channels);
            let selected = watching.contains(&s.user_login.to_lowercase());
            let r = side_row(
                ui,
                &mut self.images,
                avatar,
                &s.user_name,
                &s.game_name,
                Some(s.viewer_count),
                selected,
                favorite,
            );
            if r.clicked() {
                actions.open = Some(s.user_login.clone());
            }
            if let Some(a) = live_menu(&r, &s.user_login, muted, favorite) {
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
                let favorite =
                    super::events::is_favorite(&c.broadcaster_login, &self.cfg.favorite_channels);
                let r = side_row(
                    ui,
                    &mut self.images,
                    avatar,
                    &c.broadcaster_name,
                    "",
                    None,
                    false,
                    favorite,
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
            self.clear_open_input();
            self.open_live(None, &c);
        }
        if let Some(c) = actions.mosaic {
            self.clear_open_input();
            self.add_to_mosaic(&c);
        }
        if let Some(c) = actions.channel_page {
            self.navigate(Page::Channel(c.to_lowercase()));
        }
        if let Some(a) = actions.menu {
            self.apply_side_action(a);
        }
    }
}

/// Fila de la barra lateral: avatar, nombre, categoría y espectadores. `selected` marca el
/// canal que se está viendo y `favorite` pinta una estrella junto al nombre.
#[allow(clippy::too_many_arguments)]
fn side_row(
    ui: &mut egui::Ui,
    images: &mut crate::images::ImageCache,
    avatar: &str,
    name: &str,
    sub: &str,
    viewers: Option<u64>,
    selected: bool,
    favorite: bool,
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
    let top = if sub.is_empty() {
        rect.center().y - 9.0
    } else {
        rect.top() + 6.0
    };
    let mut name_x = x;
    if favorite {
        let star = painter.layout_no_wrap(
            "★".to_string(),
            egui::FontId::proportional(11.5),
            style::WARN,
        );
        let star_w = star.size().x + 4.0;
        painter.galley(egui::pos2(name_x, top + 1.5), star, style::WARN);
        name_x += star_w;
    }
    let max_w = (right - name_x).max(10.0);
    let title = truncated(painter, name, style::bold_font(13.5), style::TEXT, max_w);
    painter.galley(egui::pos2(name_x, top), title, style::TEXT);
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
pub(super) fn truncated(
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
            tags: Vec::new(),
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
