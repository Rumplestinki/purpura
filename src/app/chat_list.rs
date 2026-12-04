//! Lista de mensajes del chat y su barra de opciones: filtros (bots, palabras, usuarios
//! ignorados, sólo menciones), densidad de las líneas, chat combinado del mosaico (los
//! mensajes de todos los directos, ordenados por hora) y chat en ventana aparte.

use eframe::egui;

use super::chat_view::LineAction;
use super::{App, ChannelChat, widgets};
use crate::chat::{ChatLine, contains_any_ci};

/// Mensajes que se dibujan como máximo (los demás se conservan para los momentos y el historial).
const VISIBLE_LINES: usize = 220;
/// Alto aproximado de una línea de chat, para saber si está a la vista antes de dibujarla.
/// Generoso a propósito: un mensaje largo que empieza por encima del borde puede tener
/// emotes a la vista.
const LINE_PROBE_H: f32 = 160.0;

/// Densidades del chat: (clave, nombre).
pub const DENSITIES: [(u8, &str); 3] = [(0, "Compacta"), (1, "Normal"), (2, "Cómoda")];

/// Separación vertical entre mensajes y margen interior de cada uno.
pub fn density_spacing(density: u8) -> (f32, i8) {
    match density {
        0 => (0.0, 0),
        2 => (5.0, 3),
        _ => (1.0, 1),
    }
}

/// Filtros que decide el usuario; se aplican al dibujar (quitar un filtro recupera los mensajes).
pub struct LineFilter<'a> {
    pub me: &'a str,
    pub only_mentions: bool,
    pub hide_bots: bool,
    pub bots: &'a [String],
    pub hidden_words: &'a [String],
    pub ignored: &'a [String],
}

impl LineFilter<'_> {
    pub fn shows(&self, line: &ChatLine) -> bool {
        let login = line.login.as_str();
        if self.ignored.iter().any(|u| u == login) {
            return false;
        }
        if self.hide_bots && self.bots.iter().any(|b| b.eq_ignore_ascii_case(login)) {
            return false;
        }
        if !self.hidden_words.is_empty() && contains_any_ci(&line.text, self.hidden_words) {
            return false;
        }
        // Sólo menciones: lo que me nombra, lo que escribo yo y los avisos de la app.
        !self.only_mentions || line.mention || login.is_empty() || login == self.me
    }
}

impl App {
    /// Chat combinado del mosaico activo: hay varios directos y el usuario lo ha pedido.
    pub(super) fn combined_chat_active(&self) -> bool {
        self.cfg.mosaic_chat_combined && self.mosaic_chat_logins().len() > 1
    }

    /// Canales con chat de los reproductores abiertos, sin repetir.
    pub(super) fn mosaic_chat_logins(&self) -> Vec<String> {
        let mut logins: Vec<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.chat_login().map(str::to_string))
            .collect();
        logins.dedup();
        logins
    }

    /// Dibuja los mensajes y devuelve lo que se ha pulsado en ellos.
    pub(super) fn draw_chat_list(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        list_h: f32,
    ) -> Vec<LineAction> {
        // En el chat combinado se sacan un momento los demás chats del mosaico para poder
        // leer sus mensajes mientras se dibuja (dibujar necesita `&mut self`).
        let others: Vec<ChannelChat> = if self.combined_chat_active() {
            self.mosaic_chat_logins()
                .into_iter()
                .filter(|l| *l != chat.login)
                .filter_map(|l| self.chats.remove(&l))
                .collect()
        } else {
            Vec::new()
        };
        let jump = std::mem::take(&mut chat.jump_bottom);
        let (actions, paused) = self.draw_lines(ui, chat, &others, list_h, jump);
        for c in others {
            self.chats.insert(c.login.clone(), c);
        }
        if let Some(r) = paused {
            let pos = egui::pos2(r.center().x - 80.0, r.bottom() - 20.0);
            let btn = egui::Area::new(egui::Id::unique(("chat_paused", chat.login.as_str())))
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    ui.add(widgets::accent_button("⏸ Chat en pausa · ir al final"))
                });
            if btn.inner.clicked() {
                chat.jump_bottom = true;
                ui.ctx().request_repaint();
            }
        }
        actions
    }

    /// Devuelve las acciones y, si el usuario ha subido (chat «en pausa»), la zona visible.
    fn draw_lines(
        &mut self,
        ui: &mut egui::Ui,
        chat: &ChannelChat,
        others: &[ChannelChat],
        list_h: f32,
        jump: bool,
    ) -> (Vec<LineAction>, Option<egui::Rect>) {
        let me = self.session().map(|s| s.login).unwrap_or_default();
        let filter = LineFilter {
            me: &me,
            only_mentions: chat.only_mentions,
            hide_bots: self.cfg.hide_bots,
            bots: &self.cfg.bot_names,
            hidden_words: &self.cfg.hidden_words,
            ignored: &self.cfg.ignored_users,
        };
        let combined = !others.is_empty();
        let mut lines: Vec<&ChatLine> = chat
            .lines
            .iter()
            .chain(others.iter().flat_map(|c| c.lines.iter()))
            .filter(|l| filter.shows(l))
            .collect();
        if combined {
            // Cada chat ya va en orden; la ordenación estable respeta el orden de llegada.
            lines.sort_by_key(|l| l.time);
        }
        let skip = lines.len().saturating_sub(VISIBLE_LINES);
        let font = self.cfg.chat_font_size;
        let (gap, margin) = density_spacing(self.cfg.chat_density);
        let mut actions = Vec::new();
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("chat_scroll", chat.login.as_str(), combined))
            .max_height(list_h);
        if jump {
            area = area.vertical_scroll_offset(f32::MAX / 4.0);
        }
        let out = area
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = gap;
                if lines.is_empty() {
                    empty_list(ui, chat);
                }
                let mut prev_historical = false;
                for line in &lines[skip..] {
                    if prev_historical && !line.historical {
                        super::chat_view::history_divider(ui);
                    }
                    prev_historical = line.historical;
                    // Los emotes animados de líneas fuera de la vista no piden repintados.
                    let probe = egui::Rect::from_min_size(
                        ui.cursor().min,
                        egui::vec2(ui.available_width(), LINE_PROBE_H),
                    );
                    self.images.still = !ui.is_rect_visible(probe);
                    // Las acciones de moderación sólo valen para el canal en el que se escribe.
                    let own_channel = line.channel == chat.login;
                    let tag = combined.then_some(line.channel.as_str());
                    let a = self.draw_line(ui, line, font, chat.is_mod && own_channel, margin, tag);
                    if !matches!(a, LineAction::None) {
                        actions.push(a);
                    }
                }
                self.images.still = false;
            });
        let max_offset = (out.content_size.y - out.inner_rect.height()).max(0.0);
        let paused = out.state.clamped_offset().y < max_offset - 40.0;
        (actions, paused.then_some(out.inner_rect))
    }

    /// Opciones a la derecha de las pestañas del chat.
    pub(super) fn chat_tools_row(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        popped: bool,
    ) {
        ui.spacing_mut().item_spacing.x = 2.0;
        if chat.is_mod {
            self.mod_menu(ui, chat);
        }
        let (icon, tip) = if popped {
            ("⇲", "Devolver el chat a la ventana principal")
        } else {
            ("⧉", "Abrir el chat en una ventana aparte")
        };
        if ui
            .add(widgets::ghost_button(icon, 14.0))
            .on_hover_text(tip)
            .clicked()
        {
            self.chat_window = !popped;
        }
        if self.mosaic_chat_logins().len() > 1 {
            let on = self.cfg.mosaic_chat_combined;
            let tip = if on {
                "Chat combinado del mosaico: pulsa para ver sólo el canal con sonido"
            } else {
                "Combinar los chats del mosaico en uno (escribes en el canal con sonido)"
            };
            if ui
                .add(widgets::ghost_button("⊞", 14.0).selected(on))
                .on_hover_text(tip)
                .clicked()
            {
                self.cfg.mosaic_chat_combined = !on;
                self.mark_dirty();
            }
        }
        let tip = if chat.only_mentions {
            "Mostrando sólo menciones: pulsa para ver todo"
        } else {
            "Mostrar sólo los mensajes que te mencionan"
        };
        if ui
            .add(widgets::ghost_button("@", 14.0).selected(chat.only_mentions))
            .on_hover_text(tip)
            .clicked()
        {
            chat.only_mentions = !chat.only_mentions;
            chat.jump_bottom = true;
        }
    }

    /// Chat en una ventana aparte del sistema (se puede llevar a otro monitor). Al cerrarla,
    /// el chat vuelve a la ventana principal.
    pub(super) fn draw_chat_window(&mut self, ctx: &egui::Context) {
        if !self.chat_window {
            return;
        }
        let title = self
            .focused_chat_login()
            .map(|l| {
                let name = self
                    .stream_info
                    .get(&l)
                    .map(|s| s.user_name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(l);
                format!("Chat de {name} · Purpura")
            })
            .unwrap_or_else(|| "Chat · Purpura".into());
        let builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([400.0, 680.0])
            .with_min_inner_size([280.0, 320.0])
            .with_icon(crate::icon::egui_icon());
        let id = egui::ViewportId::from_hash_of("purpura_chat_window");
        let closed = ctx.show_viewport_immediate(id, builder, |ui, _class| {
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(super::style::panel())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show(ui, |ui| self.draw_chat_contents(ui));
            ui.input(|i| i.viewport().close_requested())
        });
        if closed {
            self.chat_window = false;
            self.chat_window_framed = false;
        } else if !self.chat_window_framed && crate::win::own_top_windows().len() > 1 {
            // La ventana ya existe: se le pone el marco del tema una vez.
            self.color_window_frame();
            self.chat_window_framed = true;
        }
    }

    /// Ignora o deja de ignorar a un usuario (sus mensajes no se muestran en ningún chat).
    pub(super) fn toggle_ignored(&mut self, login: &str) -> bool {
        let login = login.to_lowercase();
        let now_ignored = match self.cfg.ignored_users.iter().position(|u| *u == login) {
            Some(pos) => {
                self.cfg.ignored_users.remove(pos);
                false
            }
            None => {
                self.cfg.ignored_users.push(login);
                true
            }
        };
        self.mark_dirty();
        now_ignored
    }
}

fn empty_list(ui: &mut egui::Ui, chat: &ChannelChat) {
    ui.add_space(8.0);
    if chat.only_mentions {
        ui.label(widgets::dim("Nadie te ha mencionado todavía.").size(13.0));
        return;
    }
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(widgets::dim("Conectado. Esperando mensajes…").size(13.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(login: &str, text: &str, mention: bool) -> ChatLine {
        let mut l = crate::app::make_system_line("canal", "");
        l.login = login.to_string();
        l.text = text.to_string();
        l.kind = crate::chat::LineKind::Normal;
        l.system_text = None;
        l.mention = mention;
        l
    }

    #[test]
    fn filters_hide_ignored_bots_words_and_non_mentions() {
        let bots = vec!["nightbot".to_string()];
        let words = vec!["spoiler".to_string()];
        let ignored = vec!["pesado".to_string()];
        let mut f = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: true,
            bots: &bots,
            hidden_words: &words,
            ignored: &ignored,
        };
        assert!(f.shows(&line("ana", "hola", false)));
        assert!(!f.shows(&line("pesado", "hola", false)));
        assert!(!f.shows(&line("nightbot", "!discord", false)));
        assert!(!f.shows(&line("ana", "SPOILER del final", false)));
        f.only_mentions = true;
        assert!(!f.shows(&line("ana", "hola", false)));
        assert!(f.shows(&line("ana", "@yo hola", true)));
        assert!(f.shows(&line("yo", "lo que escribo", false)));
        assert!(f.shows(&line("", "aviso de la app", false)));
        // Un usuario ignorado no aparece ni aunque mencione.
        assert!(!f.shows(&line("pesado", "@yo", true)));
    }

    #[test]
    fn density_spacing_grows_with_comfort() {
        let (g0, m0) = density_spacing(0);
        let (g1, m1) = density_spacing(1);
        let (g2, m2) = density_spacing(2);
        assert!(g0 < g1 && g1 < g2 && m0 < m1 && m1 < m2);
        assert_eq!(density_spacing(9), density_spacing(1));
    }
}
