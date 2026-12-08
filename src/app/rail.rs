//! Barra lateral reducida a avatares (ventanas estrechas o por elección del usuario) y menú
//! de los canales de la barra lateral.

use eframe::egui::{self, RichText, Sense};

use super::layout::RAIL_W;
use super::{App, Page, style, widgets};

/// Lado de cada avatar de la barra reducida.
const RAIL_AVATAR: f32 = 38.0;

/// Lo que se puede pedir desde una fila de canal de la barra lateral.
pub(super) enum SideAction {
    Open(String),
    Mosaic(String),
    Channel(String),
    ToggleFavorite(String),
    ToggleMute(String),
}

/// Menú contextual de un canal en directo de la barra lateral.
pub(super) fn live_menu(
    r: &egui::Response,
    login: &str,
    muted: bool,
    favorite: bool,
) -> Option<SideAction> {
    let mut action = None;
    r.context_menu(|ui| {
        let items = [
            ("▶ Ver", SideAction::Open(login.to_string())),
            ("⊞ Añadir al mosaico", SideAction::Mosaic(login.to_string())),
            ("Ver canal y vídeos", SideAction::Channel(login.to_string())),
            (
                if favorite {
                    "★ Quitar de favoritos"
                } else {
                    "☆ Añadir a favoritos"
                },
                SideAction::ToggleFavorite(login.to_string()),
            ),
            (
                if muted {
                    "🔔 Activar avisos"
                } else {
                    "🔕 Silenciar avisos"
                },
                SideAction::ToggleMute(login.to_string()),
            ),
        ];
        for (label, a) in items {
            if ui.button(label).clicked() {
                action = Some(a);
                ui.close();
            }
        }
    });
    action
}

impl App {
    /// ¿Barra lateral reducida? Viendo un directo cuenta una preferencia aparte (por defecto
    /// reducida, para dar más sitio al vídeo); en el resto de páginas, la de siempre.
    pub(super) fn sidebar_collapsed(&self) -> bool {
        if self.page == Page::Watch && !self.tiles.is_empty() {
            self.cfg.rail_when_watching
        } else {
            self.cfg.sidebar_collapsed
        }
    }

    pub(super) fn set_sidebar_collapsed(&mut self, collapsed: bool) {
        if self.page == Page::Watch && !self.tiles.is_empty() {
            self.cfg.rail_when_watching = collapsed;
        } else {
            self.cfg.sidebar_collapsed = collapsed;
        }
        self.mark_dirty();
    }

    pub(super) fn apply_side_action(&mut self, action: SideAction) {
        match action {
            SideAction::Open(c) => {
                self.clear_open_input();
                self.open_live(None, &c);
            }
            SideAction::Mosaic(c) => {
                self.clear_open_input();
                self.add_to_mosaic(&c);
            }
            SideAction::Channel(c) => self.navigate(Page::Channel(c.to_lowercase())),
            SideAction::ToggleFavorite(c) => self.toggle_favorite(&c),
            SideAction::ToggleMute(c) => {
                let c = c.to_lowercase();
                if let Some(pos) = self.cfg.muted_channels.iter().position(|m| m == &c) {
                    self.cfg.muted_channels.remove(pos);
                } else {
                    self.cfg.muted_channels.push(c);
                }
                self.mark_dirty();
            }
        }
    }

    /// Barra lateral de sólo avatares: canales en directo (o recientes sin sesión).
    pub(super) fn draw_rail(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("rail")
            .exact_size(RAIL_W)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(style::panel())
                    .inner_margin(egui::Margin::symmetric(0, 8)),
            )
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    if !self.layout.rail_forced
                        && ui
                            .add(widgets::ghost_button("»", 15.0))
                            .on_hover_text("Mostrar la lista completa")
                            .clicked()
                    {
                        self.set_sidebar_collapsed(false);
                    }
                    self.rail_open_button(ui);
                    ui.add_space(4.0);
                    let sep = ui.available_rect_before_wrap();
                    ui.painter().hline(
                        sep.x_range().shrink(14.0),
                        sep.top(),
                        egui::Stroke::new(1.0, style::border()),
                    );
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .id_salt("rail_scroll")
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| self.rail_channels(ui));
                });
            });
    }

    /// Botón «#» que despliega el campo para abrir un canal por nombre.
    fn rail_open_button(&mut self, ui: &mut egui::Ui) {
        let mut open = None;
        // Se cierra sólo al pulsar fuera: dentro hay un cuadro de texto y sugerencias.
        let config = egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (r, _) = egui::containers::menu::MenuButton::new(
            RichText::new("#").size(17.0).family(style::bold()),
        )
        .config(config)
        .ui(ui, |ui| {
            ui.set_min_width(260.0);
            ui.label(widgets::overline("ABRIR CANAL"));
            let field = self.open_channel_field(ui, 260.0, 260.0);
            field.response.request_focus();
            self.open_channel_hint(ui);
            if let Some(c) = field.chosen {
                open = Some(SideAction::Open(c));
                ui.close();
            }
            ui.horizontal(|ui| {
                if ui.add(widgets::accent_button("▶ Ver")).clicked() {
                    open = Some(SideAction::Open(self.open_channel_target()));
                    ui.close();
                }
                if ui.button("⊞ Añadir al mosaico").clicked() {
                    open = Some(SideAction::Mosaic(self.open_channel_target()));
                    ui.close();
                }
            });
        });
        r.on_hover_text("Abrir un canal por nombre");
        if let Some(a) = open {
            self.apply_side_action(a);
        }
    }

    fn rail_channels(&mut self, ui: &mut egui::Ui) {
        let mut action = None;
        if self.logged_in() {
            let watching: Vec<String> = self
                .tiles
                .iter()
                .filter_map(|t| t.source.as_ref().map(|s| s.login().to_lowercase()))
                .collect();
            for s in self.followed_live.clone() {
                let url = self.avatars.get(&s.user_id).cloned().unwrap_or_default();
                let selected = watching.contains(&s.user_login.to_lowercase());
                let favorite = self.is_favorite(&s.user_login);
                let r = self.rail_avatar(ui, &url, &s.user_name, true, selected, favorite);
                let muted = self
                    .cfg
                    .muted_channels
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&s.user_login));
                if let Some(a) = live_menu(&r, &s.user_login, muted, favorite) {
                    action = Some(a);
                }
                let tip = format!(
                    "{} · {}\n{} espectadores\n{}",
                    s.user_name,
                    s.game_name,
                    crate::helix::compact_number(s.viewer_count),
                    s.title
                );
                if r.on_hover_text(tip).clicked() {
                    action = Some(SideAction::Open(s.user_login.clone()));
                }
            }
            if self.followed_live.is_empty() {
                ui.label(widgets::faint("—"))
                    .on_hover_text("Ninguno de tus canales está en directo");
            }
        } else {
            for c in self.cfg.recent_channels.clone() {
                let favorite = self.is_favorite(&c);
                let r = self.rail_avatar(ui, "", &c, false, false, favorite);
                if r.on_hover_text(&c).clicked() {
                    action = Some(SideAction::Open(c.clone()));
                }
            }
        }
        if let Some(a) = action {
            self.apply_side_action(a);
        }
    }

    /// Avatar redondo con fondo al pasar el ratón, borde si se está viendo, estrella si es
    /// favorito y punto rojo si está en directo.
    fn rail_avatar(
        &mut self,
        ui: &mut egui::Ui,
        url: &str,
        name: &str,
        live: bool,
        selected: bool,
        favorite: bool,
    ) -> egui::Response {
        let (rect, r) =
            ui.allocate_exact_size(egui::vec2(RAIL_W, RAIL_AVATAR + 8.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return r;
        }
        let face =
            egui::Rect::from_center_size(rect.center(), egui::vec2(RAIL_AVATAR, RAIL_AVATAR));
        if r.hovered() || selected {
            let bg = if selected {
                style::panel_hi()
            } else {
                style::hover()
            };
            ui.painter()
                .rect_filled(rect.shrink2(egui::vec2(8.0, 0.0)), style::R_CONTROL, bg);
        }
        widgets::paint_avatar(ui, &mut self.images, face, url, name);
        if selected {
            ui.painter().circle_stroke(
                face.center(),
                RAIL_AVATAR / 2.0 + 1.5,
                egui::Stroke::new(2.0, style::accent()),
            );
        }
        if favorite {
            let star = face.right_top() + egui::vec2(-3.0, 3.0);
            ui.painter().circle_filled(star, 6.0, style::panel());
            ui.painter().text(
                star,
                egui::Align2::CENTER_CENTER,
                "★",
                egui::FontId::proportional(11.0),
                style::WARN,
            );
        }
        if live {
            let dot = face.right_bottom() - egui::vec2(4.0, 4.0);
            ui.painter().circle_filled(dot, 5.5, style::panel());
            ui.painter().circle_filled(dot, 4.0, style::LIVE);
        }
        r
    }
}
