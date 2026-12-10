//! Tarjeta de usuario del chat, como la de la web de Twitch: avatar, antigüedad de la cuenta,
//! desde cuándo sigue el canal, insignias, si está baneado o expulsado, acciones de
//! moderación y sus últimos mensajes. Los datos salen de la API oficial al abrirla.

use chrono::{DateTime, Datelike, Local, Utc};
use eframe::egui::{self, RichText};

use super::chat_store::ChannelChat;
use super::chat_view::LineAction;
use super::{App, ChatTab, Event, UserCard, style, widgets};
use crate::chat::{ChatLine, ReplyTarget};
use crate::helix::{BanInfo, User};

/// Lo que llega de la API al abrir la tarjeta.
#[derive(Debug, Clone, Default)]
pub struct CardInfo {
    pub user: Option<User>,
    /// `Some(Some(fecha))`: sigue desde esa fecha; `Some(None)`: no sigue; `None`: no se sabe.
    pub follow: Option<Option<String>>,
    /// `Some(Some(..))`: baneado o expulsado; `Some(None)`: sin sanción; `None`: no se sabe.
    pub ban: Option<Option<BanInfo>>,
    pub error: Option<String>,
}

const TIMEOUTS: [(&str, u32); 4] = [
    ("1 min", 60),
    ("10 min", 600),
    ("1 h", 3600),
    ("1 día", 86_400),
];
const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
];
const FOLLOWERS_SCOPE: &str = "moderator:read:followers";
/// Mensajes del usuario que se muestran (los más recientes primero).
const MAX_HISTORY: usize = 50;

impl UserCard {
    pub fn from_line(line: &ChatLine) -> Self {
        Self {
            login: line.login.clone(),
            user_id: line.user_id.clone(),
            display: line.display.clone(),
            channel: line.channel.clone(),
            color: line.color,
            badges: line.badges.clone(),
            info: None,
        }
    }

    /// Ficha buscada por nombre (sin mensaje del que sacar el id ni las insignias).
    pub fn for_login(login: &str, channel: &str) -> Self {
        Self {
            login: login.to_string(),
            user_id: String::new(),
            display: login.to_string(),
            channel: channel.to_string(),
            color: None,
            badges: Vec::new(),
            info: None,
        }
    }

    /// Completa la ficha con lo que devolvió la API.
    pub fn apply(&mut self, info: CardInfo) {
        if let Some(u) = &info.user {
            self.login = u.login.to_lowercase();
            self.user_id = u.id.clone();
            if !u.display_name.is_empty() {
                self.display = u.display_name.clone();
            }
        }
        self.info = Some(info);
    }
}

/// Nombre de las insignias que importan para moderar; las de juegos y eventos se omiten.
pub fn badge_label(name: &str, version: &str) -> Option<String> {
    let text = match name {
        "broadcaster" => "Streamer".into(),
        "lead_moderator" => "Moderador principal".into(),
        "moderator" => "Moderador".into(),
        "vip" => "VIP".into(),
        "staff" => "Staff de Twitch".into(),
        "partner" => "Verificado".into(),
        "founder" => "Fundador".into(),
        "premium" => "Prime".into(),
        "turbo" => "Turbo".into(),
        "artist-badge" => "Artista".into(),
        "sub-gifter" => "Regala suscripciones".into(),
        "bits" => format!("Bits {version}"),
        "subscriber" => {
            // La versión es el hito de la insignia: 0, 3, 6, 12…; 2000+ y 3000+ son niveles 2 y 3.
            let v: u32 = version.parse().unwrap_or(0);
            let (tier, months) = (v / 1000, v % 1000);
            let mut s = "Suscriptor".to_string();
            if months > 0 {
                s.push_str(&format!(" · {months}+ meses"));
            }
            if tier >= 2 {
                s.push_str(&format!(" · nivel {tier}"));
            }
            s
        }
        _ => return None,
    };
    Some(text)
}

/// «12 mar 2019 (hace 5 años)» a partir de una fecha RFC 3339.
pub fn since_text(iso: &str, now: DateTime<Utc>) -> Option<String> {
    let at = DateTime::parse_from_rfc3339(iso).ok()?.with_timezone(&Utc);
    let local = at.with_timezone(&Local);
    let date = format!(
        "{} {} {}",
        local.day(),
        MONTHS[local.month0() as usize],
        local.year()
    );
    Some(format!("{date} ({})", ago(now - at)))
}

fn ago(d: chrono::TimeDelta) -> String {
    let days = d.num_days();
    let plural = |n: i64, one: &str, many: &str| {
        if n == 1 {
            format!("hace 1 {one}")
        } else {
            format!("hace {n} {many}")
        }
    };
    match days {
        i64::MIN..=0 => "hoy".into(),
        1..=30 => plural(days, "día", "días"),
        31..=364 => plural(days / 30, "mes", "meses"),
        _ => plural(days / 365, "año", "años"),
    }
}

/// Estado de sanción en el canal, para la ficha.
pub fn ban_text(ban: Option<&BanInfo>, now: DateTime<Local>) -> String {
    let Some(b) = ban else {
        return "sin baneo ni expulsión".into();
    };
    let mut text = match DateTime::parse_from_rfc3339(&b.expires_at) {
        Ok(end) => {
            let end = end.with_timezone(&Local);
            let when = if end.date_naive() == now.date_naive() {
                end.format("%H:%M").to_string()
            } else {
                end.format("%d/%m %H:%M").to_string()
            };
            format!("expulsado hasta las {when}")
        }
        Err(_) => "baneado".into(),
    };
    if !b.moderator_name.is_empty() {
        text.push_str(&format!(" por {}", b.moderator_name));
    }
    if !b.reason.is_empty() {
        text.push_str(&format!(": «{}»", b.reason));
    }
    text
}

/// Ficha de Twitch con lo que la API no da (historial de sanciones y notas de moderadores).
fn viewercard_url(channel: &str, login: &str) -> String {
    format!("https://www.twitch.tv/popout/{channel}/viewercard/{login}")
}

/// Decide si la ficha puede mostrar y pedir datos de moderación (seguimiento y estado de baneo).
fn card_moderation_requests(
    moderation_enabled: bool,
    is_mod: bool,
    same_channel: bool,
    has_followers_scope: bool,
    own_broadcaster_room: bool,
) -> (bool, bool, bool) {
    let moderating = moderation_enabled && is_mod && same_channel;
    let want_follow = moderating && has_followers_scope;
    let want_ban = moderating && own_broadcaster_room;
    (moderating, want_follow, want_ban)
}

impl App {
    /// Abre la tarjeta en el chat y pide sus datos a la API.
    pub(super) fn open_user_card(&mut self, chat: &mut ChannelChat, card: UserCard) {
        chat.tab = ChatTab::Chat;
        self.load_card(chat, &card);
        chat.user_card = Some(card);
    }

    fn load_card(&self, chat: &ChannelChat, card: &UserCard) {
        let Some(session) = self.session() else {
            return;
        };
        // Twitch sólo dice si alguien está baneado al propio canal.
        let own_broadcaster_room = chat.room_id.as_deref() == Some(session.user_id.as_str());
        let (moderating, want_follow, want_ban) = card_moderation_requests(
            self.moderation_enabled(),
            chat.is_mod,
            card.channel == chat.login,
            self.has_scope(FOLLOWERS_SCOPE),
            own_broadcaster_room,
        );
        let room = chat.room_id.clone().filter(|_| moderating);
        let (h, b) = (self.helix.clone(), self.bridge.clone());
        let (channel, login, id) = (chat.login.clone(), card.login.clone(), card.user_id.clone());
        self.bridge.spawn(async move {
            let info = fetch_card(&h, room.as_deref(), &login, &id, want_follow, want_ban).await;
            b.send(Event::UserCard {
                channel,
                login,
                info,
            });
        });
    }

    /// Tarjeta en lugar de la lista de mensajes, con su propio desplazamiento. Devuelve lo
    /// que se pulse.
    pub(super) fn draw_user_card(
        &mut self,
        ui: &mut egui::Ui,
        chat: &mut ChannelChat,
        height: f32,
    ) -> Vec<LineAction> {
        let Some(card) = chat.user_card.clone() else {
            return Vec::new();
        };
        let moderating = self.moderation_enabled() && chat.is_mod && card.channel == chat.login;
        // En el chat combinado del mosaico el usuario puede ser de otro canal: sus mensajes
        // están en ese chat.
        let other = if card.channel == chat.login {
            None
        } else {
            self.chats.remove(&card.channel)
        };
        let mut actions = Vec::new();
        let (mut close, mut reload) = (false, false);
        egui::ScrollArea::vertical()
            .id_salt(("user_card", card.login.as_str()))
            .max_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let source: &ChannelChat = other.as_ref().unwrap_or(chat);
                let mine: Vec<&ChatLine> = source
                    .lines
                    .iter()
                    .filter(|l| l.login == card.login && !l.text.is_empty())
                    .collect();
                egui::Frame::new()
                    .fill(style::panel_hi())
                    .corner_radius(8)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.card_header(ui, &card, &mut close, &mut reload);
                        ui.add_space(6.0);
                        self.card_facts(ui, &card, moderating, mine.len());
                        if moderating {
                            card_mod_actions(ui, &card, &mut actions);
                        }
                        ui.add_space(6.0);
                        // Sólo mensajes de Twitch: los locales (`own-…`) no tienen id al que responder.
                        let last = mine
                            .last()
                            .filter(|l| super::reply::can_reply_to_line(l, None, None))
                            .map(|l| ReplyTarget::from_line(l));
                        self.card_user_actions(
                            ui,
                            &card,
                            last,
                            chat.login == card.channel,
                            &mut actions,
                        );
                    });
                ui.add_space(8.0);
                ui.label(widgets::overline(format!(
                    "ÚLTIMOS MENSAJES ({})",
                    mine.len()
                )));
                if mine.is_empty() {
                    ui.label(widgets::dim("Todavía no ha escrito en este chat.").size(12.0));
                }
                let font = self.cfg.chat_font_size;
                let (_, margin) = super::chat_list::density_spacing(self.cfg.chat_density);
                // Mensajes de otro canal (chat combinado): con su etiqueta, y sólo se responde
                // si es el canal donde se escribe.
                let tag = other.as_ref().map(|o| o.login.clone());
                for line in mine.iter().rev().take(MAX_HISTORY) {
                    let a = self.draw_line(ui, line, font, moderating, margin, tag.as_deref());
                    if !matches!(a, LineAction::None) {
                        actions.push(a);
                    }
                }
            });
        if let Some(o) = other {
            self.chats.insert(card.channel.clone(), o);
        }
        if close {
            chat.user_card = None;
        } else if reload && let Some(c) = chat.user_card.as_mut() {
            c.info = None;
            let fresh = c.clone();
            self.load_card(chat, &fresh);
        }
        actions
    }

    fn card_header(
        &mut self,
        ui: &mut egui::Ui,
        card: &UserCard,
        close: &mut bool,
        reload: &mut bool,
    ) {
        let user = card.info.as_ref().and_then(|i| i.user.as_ref());
        let url = user
            .map(|u| u.profile_image_url.clone())
            .or_else(|| self.avatars.get(&card.login).cloned())
            .unwrap_or_default();
        ui.horizontal(|ui| {
            widgets::avatar_large(ui, &mut self.images, &url, &card.display, 52.0);
            ui.vertical(|ui| {
                ui.horizontal_wrapped(|ui| {
                    let color = card
                        .color
                        .map(style::readable)
                        .unwrap_or_else(|| style::name_color(&card.login));
                    ui.label(
                        RichText::new(&card.display)
                            .family(style::bold())
                            .size(17.0)
                            .color(color),
                    );
                    let kind = match user.map(|u| u.broadcaster_type.as_str()) {
                        Some("partner") => Some("Partner"),
                        Some("affiliate") => Some("Afiliado"),
                        _ => None,
                    };
                    if let Some(k) = kind {
                        widgets::tag(ui, k, style::TEXT, style::accent_dim());
                    }
                });
                ui.label(widgets::dim(format!("@{}", card.login)).size(12.0));
                let labels: Vec<String> = card
                    .badges
                    .iter()
                    .filter_map(|(n, v)| badge_label(n, v))
                    .collect();
                if !labels.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                        for l in &labels {
                            widgets::tag(ui, l, style::TEXT_DIM, style::panel());
                        }
                    });
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if ui.small_button("✕").on_hover_text("Cerrar").clicked() {
                    *close = true;
                }
                if ui
                    .small_button("↻")
                    .on_hover_text("Actualizar datos")
                    .clicked()
                {
                    *reload = true;
                }
            });
        });
    }

    fn card_facts(&self, ui: &mut egui::Ui, card: &UserCard, moderating: bool, messages: usize) {
        let now = Utc::now();
        egui::Grid::new(("card_facts", card.login.as_str()))
            .num_columns(2)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                match &card.info {
                    None if self.logged_in() => fact(ui, "Datos", "cargando…"),
                    None => fact(ui, "Datos", "inicia sesión para verlos"),
                    Some(info) => {
                        if let Some(e) = &info.error {
                            fact(ui, "Datos", e);
                        }
                        if let Some(t) = info
                            .user
                            .as_ref()
                            .and_then(|u| since_text(&u.created_at, now))
                        {
                            fact(ui, "Cuenta creada", &t);
                        }
                        if moderating {
                            let follow = match &info.follow {
                                Some(Some(at)) => since_text(at, now).unwrap_or_else(|| at.clone()),
                                Some(None) => "no sigue el canal".into(),
                                None if !self.has_scope(FOLLOWERS_SCOPE) => {
                                    "pulsa «Conceder permisos» en Ajustes → Cuenta".into()
                                }
                                None => "no disponible".into(),
                            };
                            fact(ui, "Sigue desde", &follow);
                            if let Some(ban) = &info.ban {
                                fact(ui, "Estado", &ban_text(ban.as_ref(), Local::now()));
                            }
                        }
                    }
                }
                fact(ui, "Mensajes", &format!("{messages} en este chat"));
            });
    }

    fn card_user_actions(
        &self,
        ui: &mut egui::Ui,
        card: &UserCard,
        last: Option<ReplyTarget>,
        same_channel: bool,
        actions: &mut Vec<LineAction>,
    ) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("@ Mencionar").clicked() {
                actions.push(LineAction::Mention(card.display.clone()));
            }
            // Sólo se responde en el canal en el que se escribe.
            if same_channel
                && let Some(target) = last
                && ui
                    .button("↩ Responder")
                    .on_hover_text("Responder a su último mensaje")
                    .clicked()
            {
                actions.push(LineAction::Reply(target));
            }
            let ignored = self.cfg.ignored_users.contains(&card.login);
            let label = if ignored {
                "Dejar de ignorar"
            } else {
                "🚫\u{FE0E} Ignorar"
            };
            if ui.button(label).clicked() {
                actions.push(LineAction::Ignore(card.login.clone()));
            }
            if ui.button("Ver canal").clicked() {
                actions.push(LineAction::OpenChannel(card.login.clone()));
            }
        });
    }
}

fn fact(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(widgets::dim(label).size(12.0));
    ui.label(RichText::new(value).size(12.5));
    ui.end_row();
}

fn card_mod_actions(ui: &mut egui::Ui, card: &UserCard, actions: &mut Vec<LineAction>) {
    let (login, id) = (&card.login, &card.user_id);
    ui.add_space(8.0);
    ui.label(widgets::overline("MODERAR"));
    ui.horizontal_wrapped(|ui| {
        for (label, secs) in TIMEOUTS {
            if ui
                .button(format!("⏱ {label}"))
                .on_hover_text("Expulsar del chat durante ese tiempo")
                .clicked()
            {
                actions.push(LineAction::Timeout(login.clone(), id.clone(), secs));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button("⚠ Advertir…").clicked() {
            actions.push(LineAction::Warn(login.clone(), id.clone()));
        }
        if ui
            .button(RichText::new("⛔\u{FE0E} Banear…").color(style::LIVE))
            .clicked()
        {
            actions.push(LineAction::Ban(login.clone(), id.clone()));
        }
        // Si se sabe que no tiene sanción, no hay nada que quitar.
        let clean = matches!(card.info.as_ref().and_then(|i| i.ban.as_ref()), Some(None));
        if !clean && ui.button("✓ Quitar ban o expulsión").clicked() {
            actions.push(LineAction::Unban(login.clone()));
        }
        if ui
            .button("Historial en Twitch ↗")
            .on_hover_text("Ficha de la web con baneos, expulsiones y notas de otros moderadores")
            .clicked()
        {
            let _ = open::that(viewercard_url(&card.channel, login));
        }
    });
}

async fn fetch_card(
    h: &crate::helix::Helix,
    room: Option<&str>,
    login: &str,
    id: &str,
    want_follow: bool,
    want_ban: bool,
) -> CardInfo {
    let users = if id.is_empty() {
        h.users_by_login(&[login.to_string()]).await
    } else {
        h.users_by_id(&[id.to_string()]).await
    };
    let user = match users {
        Ok(list) => list.into_iter().next(),
        Err(e) => {
            return CardInfo {
                error: Some(format!("no se pudieron cargar: {e:#}")),
                ..Default::default()
            };
        }
    };
    let Some(user) = user else {
        return CardInfo {
            error: Some("ese usuario no existe o está suspendido".into()),
            ..Default::default()
        };
    };
    let mut info = CardInfo::default();
    if let Some(room) = room {
        if want_follow {
            info.follow = h
                .follow_since(room, &user.id)
                .await
                .map_err(|e| log::warn!("seguimiento de {login}: {e:#}"))
                .ok();
        }
        if want_ban {
            info.ban = h
                .ban_status(room, &user.id)
                .await
                .map_err(|e| log::warn!("baneo de {login}: {e:#}"))
                .ok();
        }
    }
    info.user = Some(user);
    info
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn badges_get_readable_names() {
        assert_eq!(badge_label("moderator", "1").as_deref(), Some("Moderador"));
        assert_eq!(
            badge_label("subscriber", "12").as_deref(),
            Some("Suscriptor · 12+ meses")
        );
        assert_eq!(
            badge_label("subscriber", "3024").as_deref(),
            Some("Suscriptor · 24+ meses · nivel 3")
        );
        assert_eq!(
            badge_label("subscriber", "0").as_deref(),
            Some("Suscriptor")
        );
        // Insignias de juegos o eventos: no aportan nada para moderar.
        assert_eq!(badge_label("glhf-pledge", "1"), None);
    }

    #[test]
    fn dates_read_in_spanish_with_age() {
        let now = Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap();
        let t = since_text("2019-03-12T15:00:00Z", now).unwrap();
        assert!(
            t.contains("mar 2019") && t.ends_with("(hace 7 años)"),
            "{t}"
        );
        let t = since_text("2026-11-20T10:00:00Z", now).unwrap();
        assert!(t.ends_with("(hace 13 días)"), "{t}");
        let t = since_text("2026-10-01T10:00:00Z", now).unwrap();
        assert!(t.ends_with("(hace 2 meses)"), "{t}");
        let t = since_text("2025-11-01T10:00:00Z", now).unwrap();
        assert!(t.ends_with("(hace 1 año)"), "{t}");
        assert!(since_text("no es fecha", now).is_none());
    }

    #[test]
    fn ban_state_reads_naturally() {
        let now = Local::now();
        assert_eq!(ban_text(None, now), "sin baneo ni expulsión");
        let permanent = BanInfo {
            expires_at: String::new(),
            reason: "spam".into(),
            moderator_name: "mod1".into(),
        };
        assert_eq!(ban_text(Some(&permanent), now), "baneado por mod1: «spam»");
        let end = (now + chrono::TimeDelta::minutes(10)).to_rfc3339();
        let timeout = BanInfo {
            expires_at: end,
            reason: String::new(),
            moderator_name: String::new(),
        };
        assert!(ban_text(Some(&timeout), now).starts_with("expulsado hasta las "));
    }

    #[test]
    fn card_from_search_fills_in_from_the_api() {
        let mut card = UserCard::for_login("alguien", "canal");
        card.apply(CardInfo {
            user: Some(User {
                id: "42".into(),
                login: "Alguien".into(),
                display_name: "Alguien".into(),
                description: String::new(),
                profile_image_url: String::new(),
                broadcaster_type: String::new(),
                created_at: String::new(),
            }),
            ..Default::default()
        });
        assert_eq!(
            (
                card.login.as_str(),
                card.user_id.as_str(),
                card.display.as_str()
            ),
            ("alguien", "42", "Alguien")
        );
    }

    #[test]
    fn card_moderation_requests_are_disabled_when_moderation_setting_is_off() {
        assert_eq!(
            card_moderation_requests(false, true, true, true, true),
            (false, false, false),
            "con la moderación desactivada no se deben pedir datos ni mostrar acciones de moderación"
        );
        assert_eq!(
            card_moderation_requests(true, true, true, true, true),
            (true, true, true)
        );
        assert_eq!(
            card_moderation_requests(true, true, true, false, false),
            (true, false, false)
        );
        assert_eq!(
            card_moderation_requests(true, true, false, true, true),
            (false, false, false)
        );
    }
}
