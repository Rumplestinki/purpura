//! Chat de Twitch por IRC (lectura anónima o con sesión) y su modelo de mensajes.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local};
use tokio::sync::mpsc;
use twitch_irc::login::StaticLoginCredentials;
use twitch_irc::message::{
    ClearChatAction, FollowersOnlyMode, PrivmsgMessage, ServerMessage, UserNoticeMessage,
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
                            let result = match (reply_to, text.strip_prefix("/me ")) {
                                (Some(id), _) => client.say_in_reply_to(&(channel.clone(), id), text).await,
                                (None, Some(action)) => client.me(channel.clone(), action.to_string()).await,
                                (None, None) => client.say(channel.clone(), text).await,
                            };
                            if let Err(err) = result {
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

fn from_usernotice(m: UserNoticeMessage) -> ChatLine {
    ChatLine {
        id: m.message_id,
        channel: m.channel_login,
        user_id: m.sender.id,
        login: m.sender.login,
        display: m.sender.name,
        color: color(m.name_color),
        badges: badges(&m.badges),
        twitch_emotes: emote_ranges(&m.emotes),
        text: m.message_text.unwrap_or_default(),
        kind: LineKind::System,
        system_text: Some(m.system_message),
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
}
