//! Moderación con la API oficial (Helix): expulsar, banear (siempre con confirmación desde
//! la interfaz), advertir, borrar mensajes, limpiar el chat, modos del chat (lento, sólo
//! seguidores, suscriptores, emotes, mensajes únicos) y modo escudo. Sólo se ofrece en los
//! canales donde la cuenta es moderadora o el propio canal.

use eframe::egui::{self, RichText};
use serde_json::json;

use super::chat_store::ChannelChat;
use super::{App, ChatTab, Event, UserCard, style, widgets};

/// Acción de moderación sobre el canal de un chat.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Moderation {
    /// (usuario, id si se conoce, motivo)
    Ban(String, String, String),
    /// (usuario, id si se conoce, segundos, motivo)
    Timeout(String, String, u32, String),
    Unban(String),
    /// (usuario, id si se conoce, motivo): Twitch le obliga a leerla antes de volver a escribir.
    Warn(String, String, String),
    Delete(String),
    Clear,
    Settings(ChatSettings),
    Shield(bool),
}

/// Cambios en los modos del chat; `None` deja el ajuste como está.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct ChatSettings {
    /// Segundos entre mensajes; `Some(None)` lo desactiva.
    pub slow: Option<Option<u32>>,
    /// Minutos siguiendo el canal; `Some(None)` lo desactiva.
    pub followers: Option<Option<u32>>,
    pub subscribers: Option<bool>,
    pub emotes: Option<bool>,
    pub unique: Option<bool>,
}

impl ChatSettings {
    /// Cuerpo de `PATCH /chat/settings` con sólo los campos que cambian.
    pub fn body(&self) -> serde_json::Value {
        let mut b = serde_json::Map::new();
        if let Some(slow) = self.slow {
            b.insert("slow_mode".into(), json!(slow.is_some()));
            if let Some(secs) = slow {
                b.insert("slow_mode_wait_time".into(), json!(secs.clamp(3, 120)));
            }
        }
        if let Some(followers) = self.followers {
            b.insert("follower_mode".into(), json!(followers.is_some()));
            if let Some(mins) = followers {
                b.insert("follower_mode_duration".into(), json!(mins.min(129_600)));
            }
        }
        for (key, value) in [
            ("subscriber_mode", self.subscribers),
            ("emote_mode", self.emotes),
            ("unique_chat_mode", self.unique),
        ] {
            if let Some(v) = value {
                b.insert(key.into(), json!(v));
            }
        }
        serde_json::Value::Object(b)
    }
}

/// Lo que se ha escrito empezando por «/».
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ChatCommand {
    Mod(Moderation),
    /// `/me`: se envía tal cual.
    Send,
    Help,
    Error(String),
}

const HELP: &str = "Comandos: /me texto · /ban usuario [motivo] · /timeout usuario [10m|1h|30s] [motivo] · \
/unban usuario · /warn usuario motivo · /clear · /slow [segundos] · /slowoff · \
/followers [10m|1h|1d] · /followersoff · /subscribers · /subscribersoff · /emoteonly · \
/emoteonlyoff · /uniquechat · /uniquechatoff · /shield · /shieldoff";

pub(super) fn help() -> &'static str {
    HELP
}

/// Duración escrita como «30», «30s», «10m», «2h», «1d» o «1w», en segundos.
pub fn parse_duration_arg(text: &str) -> Option<u32> {
    let t = text.trim().to_lowercase();
    let (num, unit) = match t.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => t.split_at(i),
        None => (t.as_str(), "s"),
    };
    let n: u32 = num.parse().ok()?;
    let mult = match unit {
        "s" => 1,
        "m" | "min" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    n.checked_mul(mult)
}

/// «/ME hola» → «/me hola»: el envío sólo reconoce la acción en minúsculas.
pub(super) fn normalize_me(text: &str) -> String {
    match text.split_once(' ') {
        Some((cmd, rest)) if cmd.eq_ignore_ascii_case("/me") => format!("/me {rest}"),
        _ => text.to_string(),
    }
}

/// Nombre de usuario escrito («@Nombre», con espacios…) en minúsculas, o vacío si no puede
/// ser un nombre de Twitch (1–25 letras, números o «_»).
fn user_arg(arg: &str) -> String {
    let login = arg.trim().trim_start_matches('@').to_lowercase();
    let valid = (1..=25).contains(&login.len())
        && login
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid { login } else { String::new() }
}

/// Interpreta un comando (sin la «/» inicial).
pub(super) fn parse_command(cmd: &str) -> ChatCommand {
    let mut parts = cmd.split_whitespace();
    let name = parts.next().unwrap_or("").to_lowercase();
    let rest: Vec<&str> = parts.collect();
    let needs_user = ["ban", "timeout", "unban", "untimeout", "warn"];
    if needs_user.contains(&name.as_str()) && rest.first().is_none_or(|u| user_arg(u).is_empty()) {
        return ChatCommand::Error(format!("Uso: /{name} usuario"));
    }
    let settings = |s: ChatSettings| ChatCommand::Mod(Moderation::Settings(s));
    match name.as_str() {
        "me" => ChatCommand::Send,
        "help" | "ayuda" => ChatCommand::Help,
        "ban" => ChatCommand::Mod(Moderation::Ban(
            user_arg(rest[0]),
            String::new(),
            rest[1..].join(" "),
        )),
        "timeout" => {
            let (secs, reason_from) = match rest.get(1).and_then(|d| parse_duration_arg(d)) {
                Some(s) => (s, 2),
                None => (600, 1),
            };
            ChatCommand::Mod(Moderation::Timeout(
                user_arg(rest[0]),
                String::new(),
                secs.clamp(1, 1_209_600),
                rest.get(reason_from..).unwrap_or_default().join(" "),
            ))
        }
        "unban" | "untimeout" => ChatCommand::Mod(Moderation::Unban(user_arg(rest[0]))),
        "warn" if rest.len() < 2 => {
            ChatCommand::Error("Uso: /warn usuario motivo (el motivo es obligatorio)".into())
        }
        "warn" => ChatCommand::Mod(Moderation::Warn(
            user_arg(rest[0]),
            String::new(),
            rest[1..].join(" "),
        )),
        "clear" => ChatCommand::Mod(Moderation::Clear),
        "slow" => {
            let secs = rest.first().map_or(Some(30), |d| parse_duration_arg(d));
            match secs {
                Some(0) => ChatCommand::Error("Para quitar el modo lento: /slowoff".into()),
                Some(s) => settings(ChatSettings {
                    slow: Some(Some(s)),
                    ..Default::default()
                }),
                None => ChatCommand::Error("Uso: /slow [segundos, de 3 a 120]".into()),
            }
        }
        "slowoff" => settings(ChatSettings {
            slow: Some(None),
            ..Default::default()
        }),
        "followers" => {
            let mins = rest.first().map_or(Some(0), |d| follower_minutes(d));
            match mins {
                Some(m) => settings(ChatSettings {
                    followers: Some(Some(m)),
                    ..Default::default()
                }),
                None => ChatCommand::Error("Uso: /followers [10m, 1h, 1d…]".into()),
            }
        }
        "followersoff" => settings(ChatSettings {
            followers: Some(None),
            ..Default::default()
        }),
        "subscribers" | "subscribersoff" => settings(ChatSettings {
            subscribers: Some(name == "subscribers"),
            ..Default::default()
        }),
        "emoteonly" | "emoteonlyoff" => settings(ChatSettings {
            emotes: Some(name == "emoteonly"),
            ..Default::default()
        }),
        "uniquechat" | "uniquechatoff" | "r9kbeta" | "r9kbetaoff" => settings(ChatSettings {
            unique: Some(!name.ends_with("off")),
            ..Default::default()
        }),
        "shield" => ChatCommand::Mod(Moderation::Shield(true)),
        "shieldoff" => ChatCommand::Mod(Moderation::Shield(false)),
        _ => ChatCommand::Error("Comando desconocido. Escribe /ayuda.".into()),
    }
}

/// Antigüedad para /followers en minutos: un número sin unidad son minutos (como en Twitch) y
/// lo que no llega a un minuto se rechaza en vez de quedar en «cualquier seguidor».
fn follower_minutes(arg: &str) -> Option<u32> {
    let arg = arg.trim();
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_digit()) {
        return arg.parse().ok();
    }
    parse_duration_arg(arg).map(|s| s / 60).filter(|&m| m > 0)
}

/// Permiso de la cuenta que necesita cada acción.
fn scope_for(action: &Moderation) -> &'static str {
    match action {
        Moderation::Ban(..) | Moderation::Timeout(..) | Moderation::Unban(_) => {
            "moderator:manage:banned_users"
        }
        Moderation::Delete(_) | Moderation::Clear => "moderator:manage:chat_messages",
        Moderation::Warn(..) => "moderator:manage:warnings",
        Moderation::Settings(_) => "moderator:manage:chat_settings",
        Moderation::Shield(_) => "moderator:manage:shield_mode",
    }
}

/// Acción que espera confirmación en la barra sobre la entrada del chat.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Pending {
    pub kind: PendingKind,
    pub login: String,
    pub user_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum PendingKind {
    Ban,
    Warn,
    Clear,
    Shield,
}

impl Pending {
    fn into_action(self) -> Moderation {
        let reason = self.reason.trim().to_string();
        match self.kind {
            PendingKind::Ban => Moderation::Ban(self.login, self.user_id, reason),
            PendingKind::Warn => Moderation::Warn(self.login, self.user_id, reason),
            PendingKind::Clear => Moderation::Clear,
            PendingKind::Shield => Moderation::Shield(true),
        }
    }
}

const SLOW_OPTIONS: [(Option<u32>, &str); 6] = [
    (None, "No"),
    (Some(3), "3 s"),
    (Some(10), "10 s"),
    (Some(30), "30 s"),
    (Some(60), "1 min"),
    (Some(120), "2 min"),
];
const FOLLOWER_OPTIONS: [(Option<u32>, &str); 6] = [
    (None, "No"),
    (Some(0), "Todos"),
    (Some(10), "10 min"),
    (Some(60), "1 h"),
    (Some(1440), "1 día"),
    (Some(10_080), "1 sem."),
];

const MODERATION_DISABLED_NOTICE: &str =
    "Activa «Herramientas de moderación» en Ajustes → Cuenta para moderar.";

/// Motivo por el que no se puede ejecutar una acción de moderación, o `None` si está permitida.
fn moderation_block_reason(
    logged_in: bool,
    moderation_enabled: bool,
    has_scope: bool,
    scope: &str,
) -> Option<String> {
    if !logged_in {
        return Some("Inicia sesión para moderar.".into());
    }
    if !moderation_enabled {
        return Some(MODERATION_DISABLED_NOTICE.into());
    }
    if !has_scope {
        return Some(format!(
            "Falta el permiso «{scope}». Pulsa «Conceder permisos» en Ajustes → Cuenta."
        ));
    }
    None
}

impl App {
    pub(super) fn has_scope(&self, scope: &str) -> bool {
        self.session()
            .is_some_and(|s| s.scopes.iter().any(|have| have == scope))
    }

    /// Avisa en el chat (y devuelve `false`) si falta la sesión, el ajuste o el permiso de la acción.
    fn can_moderate(&self, chat: &mut ChannelChat, action: &Moderation) -> bool {
        let scope = scope_for(action);
        if let Some(reason) = moderation_block_reason(
            self.logged_in(),
            self.moderation_enabled(),
            self.has_scope(scope),
            scope,
        ) {
            chat.local_notice(&reason);
            return false;
        }
        true
    }

    /// Abre la barra de confirmación de este chat. El permiso se comprueba antes, para no
    /// escribir un motivo que luego no se puede enviar.
    pub(super) fn ask(
        &self,
        chat: &mut ChannelChat,
        kind: PendingKind,
        login: String,
        user_id: String,
    ) {
        let pending = Pending {
            kind,
            login,
            user_id,
            reason: String::new(),
        };
        if self.can_moderate(chat, &pending.clone().into_action()) {
            // La barra está en la pestaña del chat.
            chat.tab = ChatTab::Chat;
            chat.pending = Some(pending);
        }
    }

    pub(super) fn moderate(&mut self, chat: &mut ChannelChat, action: Moderation) {
        let Some(room) = chat.room_id.clone() else {
            chat.local_notice("Todavía no se conoce el canal; espera unos segundos.");
            return;
        };
        if !self.can_moderate(chat, &action) {
            return;
        }
        let (b, h, channel) = (self.bridge.clone(), self.helix.clone(), chat.login.clone());
        self.bridge.spawn(async move {
            let result = run(&h, &room, action).await;
            let text = match result {
                Ok(t) => t,
                Err(e) => format!("No se pudo moderar: {e:#}"),
            };
            b.send(Event::Chat(crate::chat::ChatEvent::Notice {
                channel: Some(channel),
                text,
            }));
        });
    }

    /// Menú 🛡 con los modos del chat (sólo para moderadores).
    pub(super) fn mod_menu(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        let mut change: Option<Moderation> = None;
        let mut ask: Option<PendingKind> = None;
        let mut open_user: Option<String> = None;
        // Se cierra sólo al pulsar fuera: dentro hay un cuadro de texto y ajustes que se cambian
        // varios seguidos (con el cierre por defecto, el primer clic lo cerraría).
        let config = egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        // Con el chat debajo del vídeo hay poco sitio bajo el botón: si el menú no cabe se
        // desplaza, en vez de subir encima del vídeo (donde lo taparía la ventana de mpv).
        let room_below = (ui.ctx().content_rect().bottom() - ui.cursor().top() - 48.0).max(160.0);
        let (button, _) = egui::containers::menu::MenuButton::new(RichText::new("🛡").size(14.0))
            .config(config)
            .ui(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(room_below)
                    .show(ui, |ui| {
                        ui.set_min_width(300.0);
                        ui.label(widgets::overline("FICHA DE UN USUARIO"));
                        ui.horizontal(|ui| {
                            let field = ui.add(
                                egui::TextEdit::singleline(&mut chat.user_search)
                                    .hint_text("nombre de usuario")
                                    .desired_width(170.0),
                            );
                            let enter =
                                field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let typed = user_arg(&chat.user_search);
                            if (ui.button("Abrir").clicked() || enter) && !typed.is_empty() {
                                open_user = Some(typed);
                                ui.close();
                            }
                        });
                        ui.label(
                            widgets::dim("También al pulsar el nombre de alguien en el chat.")
                                .size(11.0),
                        );
                        ui.separator();
                        if !self.has_scope("moderator:manage:chat_settings") {
                            ui.label(
                                RichText::new(
                                    "Activa «Herramientas de moderación» en Ajustes → Cuenta para moderar. Si ya está activada, pulsa «Conceder permisos».",
                                )
                                .color(style::WARN)
                                .size(12.0),
                            );
                        }
                        ui.label(widgets::overline("MODO LENTO"));
                        ui.horizontal_wrapped(|ui| {
                            let current = chat.slow_secs.map(|s| s as u32);
                            for (value, label) in SLOW_OPTIONS {
                                if ui.selectable_label(current == value, label).clicked()
                                    && current != value
                                {
                                    change = Some(Moderation::Settings(ChatSettings {
                                        slow: Some(value),
                                        ..Default::default()
                                    }));
                                }
                            }
                        });
                        ui.label(widgets::overline("SÓLO SEGUIDORES"));
                        ui.horizontal_wrapped(|ui| {
                            let current = chat.followers_mins.map(|m| m as u32);
                            for (value, label) in FOLLOWER_OPTIONS {
                                if ui.selectable_label(current == value, label).clicked()
                                    && current != value
                                {
                                    change = Some(Moderation::Settings(ChatSettings {
                                        followers: Some(value),
                                        ..Default::default()
                                    }));
                                }
                            }
                        });
                        ui.separator();
                        let toggles = [
                            ("Sólo suscriptores", chat.subs_only, 0),
                            ("Sólo emotes", chat.emote_only, 1),
                            ("Mensajes únicos (sin repetir)", chat.unique_chat, 2),
                        ];
                        for (label, on, which) in toggles {
                            let mut value = on;
                            if ui.checkbox(&mut value, label).changed() {
                                let mut s = ChatSettings::default();
                                match which {
                                    0 => s.subscribers = Some(value),
                                    1 => s.emotes = Some(value),
                                    _ => s.unique = Some(value),
                                }
                                change = Some(Moderation::Settings(s));
                            }
                        }
                        ui.separator();
                        if ui
                .button("🛡 Activar modo escudo…")
                .on_hover_text(
                    "Aplica a la vez las protecciones configuradas en Twitch (para raids de odio)",
                )
                .clicked()
            {
                ask = Some(PendingKind::Shield);
                ui.close();
            }
                        if ui.button("Desactivar modo escudo").clicked() {
                            change = Some(Moderation::Shield(false));
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .button(RichText::new("🧹\u{FE0E} Limpiar todo el chat…").color(style::WARN))
                            .clicked()
                        {
                            ask = Some(PendingKind::Clear);
                            ui.close();
                        }
                    });
            });
        button.on_hover_text("Moderación: modos del chat y fichas de usuarios");
        if let Some(kind) = ask {
            self.ask(chat, kind, String::new(), String::new());
        }
        if let Some(login) = open_user {
            chat.user_search.clear();
            let card = UserCard::for_login(&login, &chat.login);
            self.open_user_card(chat, card);
        }
        if let Some(action) = change {
            self.moderate(chat, action);
        }
    }

    /// Barra de confirmación sobre la entrada: banear, advertir (con motivo) o limpiar.
    pub(super) fn draw_pending(&mut self, ui: &mut egui::Ui, chat: &mut ChannelChat) {
        let channel = chat.login.clone();
        let Some(p) = chat.pending.as_mut() else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        egui::Frame::new()
            .fill(style::MENTION_BG)
            .corner_radius(6)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                let (title, needs_reason, button) = match p.kind {
                    PendingKind::Ban => (
                        format!("¿Banear a {} en #{channel}?", p.login),
                        false,
                        "⛔\u{FE0E} Banear",
                    ),
                    PendingKind::Warn => (
                        format!("Advertir a {} en #{channel}", p.login),
                        true,
                        "⚠ Advertir",
                    ),
                    PendingKind::Clear => (
                        format!("¿Borrar todos los mensajes de #{channel} para todos?"),
                        false,
                        "🧹\u{FE0E} Limpiar",
                    ),
                    PendingKind::Shield => (
                        format!("¿Activar el modo escudo en #{channel}?"),
                        false,
                        "🛡 Activar",
                    ),
                };
                ui.label(RichText::new(title).family(style::bold()));
                if matches!(p.kind, PendingKind::Ban | PendingKind::Warn) {
                    let hint = if needs_reason {
                        "Motivo (obligatorio, lo verá el usuario)"
                    } else {
                        "Motivo (opcional)"
                    };
                    ui.add(
                        egui::TextEdit::singleline(&mut p.reason)
                            .hint_text(hint)
                            .desired_width(ui.available_width())
                            .char_limit(500),
                    );
                }
                ui.horizontal(|ui| {
                    let ready = !needs_reason || !p.reason.trim().is_empty();
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(RichText::new(button).color(style::LIVE)),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancelar").clicked() {
                        cancel = true;
                    }
                });
            });
        ui.add_space(4.0);
        if cancel {
            chat.pending = None;
        }
        if confirm && let Some(p) = chat.pending.take() {
            self.moderate(chat, p.into_action());
        }
    }
}

/// Ejecuta la acción y devuelve el texto a mostrar en el chat.
async fn run(h: &crate::helix::Helix, room: &str, action: Moderation) -> anyhow::Result<String> {
    let resolve = |login: String, id: String| async move {
        if !id.is_empty() {
            return Ok::<String, anyhow::Error>(id);
        }
        h.users_by_login(std::slice::from_ref(&login))
            .await?
            .into_iter()
            .next()
            .map(|u| u.id)
            .ok_or_else(|| anyhow::anyhow!("no existe el usuario {login}"))
    };
    Ok(match action {
        Moderation::Ban(login, id, reason) => {
            h.ban(room, &resolve(login.clone(), id).await?, None, &reason)
                .await?;
            format!("{login} baneado.")
        }
        Moderation::Timeout(login, id, secs, reason) => {
            h.ban(
                room,
                &resolve(login.clone(), id).await?,
                Some(secs),
                &reason,
            )
            .await?;
            format!("{login} expulsado {}.", widgets::clock(f64::from(secs)))
        }
        Moderation::Unban(login) => {
            h.unban(room, &resolve(login.clone(), String::new()).await?)
                .await?;
            format!("{login} desbaneado.")
        }
        Moderation::Warn(login, id, reason) => {
            h.warn(room, &resolve(login.clone(), id).await?, &reason)
                .await?;
            format!("{login} advertido: «{reason}».")
        }
        Moderation::Delete(id) => {
            h.delete_messages(room, Some(&id)).await?;
            "Mensaje borrado.".into()
        }
        Moderation::Clear => {
            h.delete_messages(room, None).await?;
            "Chat limpiado.".into()
        }
        Moderation::Settings(s) => {
            h.update_chat_settings(room, s.body()).await?;
            "Modos del chat actualizados.".into()
        }
        Moderation::Shield(on) => {
            h.set_shield_mode(room, on).await?;
            if on {
                "Modo escudo activado.".into()
            } else {
                "Modo escudo desactivado.".into()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn user_names_are_cleaned_and_validated() {
        assert_eq!(user_arg(" @Alguien_99 "), "alguien_99");
        assert_eq!(user_arg("@"), "");
        assert_eq!(user_arg("con espacio"), "");
        assert_eq!(user_arg("a/b?c"), "");
        assert_eq!(user_arg(&"x".repeat(26)), "");
        assert!(matches!(parse_command("ban @"), ChatCommand::Error(_)));
        assert!(matches!(
            parse_command("timeout ../x 10m"),
            ChatCommand::Error(_)
        ));
    }

    use super::*;

    #[test]
    fn durations_accept_units() {
        assert_eq!(parse_duration_arg("30"), Some(30));
        assert_eq!(parse_duration_arg("30s"), Some(30));
        assert_eq!(parse_duration_arg("10m"), Some(600));
        assert_eq!(parse_duration_arg("2H"), Some(7200));
        assert_eq!(parse_duration_arg("1d"), Some(86_400));
        assert_eq!(parse_duration_arg("1w"), Some(604_800));
        assert_eq!(parse_duration_arg("diez"), None);
        assert_eq!(parse_duration_arg("5x"), None);
    }

    #[test]
    fn commands_map_to_actions() {
        assert_eq!(
            parse_command("timeout @Pesado 10m spam"),
            ChatCommand::Mod(Moderation::Timeout(
                "pesado".into(),
                String::new(),
                600,
                "spam".into()
            ))
        );
        // Sin duración válida: 10 min y el resto es el motivo.
        assert_eq!(
            parse_command("timeout pesado calma"),
            ChatCommand::Mod(Moderation::Timeout(
                "pesado".into(),
                String::new(),
                600,
                "calma".into()
            ))
        );
        assert_eq!(
            parse_command("ban troll odio"),
            ChatCommand::Mod(Moderation::Ban(
                "troll".into(),
                String::new(),
                "odio".into()
            ))
        );
        assert!(matches!(parse_command("ban"), ChatCommand::Error(_)));
        assert!(matches!(
            parse_command("warn alguien"),
            ChatCommand::Error(_)
        ));
        assert_eq!(parse_command("me saluda"), ChatCommand::Send);
        assert_eq!(normalize_me("/ME saluda"), "/me saluda");
        assert_eq!(normalize_me("/me saluda"), "/me saluda");
        assert_eq!(normalize_me("hola /ME"), "hola /ME");
        assert_eq!(parse_command("AYUDA"), ChatCommand::Help);
        assert!(matches!(parse_command("inventado"), ChatCommand::Error(_)));
        assert_eq!(
            parse_command("shieldoff"),
            ChatCommand::Mod(Moderation::Shield(false))
        );
    }

    #[test]
    fn chat_mode_commands_build_minimal_bodies() {
        let body = |cmd: &str| match parse_command(cmd) {
            ChatCommand::Mod(Moderation::Settings(s)) => s.body(),
            other => panic!("{cmd}: {other:?}"),
        };
        assert_eq!(
            body("slow 10"),
            json!({"slow_mode": true, "slow_mode_wait_time": 10})
        );
        assert_eq!(
            body("slow"),
            json!({"slow_mode": true, "slow_mode_wait_time": 30})
        );
        // Fuera de rango se ajusta a lo que admite Twitch.
        assert_eq!(
            body("slow 1"),
            json!({"slow_mode": true, "slow_mode_wait_time": 3})
        );
        assert_eq!(body("slowoff"), json!({"slow_mode": false}));
        // «0» no activa en silencio el mínimo: se pide /slowoff.
        assert!(matches!(parse_command("slow 0"), ChatCommand::Error(_)));
        // Un número sin unidad son minutos, como en Twitch.
        assert_eq!(
            body("followers 30"),
            json!({"follower_mode": true, "follower_mode_duration": 30})
        );
        assert_eq!(
            body("followers 0"),
            json!({"follower_mode": true, "follower_mode_duration": 0})
        );
        // Menos de un minuto no se convierte en «cualquier seguidor».
        assert!(matches!(
            parse_command("followers 30s"),
            ChatCommand::Error(_)
        ));
        assert_eq!(
            body("followers 1h"),
            json!({"follower_mode": true, "follower_mode_duration": 60})
        );
        assert_eq!(
            body("followers"),
            json!({"follower_mode": true, "follower_mode_duration": 0})
        );
        assert_eq!(body("followersoff"), json!({"follower_mode": false}));
        assert_eq!(body("subscribers"), json!({"subscriber_mode": true}));
        assert_eq!(body("emoteonlyoff"), json!({"emote_mode": false}));
        assert_eq!(body("uniquechat"), json!({"unique_chat_mode": true}));
    }

    #[test]
    fn every_action_names_a_requested_scope() {
        let with_mod = crate::auth::scopes_for(true);
        let without_mod = crate::auth::scopes_for(false);
        let all = [
            Moderation::Ban(String::new(), String::new(), String::new()),
            Moderation::Timeout(String::new(), String::new(), 60, String::new()),
            Moderation::Unban(String::new()),
            Moderation::Warn(String::new(), String::new(), String::new()),
            Moderation::Delete(String::new()),
            Moderation::Clear,
            Moderation::Settings(ChatSettings::default()),
            Moderation::Shield(true),
        ];
        for a in all {
            let scope = scope_for(&a);
            assert!(
                with_mod.split_whitespace().any(|s| s == scope),
                "falta {scope} en scopes_for(true)"
            );
            assert!(
                !without_mod.split_whitespace().any(|s| s == scope),
                "{scope} no debe pedirse en scopes_for(false)"
            );
        }
    }

    #[test]
    fn moderation_block_reason_checks_login_setting_and_scope() {
        assert_eq!(
            moderation_block_reason(false, false, false, "moderator:manage:banned_users")
                .as_deref(),
            Some("Inicia sesión para moderar.")
        );
        assert_eq!(
            moderation_block_reason(true, false, true, "moderator:manage:banned_users").as_deref(),
            Some("Activa «Herramientas de moderación» en Ajustes → Cuenta para moderar.")
        );
        let missing = moderation_block_reason(true, true, false, "moderator:manage:banned_users")
            .expect("debe bloquear si falta el permiso");
        assert!(
            missing.contains("moderator:manage:banned_users"),
            "{missing}"
        );
        assert!(missing.contains("Ajustes → Cuenta"), "{missing}");
        assert_eq!(
            moderation_block_reason(true, true, true, "moderator:manage:banned_users"),
            None
        );
    }
}
