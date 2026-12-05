//! Chat de Twitch por IRC (lectura anónima o con sesión) y su modelo de mensajes.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local};
use tokio::sync::mpsc;
use twitch_irc::login::StaticLoginCredentials;
use twitch_irc::message::{
    ClearChatAction, FollowersOnlyMode, IRCMessage, IRCTags, PrivmsgMessage, ServerMessage,
    UserNoticeEvent, UserNoticeMessage,
};
use twitch_irc::{ClientConfig, SecureTCPTransport, TwitchIRCClient};

use crate::emotes::{EmoteInfo, twitch_emote_url};

type Client = TwitchIRCClient<SecureTCPTransport, StaticLoginCredentials>;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Text(String),
    Emote {
        code: String,
        url: String,
        zero_width: bool,
        /// Proveedor ("Twitch", "7TV", "BTTV", "FFZ").
        source: &'static str,
    },
    Link(String),
    Mention(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Normal,
    Action,
    /// Suscripciones, raids, regalos… (USERNOTICE).
    System,
}

/// Plan de suscripción de Twitch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubPlan {
    Prime,
    Tier1,
    Tier2,
    Tier3,
    Other(String),
}

impl SubPlan {
    pub fn parse(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("prime") {
            Self::Prime
        } else {
            match raw {
                "1000" => Self::Tier1,
                "2000" => Self::Tier2,
                "3000" => Self::Tier3,
                other => Self::Other(other.to_string()),
            }
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Prime => "Prime",
            Self::Tier1 => "Nivel 1",
            Self::Tier2 => "Nivel 2",
            Self::Tier3 => "Nivel 3",
            Self::Other(raw) => raw.as_str(),
        }
    }
}

/// Datos estructurados de un aviso de Twitch (`USERNOTICE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatNotice {
    Sub {
        plan: SubPlan,
    },
    Resub {
        plan: SubPlan,
        cumulative_months: u64,
        streak_months: Option<u64>,
    },
    SubGift {
        plan: SubPlan,
        recipient: String,
        anonymous: bool,
    },
    SubMysteryGift {
        plan: SubPlan,
        count: u64,
        anonymous: bool,
    },
    GiftPaidUpgrade,
    PrimePaidUpgrade {
        plan: SubPlan,
    },
    Raid {
        viewers: u64,
    },
    Announcement {
        color: Option<String>,
    },
    Other(String),
}

impl ChatNotice {
    /// Indica si el nombre del autor se muestra en negrita delante del texto en la cabecera.
    pub fn shows_sender_in_header(&self) -> bool {
        !matches!(
            self,
            Self::SubGift {
                anonymous: true,
                ..
            } | Self::SubMysteryGift {
                anonymous: true,
                ..
            } | Self::Announcement { .. }
                | Self::Other(_)
        )
    }
}

/// Formatea un entero con separador de miles con punto (estilo español): `1234` → `"1.234"`.
pub fn format_thousands_es(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

/// Construye en español el texto de un aviso estructurado de Twitch (sin usar `system-msg`,
/// salvo como respaldo para eventos desconocidos).
pub fn format_notice(notice: &ChatNotice) -> String {
    match notice {
        ChatNotice::Sub { plan } => format!("se ha suscrito con {}.", plan.label()),
        ChatNotice::Resub {
            plan,
            cumulative_months,
            streak_months,
        } => {
            let months_word = if *cumulative_months == 1 {
                "mes"
            } else {
                "meses"
            };
            let mut text = format!(
                "se ha suscrito con {}. ¡Lleva {cumulative_months} {months_word}!",
                plan.label()
            );
            if let Some(streak) = streak_months.filter(|&s| s > 0) {
                let streak_word = if streak == 1 { "mes" } else { "meses" };
                text.push_str(&format!(" Racha de {streak} {streak_word}."));
            }
            text
        }
        ChatNotice::SubGift {
            plan,
            recipient,
            anonymous,
        } => {
            if *anonymous {
                format!(
                    "Un anónimo ha regalado una suscripción de {} a {recipient}.",
                    plan.label()
                )
            } else {
                format!(
                    "ha regalado una suscripción de {} a {recipient}.",
                    plan.label()
                )
            }
        }
        ChatNotice::SubMysteryGift {
            plan,
            count,
            anonymous,
        } => {
            let noun = if *count == 1 {
                "suscripción"
            } else {
                "suscripciones"
            };
            if *anonymous {
                format!(
                    "Un anónimo va a regalar {count} {noun} de {} a la comunidad.",
                    plan.label()
                )
            } else {
                format!(
                    "va a regalar {count} {noun} de {} a la comunidad.",
                    plan.label()
                )
            }
        }
        ChatNotice::GiftPaidUpgrade => "sigue con la suscripción que le regalaron.".to_string(),
        ChatNotice::PrimePaidUpgrade { plan } => {
            format!("ha pasado de Prime a {}.", plan.label())
        }
        ChatNotice::Raid { viewers } => {
            let noun = if *viewers == 1 {
                "espectador"
            } else {
                "espectadores"
            };
            format!(
                "llega con una raid de {} {noun}.",
                format_thousands_es(*viewers)
            )
        }
        ChatNotice::Announcement { .. } => "Anuncio".to_string(),
        ChatNotice::Other(sys) => sys.clone(),
    }
}

/// Mensaje al que se va a responder en el chat (identificador, autor y texto original).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyTarget {
    pub id: String,
    pub author: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct ChatLine {
    pub id: String,
    pub channel: String,
    pub user_id: String,
    pub login: String,
    pub display: String,
    pub color: Option<[u8; 3]>,
    pub badges: Vec<(String, String)>,
    pub text: String,
    /// Emotes nativos: (inicio, fin) en caracteres + id.
    pub twitch_emotes: Vec<(usize, usize, String)>,
    pub kind: LineKind,
    pub system_text: Option<String>,
    /// Datos estructurados de `USERNOTICE` (suscripciones, regalos, raids, anuncios…).
    pub notice: Option<ChatNotice>,
    pub time: DateTime<Local>,
    pub reply_to: Option<(String, String)>,
    pub bits: Option<u64>,
    // Calculado en la interfaz:
    pub tokens: Vec<Token>,
    pub deleted: bool,
    pub mention: bool,
    pub highlight: bool,
    /// Mensaje anterior a abrir el chat (historial): no cuenta para momentos ni avisos.
    pub historical: bool,
}

impl ChatLine {
    pub fn is_mod_or_broadcaster(badges: &[(String, String)]) -> bool {
        badges
            .iter()
            .any(|(n, _)| n == "moderator" || n == "broadcaster")
    }
}

#[derive(Debug, Clone)]
pub enum ChatEvent {
    Line(Box<ChatLine>),
    Notice {
        channel: Option<String>,
        text: String,
    },
    ClearUser {
        channel: String,
        login: String,
        seconds: Option<u64>,
    },
    ClearAll {
        channel: String,
    },
    Delete {
        channel: String,
        message_id: String,
    },
    RoomState {
        channel: String,
        room_id: String,
        slow_secs: Option<u64>,
        subs_only: Option<bool>,
        emote_only: Option<bool>,
        followers_mins: Option<i64>,
        unique_chat: Option<bool>,
    },
    UserState {
        channel: String,
        badges: Vec<(String, String)>,
        /// Sets de emotes de Twitch que la cuenta puede usar en este canal (ordenados).
        emote_sets: Vec<String>,
    },
}

#[derive(Clone)]
pub enum ChatCmd {
    Join(String),
    Part(String),
    Say {
        channel: String,
        text: String,
        reply_to: Option<String>,
    },
    /// Cambia las credenciales: `None` = anónimo. Reconecta y vuelve a unirse a los canales.
    Login(Option<(String, String)>),
}

impl std::fmt::Debug for ChatCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Join(ch) => f.debug_tuple("Join").field(ch).finish(),
            Self::Part(ch) => f.debug_tuple("Part").field(ch).finish(),
            Self::Say {
                channel,
                text,
                reply_to,
            } => f
                .debug_struct("Say")
                .field("channel", channel)
                .field("text", text)
                .field("reply_to", reply_to)
                .finish(),
            Self::Login(creds) => {
                let redacted = creds.as_ref().map(|(login, _)| (login, "<redacted>"));
                f.debug_tuple("Login").field(&redacted).finish()
            }
        }
    }
}

/// Lanza el servicio de chat. Devuelve el canal para enviarle órdenes.
pub fn spawn(
    rt: &tokio::runtime::Handle,
    on_event: impl Fn(ChatEvent) + Send + Sync + 'static,
) -> mpsc::UnboundedSender<ChatCmd> {
    let (tx, rx) = mpsc::unbounded_channel();
    rt.spawn(run(rx, on_event));
    tx
}

fn new_client(
    creds: &Option<(String, String)>,
) -> (mpsc::UnboundedReceiver<ServerMessage>, Client) {
    let config = match creds {
        Some((login, token)) => ClientConfig::new_simple(StaticLoginCredentials::new(
            login.clone(),
            Some(token.clone()),
        )),
        None => ClientConfig::default(),
    };
    Client::new(config)
}

/// Construye el mensaje IRC `PRIVMSG` saliente (normal, `/me` o respuesta con
/// `reply-parent-msg-id`) siguiendo exactamente el formato de `twitch-irc`.
pub(crate) fn build_say_irc(channel: &str, text: &str, reply_to: Option<&str>) -> IRCMessage {
    let mut tags = IRCTags::new();
    if let Some(id) = reply_to.filter(|id| !id.is_empty()) {
        tags.0
            .insert("reply-parent-msg-id".to_owned(), id.to_owned());
    }
    let body = match text.strip_prefix("/me ") {
        Some(action) => format!("/me {action}"),
        None => format!(". {text}"),
    };
    IRCMessage::new(
        tags,
        None,
        "PRIVMSG".to_owned(),
        vec![format!("#{channel}"), body],
    )
}

async fn run(mut rx: mpsc::UnboundedReceiver<ChatCmd>, on_event: impl Fn(ChatEvent) + Send + Sync) {
    let mut creds: Option<(String, String)> = None;
    let mut channels: HashSet<String> = HashSet::new();
    'outer: loop {
        let (mut incoming, client) = new_client(&creds);
        if let Err(err) = client.set_wanted_channels(channels.clone()) {
            log::warn!("canales de chat inválidos: {err}");
        }
        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else { break 'outer };
                    match cmd {
                        ChatCmd::Login(new) => {
                            creds = new;
                            continue 'outer;
                        }
                        ChatCmd::Join(ch) => {
                            let ch = ch.to_lowercase();
                            match client.join(ch.clone()) {
                                Ok(()) => { channels.insert(ch); }
                                Err(err) => on_event(ChatEvent::Notice {
                                    channel: Some(ch),
                                    text: format!("Canal inválido: {err}"),
                                }),
                            }
                        }
                        ChatCmd::Part(ch) => {
                            let ch = ch.to_lowercase();
                            channels.remove(&ch);
                            client.part(ch);
                        }
                        ChatCmd::Say { channel, text, reply_to } => {
                            if creds.is_none() {
                                on_event(ChatEvent::Notice {
                                    channel: Some(channel),
                                    text: "Inicia sesión para escribir en el chat.".into(),
                                });
                                continue;
                            }
                            let irc = build_say_irc(&channel, &text, reply_to.as_deref());
                            if let Err(err) = client.send_message(irc).await {
                                on_event(ChatEvent::Notice {
                                    channel: Some(channel),
                                    text: format!("No se pudo enviar: {err}"),
                                });
                            }
                        }
                    }
                }
                msg = incoming.recv() => {
                    let Some(msg) = msg else {
                        // El cliente se cerró (no debería ocurrir); se recrea tras una pausa.
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        continue 'outer;
                    };
                    if let Some(ev) = convert(msg) {
                        on_event(ev);
                    }
                }
            }
        }
    }
}

fn color(c: Option<twitch_irc::message::RGBColor>) -> Option<[u8; 3]> {
    c.map(|c| [c.r, c.g, c.b])
}

fn badges(list: &[twitch_irc::message::Badge]) -> Vec<(String, String)> {
    list.iter()
        .map(|b| (b.name.clone(), b.version.clone()))
        .collect()
}

fn emote_ranges(list: &[twitch_irc::message::Emote]) -> Vec<(usize, usize, String)> {
    list.iter()
        .map(|e| (e.char_range.start, e.char_range.end, e.id.clone()))
        .collect()
}

fn from_privmsg(m: PrivmsgMessage) -> ChatLine {
    ChatLine {
        id: m.message_id,
        channel: m.channel_login,
        user_id: m.sender.id,
        login: m.sender.login,
        display: m.sender.name,
        color: color(m.name_color),
        badges: badges(&m.badges),
        twitch_emotes: emote_ranges(&m.emotes),
        text: m.message_text,
        kind: if m.is_action {
            LineKind::Action
        } else {
            LineKind::Normal
        },
        system_text: None,
        notice: None,
        time: m.server_timestamp.with_timezone(&Local),
        reply_to: m
            .reply_parent
            .map(|r| (r.reply_parent_user.name, r.message_text)),
        bits: m.bits,
        tokens: Vec::new(),
        deleted: false,
        mention: false,
        highlight: false,
        historical: false,
    }
}

fn notice_from_usernotice(m: &UserNoticeMessage) -> ChatNotice {
    match &m.event {
        UserNoticeEvent::SubOrResub {
            is_resub: false,
            sub_plan,
            ..
        } => ChatNotice::Sub {
            plan: SubPlan::parse(sub_plan),
        },
        UserNoticeEvent::SubOrResub {
            is_resub: true,
            cumulative_months,
            streak_months,
            sub_plan,
            ..
        } => ChatNotice::Resub {
            plan: SubPlan::parse(sub_plan),
            cumulative_months: *cumulative_months,
            streak_months: *streak_months,
        },
        UserNoticeEvent::SubGift {
            is_sender_anonymous,
            recipient,
            sub_plan,
            ..
        } => ChatNotice::SubGift {
            plan: SubPlan::parse(sub_plan),
            recipient: recipient.name.clone(),
            anonymous: *is_sender_anonymous,
        },
        UserNoticeEvent::SubMysteryGift {
            mass_gift_count,
            sub_plan,
            ..
        } => ChatNotice::SubMysteryGift {
            plan: SubPlan::parse(sub_plan),
            count: *mass_gift_count,
            anonymous: false,
        },
        UserNoticeEvent::AnonSubMysteryGift {
            mass_gift_count,
            sub_plan,
        } => ChatNotice::SubMysteryGift {
            plan: SubPlan::parse(sub_plan),
            count: *mass_gift_count,
            anonymous: true,
        },
        UserNoticeEvent::GiftPaidUpgrade { .. } | UserNoticeEvent::AnonGiftPaidUpgrade { .. } => {
            ChatNotice::GiftPaidUpgrade
        }
        UserNoticeEvent::Raid { viewer_count, .. } => ChatNotice::Raid {
            viewers: *viewer_count,
        },
        UserNoticeEvent::Announcement { color } => ChatNotice::Announcement {
            color: color.clone(),
        },
        _ if m.event_id == "primepaidupgrade" => {
            let plan = m
                .source
                .tags
                .0
                .get("msg-param-sub-plan")
                .map(String::as_str)
                .unwrap_or("1000");
            ChatNotice::PrimePaidUpgrade {
                plan: SubPlan::parse(plan),
            }
        }
        _ => ChatNotice::Other(m.system_message.clone()),
    }
}

fn from_usernotice(m: UserNoticeMessage) -> ChatLine {
    let notice = notice_from_usernotice(&m);
    let system_text = Some(format_notice(&notice));
    let text = m
        .message_text
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_default();
    ChatLine {
        id: m.message_id,
        channel: m.channel_login,
        user_id: m.sender.id,
        login: m.sender.login,
        display: m.sender.name,
        color: color(m.name_color),
        badges: badges(&m.badges),
        twitch_emotes: emote_ranges(&m.emotes),
        text,
        kind: LineKind::System,
        system_text,
        notice: Some(notice),
        time: m.server_timestamp.with_timezone(&Local),
        reply_to: None,
        bits: None,
        tokens: Vec::new(),
        deleted: false,
        mention: false,
        highlight: false,
        historical: false,
    }
}

pub fn convert(msg: ServerMessage) -> Option<ChatEvent> {
    Some(match msg {
        ServerMessage::Privmsg(m) => ChatEvent::Line(Box::new(from_privmsg(m))),
        ServerMessage::UserNotice(m) => ChatEvent::Line(Box::new(from_usernotice(m))),
        ServerMessage::Notice(m) => ChatEvent::Notice {
            channel: m.channel_login,
            text: m.message_text,
        },
        ServerMessage::ClearChat(m) => match m.action {
            ClearChatAction::ChatCleared => ChatEvent::ClearAll {
                channel: m.channel_login,
            },
            ClearChatAction::UserBanned { user_login, .. } => ChatEvent::ClearUser {
                channel: m.channel_login,
                login: user_login,
                seconds: None,
            },
            ClearChatAction::UserTimedOut {
                user_login,
                timeout_length,
                ..
            } => ChatEvent::ClearUser {
                channel: m.channel_login,
                login: user_login,
                seconds: Some(timeout_length.as_secs()),
            },
        },
        ServerMessage::ClearMsg(m) => ChatEvent::Delete {
            channel: m.channel_login,
            message_id: m.message_id,
        },
        ServerMessage::RoomState(m) => ChatEvent::RoomState {
            channel: m.channel_login,
            room_id: m.channel_id,
            slow_secs: m.slow_mode.map(|d| d.as_secs()),
            subs_only: m.subscribers_only,
            emote_only: m.emote_only,
            unique_chat: m.r9k,
            followers_mins: m.followers_only.map(|f| match f {
                FollowersOnlyMode::Disabled => -1,
                FollowersOnlyMode::Enabled(d) => (d.as_secs() / 60) as i64,
            }),
        },
        ServerMessage::UserState(m) => {
            let mut emote_sets: Vec<String> = m.emote_sets.into_iter().collect();
            emote_sets.sort();
            ChatEvent::UserState {
                channel: m.channel_login,
                badges: badges(&m.badges),
                emote_sets,
            }
        }
        _ => return None,
    })
}

/// Emotes de Twitch en un mensaje propio: Twitch no nos reenvía lo que escribimos, así que
/// los rangos (en caracteres, fin exclusivo) se calculan con los emotes de la cuenta.
/// `emotes` va de nombre a id.
pub fn own_twitch_emotes(
    text: &str,
    emotes: &HashMap<String, String>,
) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut start = 0;
    for word in text.split(' ') {
        let len = word.chars().count();
        if let Some(id) = emotes.get(word) {
            out.push((start, start + len, id.clone()));
        }
        start += len + 1;
    }
    out
}

// ---------------------------------------------------------------- tokenizador

fn trim_trailing_link_punct(mut s: &str) -> &str {
    loop {
        if let Some(rest) = s.strip_suffix(['.', ',', ';', ':', '!', '?', '>', '"', '\'']) {
            s = rest;
            continue;
        }
        let closing = [('(', ')'), ('[', ']'), ('{', '}')]
            .into_iter()
            .find_map(|(open, close)| {
                let rest = s.strip_suffix(close)?;
                let opens = s.bytes().filter(|&b| b == open as u8).count();
                let closes = s.bytes().filter(|&b| b == close as u8).count();
                (closes > opens).then_some(rest)
            });
        if let Some(rest) = closing {
            s = rest;
            continue;
        }
        return s;
    }
}

/// Valida y normaliza un posible enlace del chat para abrirlo de forma segura en el navegador.
pub fn link_target(word: &str) -> Option<String> {
    if word.chars().any(char::is_control) {
        return None;
    }
    let trimmed = trim_trailing_link_punct(word);
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("www."))
    {
        format!("https://{trimmed}")
    } else {
        trimmed.to_string()
    };
    let (scheme, after_scheme) = candidate.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('\\') || authority.contains('@') {
        return None;
    }
    let url = reqwest::Url::parse(&candidate).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = url.domain()?;
    if !host.contains('.') || host.split('.').any(str::is_empty) {
        return None;
    }
    Some(url.to_string())
}

fn is_link(word: &str) -> bool {
    link_target(word).is_some()
}

/// Divide el texto en trozos: texto, emotes (nativos y de terceros), enlaces y menciones.
pub fn tokenize<'a>(
    text: &str,
    twitch_emotes: &[(usize, usize, String)],
    lookup: impl Fn(&str) -> Option<&'a EmoteInfo>,
) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut ranges: Vec<&(usize, usize, String)> = twitch_emotes
        .iter()
        .filter(|(s, e, _)| s < e && *e <= chars.len())
        .collect();
    ranges.sort_by_key(|r| r.0);

    let mut out = Vec::new();
    let mut pos = 0;
    for (start, end, id) in ranges {
        if *start < pos {
            continue; // rangos solapados: se ignoran
        }
        let plain: String = chars[pos..*start].iter().collect();
        tokenize_plain(&plain, &lookup, &mut out);
        out.push(Token::Emote {
            code: chars[*start..*end].iter().collect(),
            url: twitch_emote_url(id),
            zero_width: false,
            source: "Twitch",
        });
        pos = *end;
    }
    let rest: String = chars[pos..].iter().collect();
    tokenize_plain(&rest, &lookup, &mut out);
    out
}

fn tokenize_plain<'a>(
    text: &str,
    lookup: &impl Fn(&str) -> Option<&'a EmoteInfo>,
    out: &mut Vec<Token>,
) {
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut Vec<Token>| {
        let t = buf.trim();
        if !t.is_empty() {
            out.push(Token::Text(t.to_string()));
        }
        buf.clear();
    };
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        if let Some(emote) = lookup(word) {
            flush(&mut buf, out);
            out.push(Token::Emote {
                code: emote.code.clone(),
                url: emote.url.clone(),
                zero_width: emote.zero_width,
                source: emote.provider.label(),
            });
        } else if is_link(word) {
            flush(&mut buf, out);
            out.push(Token::Link(word.to_string()));
        } else if word.len() > 1 && word.starts_with('@') {
            flush(&mut buf, out);
            out.push(Token::Mention(word.to_string()));
        } else {
            if !buf.is_empty() {
                buf.push(' ');
            }
            buf.push_str(word);
        }
    }
    flush(&mut buf, out);
}

/// ¿Menciona el mensaje a `login`? (con o sin @, sin distinguir mayúsculas).
pub fn mentions(text: &str, login: &str) -> bool {
    if login.is_empty() {
        return false;
    }
    let login = login.to_lowercase();
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|w| w.to_lowercase() == login)
}

pub fn contains_any_ci(text: &str, words: &[String]) -> bool {
    let lower = text.to_lowercase();
    words
        .iter()
        .map(|w| w.trim().to_lowercase())
        .any(|w| !w.is_empty() && lower.contains(&w))
}

/// Palabras "significativas" de un mensaje (para los momentos destacados).
pub fn keywords(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace()
        .filter(|w| w.chars().count() >= 2 && !w.starts_with('@') && !is_link(w))
}

#[cfg(test)]
mod tests {

    #[test]
    fn finds_own_twitch_emotes_by_character_position() {
        let emotes: HashMap<String, String> = [("Kappa", "25"), ("LUL", "425618")]
            .into_iter()
            .map(|(n, id)| (n.to_string(), id.to_string()))
            .collect();
        // «ñ» ocupa dos bytes pero un carácter: los rangos van en caracteres.
        let found = own_twitch_emotes("año Kappa jaja LUL", &emotes);
        assert_eq!(
            found,
            vec![(4, 9, "25".to_string()), (15, 18, "425618".to_string())]
        );
        assert!(own_twitch_emotes("kappa (minúsculas no)", &emotes).is_empty());
    }
    use std::collections::HashMap;

    use super::*;
    use crate::emotes::Provider;

    fn map() -> HashMap<String, EmoteInfo> {
        let mut m = HashMap::new();
        m.insert(
            "catJAM".to_string(),
            EmoteInfo {
                code: "catJAM".into(),
                url: "u-cat".into(),
                provider: Provider::Bttv,
                zero_width: false,
            },
        );
        m
    }

    #[test]
    fn tokenizes_mixed_content() {
        let m = map();
        let text = "hola Kappa catJAM mira https://example.com/x @Pepe que tal";
        // "Kappa" ocupa los caracteres 5..10
        let tokens = tokenize(text, &[(5, 10, "25".into())], |w| m.get(w));
        assert_eq!(
            tokens,
            vec![
                Token::Text("hola".into()),
                Token::Emote {
                    code: "Kappa".into(),
                    url: twitch_emote_url("25"),
                    zero_width: false,
                    source: "Twitch",
                },
                Token::Emote {
                    code: "catJAM".into(),
                    url: "u-cat".into(),
                    zero_width: false,
                    source: "BTTV",
                },
                Token::Text("mira".into()),
                Token::Link("https://example.com/x".into()),
                Token::Mention("@Pepe".into()),
                Token::Text("que tal".into()),
            ]
        );
    }

    #[test]
    fn emote_ranges_use_chars_not_bytes() {
        let m: HashMap<String, EmoteInfo> = HashMap::new();
        // "ñandú " tiene 6 caracteres pero más bytes; el emote empieza en el carácter 6.
        let tokens = tokenize("ñandú Kappa", &[(6, 11, "25".into())], |w| m.get(w));
        assert_eq!(tokens.len(), 2);
        assert!(matches!(&tokens[1], Token::Emote { code, .. } if code == "Kappa"));
    }

    #[test]
    fn bad_ranges_are_ignored() {
        let m: HashMap<String, EmoteInfo> = HashMap::new();
        let tokens = tokenize("hola", &[(2, 99, "1".into())], |w| m.get(w));
        assert_eq!(tokens, vec![Token::Text("hola".into())]);
    }

    #[test]
    fn mention_detection() {
        assert!(mentions("hola @Pepe!", "pepe"));
        assert!(mentions("pepe, mira", "PEPE"));
        assert!(!mentions("pepero", "pepe"));
        assert!(!mentions("algo", ""));
    }

    #[test]
    fn keyword_filter() {
        let words: Vec<&str> = keywords("a KEKW @x https://t.co/abc KEKW").collect();
        assert_eq!(words, vec!["KEKW", "KEKW"]);
    }

    #[test]
    fn chat_cmd_debug_redacts_login_token() {
        let cmd = ChatCmd::Login(Some(("usuario".into(), "oauth-secreto-999".into())));
        let dbg = format!("{cmd:?}");
        assert!(!dbg.contains("oauth-secreto-999"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("usuario"));

        let anon = ChatCmd::Login(None);
        assert_eq!(format!("{anon:?}"), "Login(None)");
    }

    #[test]
    fn link_target_normalizes_valid_urls_and_strips_trailing_punctuation() {
        // Url normaliza el host a minúsculas y añade "/" cuando la ruta está vacía.
        assert_eq!(
            link_target("WWW.Ejemplo.com").as_deref(),
            Some("https://www.ejemplo.com/")
        );
        assert_eq!(
            link_target("https://ejemplo.com/a).").as_deref(),
            Some("https://ejemplo.com/a")
        );
        assert_eq!(
            link_target("HTTPS://Ejemplo.com/Ruta?x=1,\"'").as_deref(),
            Some("https://ejemplo.com/Ruta?x=1")
        );
        assert_eq!(
            link_target("http://sub.ejemplo.org:8080/ok;").as_deref(),
            Some("http://sub.ejemplo.org:8080/ok")
        );
        // Paréntesis, corchetes y llaves balanceados se conservan; los sobrantes se quitan.
        assert_eq!(
            link_target("https://es.wikipedia.org/wiki/Rust_(lenguaje)").as_deref(),
            Some("https://es.wikipedia.org/wiki/Rust_(lenguaje)")
        );
        assert_eq!(
            link_target("https://ejemplo.com/a)").as_deref(),
            Some("https://ejemplo.com/a")
        );
        assert_eq!(
            link_target("https://es.wikipedia.org/wiki/Rust_(lenguaje)).").as_deref(),
            Some("https://es.wikipedia.org/wiki/Rust_(lenguaje)")
        );
        assert_eq!(
            link_target("https://ejemplo.com/a[1]).").as_deref(),
            Some("https://ejemplo.com/a[1]")
        );
        assert_eq!(
            link_target("https://ejemplo.com/a{1}}!").as_deref(),
            Some("https://ejemplo.com/a%7B1%7D")
        );
        // En "(ver https://ejemplo.com/a)", la palabra del enlace pierde el ")" sobrante.
        let m: HashMap<String, EmoteInfo> = HashMap::new();
        let tokens = tokenize("(ver https://ejemplo.com/a)", &[], |w| m.get(w));
        assert_eq!(
            tokens,
            vec![
                Token::Text("(ver".into()),
                Token::Link("https://ejemplo.com/a)".into()),
            ]
        );
        if let Token::Link(raw) = &tokens[1] {
            assert_eq!(link_target(raw).as_deref(), Some("https://ejemplo.com/a"));
        }
        // Propiedad de idempotencia: normalizar la salida devuelve la misma URL.
        for raw in [
            "WWW.Ejemplo.com",
            "https://ejemplo.com/a).",
            "https://es.wikipedia.org/wiki/Rust_(lenguaje)).",
            "http://t.co/abc!",
        ] {
            let target = link_target(raw).expect("debería ser válido");
            assert_eq!(link_target(&target).as_deref(), Some(target.as_str()));
        }
    }

    #[test]
    fn link_target_rejects_unsafe_or_malformed_inputs() {
        for bad in [
            "javascript:alert(1)",
            "file:///C:/x",
            "http://",
            "https://",
            "www.",
            r"WWW.\\servidor\x",
            r"https://ejemplo.com\ruta",
            "http://localhost",
            "https://.ejemplo.com",
            "https://ejemplo.com./ruta",
            "https://a..b.com",
            "https:ejemplo.com",
            "https://www.twitch.tv@evil.com/login",
            "https://user:pass@ejemplo.com/",
            "https://@ejemplo.com/",
            "http://192.168.1.1",
            "http://0x7f.1",
            "http://127.0.0.1/x",
            "http://[::1]/x",
            "https://ejemplo.com/\tok",
            "https://ejemplo.com/\nok",
            "https://ejemplo.com/\rok",
            "abcñ",
            "ñandú",
            "",
        ] {
            assert_eq!(link_target(bad), None, "debería rechazar {bad:?}");
        }
    }

    #[test]
    fn invalid_links_stay_plain_text_in_tokenize() {
        let m: HashMap<String, EmoteInfo> = HashMap::new();
        let text =
            r"javascript:alert(1) file:///C:/x http:// www. WWW.\\servidor\x http://localhost";
        let tokens = tokenize(text, &[], |w| m.get(w));
        assert_eq!(tokens, vec![Token::Text(text.into())]);
    }

    #[test]
    fn sub_plan_labels_match_spanish_tiers() {
        assert_eq!(SubPlan::parse("Prime").label(), "Prime");
        assert_eq!(SubPlan::parse("1000").label(), "Nivel 1");
        assert_eq!(SubPlan::parse("2000").label(), "Nivel 2");
        assert_eq!(SubPlan::parse("3000").label(), "Nivel 3");
        assert_eq!(SubPlan::parse("Custom").label(), "Custom");
    }

    #[test]
    fn format_notice_renders_every_event_in_spanish() {
        assert_eq!(
            format_notice(&ChatNotice::Sub {
                plan: SubPlan::Prime
            }),
            "se ha suscrito con Prime."
        );
        assert_eq!(
            format_notice(&ChatNotice::Sub {
                plan: SubPlan::Tier2
            }),
            "se ha suscrito con Nivel 2."
        );

        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 4,
                streak_months: None,
            }),
            "se ha suscrito con Nivel 1. ¡Lleva 4 meses!"
        );
        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 1,
                streak_months: Some(1),
            }),
            "se ha suscrito con Nivel 1. ¡Lleva 1 mes! Racha de 1 mes."
        );
        assert_eq!(
            format_notice(&ChatNotice::Resub {
                plan: SubPlan::Tier3,
                cumulative_months: 12,
                streak_months: Some(2),
            }),
            "se ha suscrito con Nivel 3. ¡Lleva 12 meses! Racha de 2 meses."
        );

        assert_eq!(
            format_notice(&ChatNotice::SubGift {
                plan: SubPlan::Tier1,
                recipient: "Carlos".into(),
                anonymous: false,
            }),
            "ha regalado una suscripción de Nivel 1 a Carlos."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubGift {
                plan: SubPlan::Tier2,
                recipient: "Lucía".into(),
                anonymous: true,
            }),
            "Un anónimo ha regalado una suscripción de Nivel 2 a Lucía."
        );

        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: false,
            }),
            "va a regalar 5 suscripciones de Nivel 1 a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 1,
                anonymous: false,
            }),
            "va a regalar 1 suscripción de Nivel 1 a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: true,
            }),
            "Un anónimo va a regalar 5 suscripciones de Nivel 1 a la comunidad."
        );
        assert_eq!(
            format_notice(&ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier3,
                count: 1,
                anonymous: true,
            }),
            "Un anónimo va a regalar 1 suscripción de Nivel 3 a la comunidad."
        );

        assert_eq!(
            format_notice(&ChatNotice::GiftPaidUpgrade),
            "sigue con la suscripción que le regalaron."
        );
        assert_eq!(
            format_notice(&ChatNotice::PrimePaidUpgrade {
                plan: SubPlan::Tier1
            }),
            "ha pasado de Prime a Nivel 1."
        );

        assert_eq!(
            format_notice(&ChatNotice::Raid { viewers: 1234 }),
            "llega con una raid de 1.234 espectadores."
        );
        assert_eq!(
            format_notice(&ChatNotice::Raid { viewers: 1 }),
            "llega con una raid de 1 espectador."
        );
        assert_eq!(
            format_notice(&ChatNotice::Raid { viewers: 1_000_000 }),
            "llega con una raid de 1.000.000 espectadores."
        );

        assert_eq!(
            format_notice(&ChatNotice::Announcement {
                color: Some("PURPLE".into())
            }),
            "Anuncio"
        );
        assert_eq!(
            format_notice(&ChatNotice::Other("Mensaje cualquiera".into())),
            "Mensaje cualquiera"
        );
    }

    fn parse_usernotice(raw: &str) -> ChatLine {
        let irc = twitch_irc::message::IRCMessage::parse(raw).expect("IRC válido");
        let server = ServerMessage::try_from(irc).expect("ServerMessage válido");
        match convert(server).expect("ChatEvent esperado") {
            ChatEvent::Line(line) => *line,
            other => panic!("se esperaba ChatEvent::Line, recibido: {other:?}"),
        }
    }

    #[test]
    fn from_usernotice_extracts_structured_events_ignoring_english_system_msg() {
        let sub = parse_usernotice(
            "@badge-info=subscriber/0;badges=subscriber/0,premium/1;color=#8A2BE2;display-name=Ana;emotes=;flags=;id=id-sub;login=ana;mod=0;msg-id=sub;msg-param-cumulative-months=1;msg-param-months=0;msg-param-should-share-streak=0;msg-param-sub-plan-name=Plan;msg-param-sub-plan=Prime;room-id=1;subscriber=1;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=10;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(
            sub.notice,
            Some(ChatNotice::Sub {
                plan: SubPlan::Prime
            })
        );
        assert_eq!(
            sub.system_text.as_deref(),
            Some("se ha suscrito con Prime.")
        );
        assert!(sub.text.is_empty());

        let resub = parse_usernotice(
            "@badge-info=subscriber/4;badges=subscriber/3;color=#FF0000;display-name=Luis;emotes=25:0-4;flags=;id=id-resub;login=luis;mod=0;msg-id=resub;msg-param-cumulative-months=4;msg-param-months=0;msg-param-should-share-streak=1;msg-param-streak-months=2;msg-param-sub-plan-name=Plan;msg-param-sub-plan=1000;room-id=1;subscriber=1;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=11;user-type= :tmi.twitch.tv USERNOTICE #canal :Kappa grande!",
        );
        assert_eq!(
            resub.notice,
            Some(ChatNotice::Resub {
                plan: SubPlan::Tier1,
                cumulative_months: 4,
                streak_months: Some(2),
            })
        );
        assert_eq!(resub.text, "Kappa grande!");
        assert_eq!(resub.twitch_emotes, vec![(0, 5, "25".to_string())]);

        let subgift = parse_usernotice(
            "@badge-info=;badges=;color=;display-name=Marta;emotes=;flags=;id=id-gift;login=marta;mod=0;msg-id=subgift;msg-param-gift-months=1;msg-param-months=1;msg-param-recipient-display-name=Pepe;msg-param-recipient-id=20;msg-param-recipient-user-name=pepe;msg-param-sub-plan-name=Plan;msg-param-sub-plan=1000;room-id=1;subscriber=0;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=12;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(
            subgift.notice,
            Some(ChatNotice::SubGift {
                plan: SubPlan::Tier1,
                recipient: "Pepe".into(),
                anonymous: false,
            })
        );

        let mystery_anon = parse_usernotice(
            "@badge-info=;badges=;color=;display-name=AnAnonymousGifter;emotes=;flags=;id=id-mg;login=ananonymousgifter;mod=0;msg-id=submysterygift;msg-param-mass-gift-count=5;msg-param-sub-plan=1000;room-id=1;subscriber=0;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=274598607;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(
            mystery_anon.notice,
            Some(ChatNotice::SubMysteryGift {
                plan: SubPlan::Tier1,
                count: 5,
                anonymous: true,
            })
        );

        let gift_upgrade = parse_usernotice(
            "@badge-info=;badges=;color=;display-name=Eva;emotes=;flags=;id=id-gpu;login=eva;mod=0;msg-id=giftpaidupgrade;msg-param-sender-login=marta;msg-param-sender-name=Marta;room-id=1;subscriber=1;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=13;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(gift_upgrade.notice, Some(ChatNotice::GiftPaidUpgrade));

        let prime_upgrade = parse_usernotice(
            "@badge-info=;badges=;color=;display-name=Noa;emotes=;flags=;id=id-ppu;login=noa;mod=0;msg-id=primepaidupgrade;msg-param-sub-plan=1000;room-id=1;subscriber=1;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=14;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(
            prime_upgrade.notice,
            Some(ChatNotice::PrimePaidUpgrade {
                plan: SubPlan::Tier1
            })
        );

        let raid = parse_usernotice(
            "@badge-info=;badges=;color=;display-name=Ibai;emotes=;flags=;id=id-raid;login=ibai;mod=0;msg-id=raid;msg-param-displayName=Ibai;msg-param-login=ibai;msg-param-profileImageURL=https://example.com/p.png;msg-param-viewerCount=1234;room-id=1;subscriber=0;system-msg=ENGLISH_DECOY;tmi-sent-ts=1700000000000;user-id=15;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(raid.notice, Some(ChatNotice::Raid { viewers: 1234 }));

        let ann = parse_usernotice(
            "@badge-info=;badges=moderator/1;color=#00FF00;display-name=Mod;emotes=;flags=;id=id-ann;login=mod;mod=1;msg-id=announcement;msg-param-color=BLUE;room-id=1;subscriber=0;system-msg=;tmi-sent-ts=1700000000000;user-id=16;user-type= :tmi.twitch.tv USERNOTICE #canal :Recordatorio importante",
        );
        assert_eq!(
            ann.notice,
            Some(ChatNotice::Announcement {
                color: Some("BLUE".into())
            })
        );
        assert_eq!(ann.text, "Recordatorio importante");

        let other = parse_usernotice(
            "@badge-info=;badges=;color=;display-name=Alguien;emotes=;flags=;id=id-other;login=alguien;mod=0;msg-id=bitsbadgetier;msg-param-threshold=1000;room-id=1;subscriber=0;system-msg=Alguien\\sunlocked\\s1000\\sbits\\sbadge;tmi-sent-ts=1700000000000;user-id=17;user-type= :tmi.twitch.tv USERNOTICE #canal",
        );
        assert_eq!(
            other.notice,
            Some(ChatNotice::Other("Alguien unlocked 1000 bits badge".into()))
        );
    }

    #[test]
    fn build_say_irc_sets_reply_parent_msg_id_tag_and_handles_me() {
        use twitch_irc::message::AsRawIRC;

        let plain = build_say_irc("canal", "hola", None);
        assert_eq!(plain.tags.0.get("reply-parent-msg-id"), None);
        assert_eq!(plain.as_raw_irc(), "PRIVMSG #canal :. hola");

        let action = build_say_irc("canal", "/me saluda", None);
        assert_eq!(action.tags.0.get("reply-parent-msg-id"), None);
        assert_eq!(action.as_raw_irc(), "PRIVMSG #canal :/me saluda");

        let reply = build_say_irc("canal", "gracias", Some("msg-42"));
        assert_eq!(
            reply.tags.0.get("reply-parent-msg-id").map(String::as_str),
            Some("msg-42")
        );
        assert_eq!(
            reply.as_raw_irc(),
            "@reply-parent-msg-id=msg-42 PRIVMSG #canal :. gracias"
        );

        let reply_me = build_say_irc("canal", "/me aplaude", Some("msg-42"));
        assert_eq!(
            reply_me
                .tags
                .0
                .get("reply-parent-msg-id")
                .map(String::as_str),
            Some("msg-42")
        );
        assert_eq!(
            reply_me.as_raw_irc(),
            "@reply-parent-msg-id=msg-42 PRIVMSG #canal :/me aplaude"
        );
    }

    #[test]
    fn privmsg_with_reply_parent_preserves_author_and_original_text() {
        let raw = "@badge-info=;badges=;color=;display-name=Luis;emotes=;flags=;id=reply-1;mod=0;reply-parent-display-name=Ana;reply-parent-msg-body=hola\\smundo;reply-parent-msg-id=parent-99;reply-parent-user-id=10;reply-parent-user-login=ana;room-id=1;subscriber=0;tmi-sent-ts=1700000000000;turbo=0;user-id=20;user-type= :luis!luis@luis.tmi.twitch.tv PRIVMSG #canal :@Ana qué tal";
        let irc = twitch_irc::message::IRCMessage::parse(raw).expect("IRC válido");
        let server = ServerMessage::try_from(irc).expect("ServerMessage válido");
        let ChatEvent::Line(line) = convert(server).expect("ChatEvent esperado") else {
            panic!("se esperaba ChatEvent::Line");
        };
        assert_eq!(
            line.reply_to,
            Some(("Ana".to_string(), "hola mundo".to_string()))
        );
    }
}
