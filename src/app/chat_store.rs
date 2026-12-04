//! Almacén de chats por canal: historial, eventos IRC, tokenización de emotes y momentos.

use std::collections::VecDeque;
use std::time::Instant;

use super::{App, ChatTab, Event, MomentEntry, UserCard, emote_picker, moderation};
use crate::chat::{self, ChatCmd, ChatEvent};
use crate::emotes::{self, EmoteMap};
use crate::helix;

pub struct ChannelChat {
    pub login: String,
    pub room_id: Option<String>,
    pub lines: VecDeque<chat::ChatLine>,
    /// Versión que sube al añadir, borrar o retokenizar mensajes (invalida cachés de lista).
    pub(super) lines_version: u64,
    pub emotes: EmoteMap,
    pub(super) emotes_ver: u64,
    pub is_mod: bool,
    pub slow_secs: Option<u64>,
    pub subs_only: bool,
    pub emote_only: bool,
    pub followers_mins: Option<i64>,
    pub unique_chat: bool,
    /// Acción de moderación esperando confirmación (banear, advertir, limpiar).
    pub(super) pending: Option<moderation::Pending>,
    pub moments: Vec<MomentEntry>,
    /// Cuándo se registró el último momento (no depende del tope de 60): tiñe la pestaña.
    pub last_moment_at: Option<Instant>,
    pub detector: crate::moments::MomentDetector,
    pub joined_at: Instant,
    pub input: String,
    pub reply_to: Option<(String, String)>,
    pub user_card: Option<UserCard>,
    pub tab: ChatTab,
    pub chatters: VecDeque<String>,
    pub unread_moments: usize,
    pub jump_bottom: bool,
    /// Emotes de Twitch que la cuenta puede usar aquí y los sets de los que salen.
    pub twitch_emotes: Vec<helix::TwitchEmote>,
    pub(super) twitch_emotes_ver: u64,
    pub emote_sets: Vec<String>,
    pub picker: emote_picker::Picker,
    /// Mostrar sólo los mensajes que me mencionan.
    pub only_mentions: bool,
    /// Texto del buscador de usuarios del menú de moderación.
    pub user_search: String,
}

impl ChannelChat {
    pub(super) fn new(login: &str, sensitivity: f32) -> Self {
        Self {
            login: login.to_string(),
            room_id: None,
            lines: VecDeque::new(),
            lines_version: 0,
            emotes: EmoteMap::new(),
            emotes_ver: 0,
            is_mod: false,
            slow_secs: None,
            subs_only: false,
            emote_only: false,
            followers_mins: None,
            unique_chat: false,
            pending: None,
            moments: Vec::new(),
            detector: crate::moments::MomentDetector::new(sensitivity),
            joined_at: Instant::now(),
            last_moment_at: None,
            input: String::new(),
            reply_to: None,
            user_card: None,
            tab: ChatTab::Chat,
            chatters: VecDeque::new(),
            unread_moments: 0,
            jump_bottom: false,
            twitch_emotes: Vec::new(),
            twitch_emotes_ver: 0,
            emote_sets: Vec::new(),
            picker: emote_picker::Picker::default(),
            only_mentions: false,
            user_search: String::new(),
        }
    }
}

pub const MAX_CHAT_LINES: usize = 1500;

/// Línea informativa local (avisos del sistema o de moderación).
pub fn make_system_line(channel: &str, text: &str) -> chat::ChatLine {
    chat::ChatLine {
        id: format!(
            "local-{}",
            chrono::Local::now().timestamp_nanos_opt().unwrap_or(0)
        ),
        channel: channel.to_string(),
        user_id: String::new(),
        login: String::new(),
        display: String::new(),
        color: None,
        badges: Vec::new(),
        text: String::new(),
        twitch_emotes: Vec::new(),
        kind: chat::LineKind::System,
        system_text: Some(text.to_string()),
        time: chrono::Local::now(),
        reply_to: None,
        bits: None,
        tokens: Vec::new(),
        deleted: false,
        mention: false,
        highlight: false,
        historical: false,
    }
}

impl ChannelChat {
    /// Incrementa el contador de versión cuando cambian las líneas del chat.
    pub fn bump_lines(&mut self) {
        self.lines_version = self.lines_version.wrapping_add(1);
    }

    /// Añade un aviso local a este chat (útil mientras el chat está "prestado" a la vista).
    pub fn local_notice(&mut self, text: &str) {
        self.lines.push_back(make_system_line(&self.login, text));
        while self.lines.len() > MAX_CHAT_LINES {
            self.lines.pop_front();
        }
        self.bump_lines();
    }

    /// Registra un momento detectado en este chat, respetando `enabled`, el contador
    /// de no leídos según la pestaña activa y el tope de 60 momentos.
    pub(super) fn record_moment(
        &mut self,
        m: crate::moments::Moment,
        live_pos: Option<f64>,
        enabled: bool,
    ) {
        if !enabled {
            return;
        }
        let t = self.joined_at.elapsed().as_secs_f64();
        let ago = (t - m.start).max(0.0);
        self.moments.push(MomentEntry {
            at: chrono::Local::now() - chrono::Duration::milliseconds((ago * 1000.0) as i64),
            player_pos: live_pos.map(|p| p - ago),
            moment: m,
        });
        self.last_moment_at = Some(Instant::now());
        if self.tab != ChatTab::Moments {
            self.unread_moments += 1;
        }
        if self.moments.len() > 60 {
            self.moments.remove(0);
        }
    }
}

impl App {
    pub fn ensure_chat(&mut self, login: &str) {
        let login = login.to_lowercase();
        if !self.chats.contains_key(&login) {
            self.chats.insert(
                login.clone(),
                ChannelChat::new(&login, self.cfg.moments_sensitivity),
            );
            let _ = self.chat_tx.send(ChatCmd::Join(login.clone()));
            if self.cfg.chat_history {
                self.request_chat_history(login);
            }
        }
    }

    fn request_twitch_emotes(&self, login: String, sets: Vec<String>) {
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            match h.emote_sets(&sets).await {
                Ok(list) => b.send(Event::TwitchEmotes(login, list)),
                Err(e) => log::warn!("emotes de Twitch de {login}: {e:#}"),
            }
        });
    }

    fn request_chat_history(&self, login: String) {
        let (b, http) = (self.bridge.clone(), self.http.clone());
        self.bridge.spawn(async move {
            match crate::chat_history::fetch(&http, &login).await {
                Ok(lines) => b.send(Event::ChatHistory(login, lines)),
                Err(e) => log::warn!("historial del chat de {login}: {e:#}"),
            }
        });
    }

    /// Pone el historial delante de lo que ya haya llegado en directo, sin duplicados.
    pub(super) fn insert_history(&mut self, login: &str, lines: Vec<chat::ChatLine>) {
        let me = self.session().map(|s| s.login).unwrap_or_default();
        let mut prepared = Vec::with_capacity(lines.len());
        for mut line in lines {
            self.tokenize_line(&mut line);
            line.mention =
                !line.login.is_empty() && line.login != me && chat::mentions(&line.text, &me);
            line.highlight = chat::contains_any_ci(&line.text, &self.cfg.highlight_words);
            prepared.push(line);
        }
        let Some(chat) = self.chats.get_mut(login) else {
            return;
        };
        let known: std::collections::HashSet<String> =
            chat.lines.iter().map(|l| l.id.clone()).collect();
        let fresh: Vec<chat::ChatLine> = prepared
            .into_iter()
            .filter(|l| l.id.is_empty() || !known.contains(&l.id))
            .collect();
        for line in &fresh {
            if !line.display.is_empty() && !chat.chatters.contains(&line.display) {
                chat.chatters.push_front(line.display.clone());
            }
        }
        let live = std::mem::take(&mut chat.lines);
        chat.lines = fresh.into_iter().chain(live).collect();
        while chat.lines.len() > MAX_CHAT_LINES {
            chat.lines.pop_front();
        }
        chat.bump_lines();
    }

    /// Sale de los chats de canales que ya no se ven.
    pub fn prune_chats(&mut self) {
        let watching: Vec<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.chat_login().map(str::to_string))
            .collect();
        let stale: Vec<String> = self
            .chats
            .keys()
            .filter(|k| !watching.contains(k))
            .cloned()
            .collect();
        for login in stale {
            self.chats.remove(&login);
            let _ = self.chat_tx.send(ChatCmd::Part(login));
        }
    }

    pub(super) fn handle_chat(&mut self, ev: ChatEvent) {
        match ev {
            ChatEvent::Line(line) => self.push_line(*line),
            ChatEvent::Notice { channel, text } => {
                let target = channel
                    .map(|c| c.to_lowercase())
                    .or_else(|| self.focused_chat_login());
                match target {
                    Some(c) if self.chats.contains_key(&c) => self.system_line(&c, &text),
                    _ => self.notice(text),
                }
            }
            ChatEvent::ClearUser {
                channel,
                login,
                seconds,
            } => {
                if let Some(chat) = self.chats.get_mut(&channel) {
                    for l in chat.lines.iter_mut().filter(|l| l.login == login) {
                        l.deleted = true;
                    }
                    chat.bump_lines();
                }
                let what = match seconds {
                    Some(s) => format!("{login} fue expulsado {s} s."),
                    None => format!("{login} fue baneado."),
                };
                self.system_line(&channel, &what);
            }
            ChatEvent::ClearAll { channel } => {
                if let Some(chat) = self.chats.get_mut(&channel) {
                    chat.lines.clear();
                    chat.bump_lines();
                }
                self.system_line(&channel, "Un moderador limpió el chat.");
            }
            ChatEvent::Delete {
                channel,
                message_id,
            } => {
                if let Some(chat) = self.chats.get_mut(&channel)
                    && let Some(l) = chat.lines.iter_mut().find(|l| l.id == message_id)
                {
                    l.deleted = true;
                    chat.bump_lines();
                }
            }
            ChatEvent::RoomState {
                channel,
                room_id,
                slow_secs,
                subs_only,
                emote_only,
                followers_mins,
                unique_chat,
            } => {
                let mut need_emotes = false;
                if let Some(chat) = self.chats.get_mut(&channel) {
                    if chat.room_id.as_deref() != Some(room_id.as_str()) {
                        chat.room_id = Some(room_id.clone());
                        need_emotes = true;
                    }
                    if let Some(s) = slow_secs {
                        chat.slow_secs = (s > 0).then_some(s);
                    }
                    if let Some(s) = subs_only {
                        chat.subs_only = s;
                    }
                    if let Some(e) = emote_only {
                        chat.emote_only = e;
                    }
                    if let Some(f) = followers_mins {
                        chat.followers_mins = (f >= 0).then_some(f);
                    }
                    if let Some(u) = unique_chat {
                        chat.unique_chat = u;
                    }
                }
                if need_emotes {
                    let (b, http) = (self.bridge.clone(), self.http.clone());
                    let (c, id) = (channel.clone(), room_id.clone());
                    self.bridge.spawn(async move {
                        let map = emotes::fetch_channel(&http, &id).await;
                        b.send(Event::Emotes {
                            channel: Some(c),
                            map,
                        });
                    });
                    if !self.channel_badges.contains_key(&channel) {
                        self.load_badges(Some((channel, room_id)));
                    }
                }
            }
            ChatEvent::UserState {
                channel,
                badges,
                emote_sets,
            } => {
                let Some(chat) = self.chats.get_mut(&channel) else {
                    return;
                };
                chat.is_mod = chat::ChatLine::is_mod_or_broadcaster(&badges);
                // Twitch repite USERSTATE tras cada mensaje: sólo se piden si cambian.
                if emote_sets != chat.emote_sets && !emote_sets.is_empty() {
                    chat.emote_sets = emote_sets.clone();
                    self.request_twitch_emotes(channel, emote_sets);
                }
            }
        }
    }

    pub fn focused_chat_login(&self) -> Option<String> {
        self.tiles
            .get(self.focused)
            .and_then(|t| t.chat_login().map(str::to_string))
    }

    pub fn system_line(&mut self, channel: &str, text: &str) {
        self.push_line(make_system_line(channel, text));
    }

    fn tokenize_line(&self, line: &mut chat::ChatLine) {
        let channel_emotes = self.chats.get(&line.channel).map(|c| &c.emotes);
        let global = &self.global_emotes;
        line.tokens = chat::tokenize(&line.text, &line.twitch_emotes, |w| {
            channel_emotes
                .and_then(|m| m.get(w))
                .or_else(|| global.get(w))
        });
    }

    pub(super) fn retokenize(&mut self, channel: Option<&str>) {
        let logins: Vec<String> = match channel {
            Some(c) => vec![c.to_string()],
            None => self.chats.keys().cloned().collect(),
        };
        for login in logins {
            let Some(mut lines) = self
                .chats
                .get_mut(&login)
                .map(|c| std::mem::take(&mut c.lines))
            else {
                continue;
            };
            let n = lines.len();
            for line in lines.iter_mut().skip(n.saturating_sub(300)) {
                self.tokenize_line(line);
            }
            if let Some(c) = self.chats.get_mut(&login) {
                c.lines = lines;
                c.bump_lines();
            }
        }
    }

    pub(super) fn record_moment(&mut self, channel: &str, m: crate::moments::Moment) {
        let live_pos = self
            .tiles
            .iter()
            .find(|t| t.live_login() == Some(channel))
            .and_then(|t| t.props().cache.map(|c| c.1));
        if let Some(chat) = self.chats.get_mut(channel) {
            chat.record_moment(m, live_pos, self.cfg.moments_enabled);
        }
    }

    fn push_line(&mut self, mut line: chat::ChatLine) {
        let channel = line.channel.to_lowercase();
        if !self.chats.contains_key(&channel) {
            return;
        }
        let me = self.session().map(|s| s.login).unwrap_or_default();
        self.tokenize_line(&mut line);
        line.mention =
            !line.login.is_empty() && line.login != me && chat::mentions(&line.text, &me);
        line.highlight = chat::contains_any_ci(&line.text, &self.cfg.highlight_words);

        let moments_on = self.cfg.moments_enabled;
        let mut detected = None;
        let Some(chat) = self.chats.get_mut(&channel) else {
            return;
        };
        if moments_on && line.kind != chat::LineKind::System && !line.historical {
            let t = chat.joined_at.elapsed().as_secs_f64();
            detected = chat.detector.push(t, chat::keywords(&line.text));
        }
        if !line.display.is_empty() {
            chat.chatters.retain(|c| c != &line.display);
            chat.chatters.push_back(line.display.clone());
            if chat.chatters.len() > 300 {
                chat.chatters.pop_front();
            }
        }
        chat.lines.push_back(line);
        while chat.lines.len() > MAX_CHAT_LINES {
            chat.lines.pop_front();
        }
        chat.bump_lines();
        if let Some(m) = detected {
            self.record_moment(&channel, m);
        }
    }
}

#[cfg(test)]
mod tests {
    fn sample_moment(messages: u32) -> crate::moments::Moment {
        crate::moments::Moment {
            start: 0.0,
            messages,
            ratio: 3.5,
            top_words: vec!["GOLAZO".into()],
        }
    }

    #[test]
    fn record_moment_tracks_unread_only_outside_moments_tab() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.tab = super::ChatTab::Chat;
        chat.record_moment(sample_moment(20), Some(120.0), true);
        assert_eq!(chat.moments.len(), 1);
        assert_eq!(chat.unread_moments, 1);

        chat.tab = super::ChatTab::Moments;
        chat.record_moment(sample_moment(25), Some(150.0), true);
        assert_eq!(chat.moments.len(), 2);
        assert_eq!(
            chat.unread_moments, 1,
            "estando en la pestaña de momentos no debe incrementar los no leídos"
        );
    }

    #[test]
    fn record_moment_caps_history_at_60_newest() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        for n in 1..=65 {
            chat.record_moment(sample_moment(n), None, true);
        }
        assert_eq!(chat.moments.len(), 60);
        assert_eq!(chat.moments.first().map(|e| e.moment.messages), Some(6));
        assert_eq!(chat.moments.last().map(|e| e.moment.messages), Some(65));
    }

    #[test]
    fn record_moment_ignores_moment_when_disabled() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.record_moment(sample_moment(40), Some(80.0), false);
        assert!(chat.moments.is_empty());
        assert_eq!(chat.unread_moments, 0);
        assert_eq!(chat.last_moment_at, None);
    }

    #[test]
    fn record_moment_stamps_last_moment_even_past_the_60_cap() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        assert_eq!(chat.last_moment_at, None);
        for n in 1..=60 {
            chat.record_moment(sample_moment(n), None, true);
        }
        let at_cap = chat.last_moment_at.expect("marca tras registrar");
        chat.record_moment(sample_moment(61), None, true);
        let past_cap = chat.last_moment_at.expect("marca tras el tope");
        assert_eq!(chat.moments.len(), 60);
        assert!(past_cap >= at_cap);
    }
}
