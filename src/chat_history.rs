//! Mensajes recientes de un chat al abrirlo. Twitch no da historial por IRC, así que se
//! piden a recent-messages.robotty.de, el servicio público que usan Chatterino y DankChat.
//! Sólo se envía el nombre del canal; se puede desactivar en Ajustes → Chat.

use std::time::Duration;

use anyhow::{Context, bail};
use serde::Deserialize;
use twitch_irc::message::{IRCMessage, ServerMessage};

use crate::chat::{self, ChatEvent, ChatLine};

const ENDPOINT: &str = "https://recent-messages.robotty.de/api/v2/recent-messages";
/// Mensajes que se piden: suficientes para tener contexto sin retrasar la carga.
const LIMIT: usize = 80;
const TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    messages: Vec<String>,
    error: Option<String>,
}

/// Descarga y convierte los mensajes recientes de `channel` (nombre de usuario de Twitch).
pub async fn fetch(http: &reqwest::Client, channel: &str) -> anyhow::Result<Vec<ChatLine>> {
    let channel = channel.to_lowercase();
    if channel.is_empty()
        || !channel
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        bail!("nombre de canal no válido: {channel}");
    }
    let resp: Response = http
        .get(format!("{ENDPOINT}/{channel}?limit={LIMIT}"))
        .timeout(TIMEOUT)
        .send()
        .await
        .context("pedir el historial del chat")?
        .error_for_status()?
        .json()
        .await
        .context("leer el historial del chat")?;
    if let Some(err) = resp.error {
        bail!("el servicio de historial respondió: {err}");
    }
    Ok(parse(&resp.messages))
}

/// Convierte líneas IRC en bruto en mensajes de chat marcados como históricos. Las que no
/// son mensajes (CLEARCHAT, NOTICE…) o no se entienden se descartan.
pub fn parse(raw: &[String]) -> Vec<ChatLine> {
    raw.iter()
        .filter_map(|r| IRCMessage::parse(r).ok())
        .filter_map(|m| ServerMessage::try_from(m).ok())
        .filter_map(chat::convert)
        .filter_map(|ev| match ev {
            ChatEvent::Line(line) => Some(ChatLine {
                historical: true,
                ..*line
            }),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIVMSG: &str = "@badge-info=;badges=;color=#8A2BE2;display-name=Alguien;emotes=;\
        flags=;historical=1;id=abc-123;mod=0;rm-received-ts=1796308716544;room-id=40110994;\
        subscriber=0;tmi-sent-ts=1796308716400;turbo=0;user-id=32682377;user-type= \
        :alguien!alguien@alguien.tmi.twitch.tv PRIVMSG #reventxz :hola chat";
    const CLEARCHAT: &str = "@room-id=40110994;tmi-sent-ts=1796308716400 \
        :tmi.twitch.tv CLEARCHAT #reventxz";

    #[test]
    fn keeps_only_messages_and_marks_them_historical() {
        let raw = vec![
            PRIVMSG.to_string(),
            CLEARCHAT.to_string(),
            "basura que no es IRC".to_string(),
        ];
        let lines = parse(&raw);
        assert_eq!(lines.len(), 1);
        let l = &lines[0];
        assert!(l.historical);
        assert_eq!(l.text, "hola chat");
        assert_eq!(l.display, "Alguien");
        assert_eq!(l.channel, "reventxz");
        assert_eq!(l.id, "abc-123");
    }

    #[test]
    fn rejects_invalid_channel_names_before_any_request() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let http = reqwest::Client::new();
        for bad in ["", "../admin", "a b", "canal?x=1"] {
            let err = rt.block_on(fetch(&http, bad)).unwrap_err();
            assert!(err.to_string().contains("no válido"), "{bad}: {err}");
        }
    }
}
