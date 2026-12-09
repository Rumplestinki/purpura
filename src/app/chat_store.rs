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
    /// Si el usuario pausó el desplazamiento del chat (permite crecer hasta `PAUSED_MAX_CHAT_LINES`).
    pub(super) paused: bool,
    /// Total de líneas descartadas por delante en este canal (índice lógico de `lines[0]`).
    pub(super) dropped_lines: u64,
    /// Instantánea congelada de la lista mientras el chat está en pausa.
    pub(super) pause_view: Option<super::chat_pause::PausedView>,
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
    pub reply_to: Option<chat::ReplyTarget>,
    pub user_card: Option<UserCard>,
    pub tab: ChatTab,
    pub chatters: VecDeque<String>,
    pub unread_moments: usize,
    pub jump_bottom: bool,
    /// Emotes de Twitch que la cuenta puede usar aquí y los sets de los que salen.
    pub twitch_emotes: Vec<helix::TwitchEmote>,
    pub(super) twitch_emotes_ver: u64,
    pub emote_sets: Vec<String>,
    pub(super) own_twitch_cache: super::input_preview::OwnTwitchEmoteCache,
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
            paused: false,
            dropped_lines: 0,
            pause_view: None,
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
            own_twitch_cache: super::input_preview::OwnTwitchEmoteCache::default(),
            picker: emote_picker::Picker::default(),
            only_mentions: false,
            user_search: String::new(),
        }
    }
}

pub const MAX_CHAT_LINES: usize = 1500;
/// Tope acotado de memoria mientras el usuario lee el chat en pausa.
pub const PAUSED_MAX_CHAT_LINES: usize = 2 * MAX_CHAT_LINES;

/// Formatea una duración de expulsión en la unidad mayor exacta:
/// días (86 400 s), horas (3 600 s), minutos (60 s) o segundos.
pub(super) fn format_timeout_duration(seconds: u64) -> String {
    const UNITS: [(u64, &str, &str); 3] = [
        (86_400, "día", "días"),
        (3_600, "hora", "horas"),
        (60, "minuto", "minutos"),
    ];
    if seconds > 0 {
        for (unit, singular, plural) in UNITS {
            if seconds.is_multiple_of(unit) {
                let n = seconds / unit;
                return format!("{n} {}", if n == 1 { singular } else { plural });
            }
        }
    }
    format!(
        "{seconds} {}",
        if seconds == 1 { "segundo" } else { "segundos" }
    )
}

/// Texto legible para una expulsión temporal o un baneo permanente.
fn format_clear_user(login: &str, seconds: Option<u64>) -> String {
    match seconds {
        Some(s) => format!(
            "{login} ha sido expulsado temporalmente durante {}.",
            format_timeout_duration(s)
        ),
        None => format!("{login} ha sido baneado permanentemente."),
    }
}

/// Línea informativa local (avisos del sistema).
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
        notice: None,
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

/// Línea de moderación local (expulsiones, baneos y limpieza del chat).
pub fn make_moderation_line(channel: &str, text: &str) -> chat::ChatLine {
    let mut line = make_system_line(channel, text);
    line.kind = chat::LineKind::Moderation;
    line
}

impl ChannelChat {
    /// Incrementa el contador de versión cuando cambian las líneas del chat.
    pub fn bump_lines(&mut self) {
        self.lines_version = self.lines_version.wrapping_add(1);
    }

    /// Límite vigente de mensajes retenidos en memoria según si el chat está en pausa.
    pub(super) fn line_limit(&self) -> usize {
        if self.paused {
            PAUSED_MAX_CHAT_LINES
        } else {
            MAX_CHAT_LINES
        }
    }

    /// Índice lógico de la línea situada en la posición `idx` de `lines`.
    pub(super) fn seq_of(&self, idx: usize) -> u64 {
        self.dropped_lines.saturating_add(idx as u64)
    }

    /// Devuelve la línea correspondiente al índice lógico `seq` si sigue en memoria.
    #[cfg(test)]
    pub(super) fn line_by_seq(&self, seq: u64) -> Option<&chat::ChatLine> {
        let idx = usize::try_from(seq.checked_sub(self.dropped_lines)?).ok()?;
        self.lines.get(idx)
    }

    /// Itera sobre las líneas aún en memoria a partir del índice lógico `seq`.
    pub(super) fn lines_since(&self, seq: u64) -> impl Iterator<Item = &chat::ChatLine> {
        let skip = seq
            .saturating_sub(self.dropped_lines)
            .min(self.lines.len() as u64) as usize;
        self.lines.iter().skip(skip)
    }

    /// Índice lógico exclusivo siguiente al último mensaje almacenado.
    pub(super) fn total_pushed(&self) -> u64 {
        self.seq_of(self.lines.len())
    }

    /// Recorta por delante hasta `line_limit()`, actualizando `dropped_lines`.
    pub(super) fn trim_to_limit(&mut self) -> usize {
        let limit = self.line_limit();
        let mut removed = 0;
        while self.lines.len() > limit {
            self.lines.pop_front();
            removed += 1;
        }
        self.dropped_lines = self.dropped_lines.saturating_add(removed as u64);
        removed
    }

    /// Inserta una línea respetando el límite actual (normal o en pausa) e invalida cachés.
    pub(super) fn push_chat_line(&mut self, line: chat::ChatLine) -> usize {
        self.lines.push_back(line);
        let removed = self.trim_to_limit();
        self.bump_lines();
        removed
    }

    /// Activa o desactiva el modo pausa. Al reanudar recorta al límite normal.
    pub(super) fn set_paused(&mut self, paused: bool) -> usize {
        if self.paused == paused {
            return 0;
        }
        self.paused = paused;
        if !paused {
            let removed = self.trim_to_limit();
            if removed > 0 {
                self.bump_lines();
            }
            removed
        } else {
            0
        }
    }

    /// Sale del modo pausa descartando la instantánea y recortando el búfer al tope normal.
    pub(super) fn resume(&mut self) -> usize {
        self.pause_view = None;
        self.set_paused(false)
    }

    /// Vacía las líneas del chat manteniendo coherente `dropped_lines` e invalidando cachés.
    pub(super) fn clear_lines(&mut self) {
        let cleared = self.lines.len() as u64;
        self.lines.clear();
        self.dropped_lines = self.dropped_lines.saturating_add(cleared);
        self.resume();
        self.bump_lines();
    }

    /// Añade un aviso local a este chat (útil mientras el chat está "prestado" a la vista).
    pub fn local_notice(&mut self, text: &str) {
        self.push_chat_line(make_system_line(&self.login, text));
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
        let fresh_len = fresh.len() as u64;
        chat.lines = fresh.into_iter().chain(live).collect();
        chat.trim_to_limit();
        chat.bump_lines();
        if fresh_len > 0 {
            self.shift_pause_cursors(login, fresh_len);
        }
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
                self.mark_paused_user_deleted(&channel, &login);
                let what = format_clear_user(&login, seconds);
                self.moderation_line(&channel, &what);
            }
            ChatEvent::ClearAll { channel } => {
                if let Some(chat) = self.chats.get_mut(&channel) {
                    chat.clear_lines();
                }
                self.resume_pauses_showing(&channel);
                self.moderation_line(&channel, "Un moderador limpió el chat.");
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
                self.mark_paused_message_deleted(&channel, &message_id);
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

    pub fn moderation_line(&mut self, channel: &str, text: &str) {
        self.push_line(make_moderation_line(channel, text));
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

    /// Detectores de momentos desde cero: al encenderlos, el hueco en que no avanzaron no
    /// cuenta como un chat en silencio.
    pub(super) fn restart_moment_detectors(&mut self) {
        let sensitivity = self.cfg.moments_sensitivity;
        for chat in self.chats.values_mut() {
            chat.detector = crate::moments::MomentDetector::new(sensitivity);
        }
    }

    pub(super) fn record_moment(&mut self, channel: &str, m: crate::moments::Moment) {
        let live_pos = self
            .tiles
            .iter()
            .find(|t| t.live_login() == Some(channel))
            .and_then(|t| t.props().cache.map(|c| c.1));
        if let Some(chat) = self.chats.get_mut(channel) {
            chat.record_moment(m, live_pos, self.cfg.moments_active());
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

        let moments_on = self.cfg.moments_active();
        let mut detected = None;
        let Some(chat) = self.chats.get_mut(&channel) else {
            return;
        };
        if moments_on
            && !matches!(
                line.kind,
                chat::LineKind::System | chat::LineKind::Moderation
            )
            && !line.historical
        {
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
        chat.push_chat_line(line);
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

    /// Estado del detector de momentos de `canal` (no expone sus campos).
    fn detector_state(app: &super::App) -> String {
        format!("{:?}", app.chats["canal"].detector)
    }

    fn viewer_line() -> crate::chat::ChatLine {
        let mut line = super::make_system_line("canal", "");
        line.kind = crate::chat::LineKind::Normal;
        line.system_text = None;
        line.login = "ana".into();
        line.display = "Ana".into();
        line.text = "GOLAZO".into();
        line
    }

    #[test]
    fn moments_detector_costs_nothing_while_the_tab_is_off() {
        let mut app = super::super::chat_pause::test_support::test_app();
        assert!(!app.cfg.moments_tab, "apagada por defecto");
        app.chats
            .insert("canal".into(), super::ChannelChat::new("canal", 1.0));
        let idle = detector_state(&app);

        app.handle_chat(crate::chat::ChatEvent::Line(Box::new(viewer_line())));
        app.tick_periodic_and_moments();
        assert_eq!(detector_state(&app), idle, "ni mensajes ni reloj");
        assert_eq!(app.chats["canal"].lines.len(), 1, "el mensaje sí se ve");

        app.cfg.moments_tab = true;
        app.handle_chat(crate::chat::ChatEvent::Line(Box::new(viewer_line())));
        assert_ne!(detector_state(&app), idle, "encendida cuenta el mensaje");
    }

    #[test]
    fn restarting_detectors_forgets_the_old_clock() {
        let mut app = super::super::chat_pause::test_support::test_app();
        app.cfg.moments_tab = true;
        app.chats
            .insert("canal".into(), super::ChannelChat::new("canal", 1.0));
        let fresh = detector_state(&app);
        app.handle_chat(crate::chat::ChatEvent::Line(Box::new(viewer_line())));
        assert_ne!(detector_state(&app), fresh);
        app.restart_moment_detectors();
        assert_eq!(detector_state(&app), fresh);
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

    fn numbered_line(channel: &str, n: usize) -> crate::chat::ChatLine {
        let mut l = super::make_system_line(channel, "");
        l.id = format!("msg-{n}");
        l.login = "ana".into();
        l.display = "Ana".into();
        l.text = format!("mensaje {n}");
        l.kind = crate::chat::LineKind::Normal;
        l.system_text = None;
        l
    }

    #[test]
    fn paused_buffer_keeps_lines_up_to_double_cap_and_bounds_memory() {
        assert_eq!(super::PAUSED_MAX_CHAT_LINES, 2 * super::MAX_CHAT_LINES);
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.set_paused(true);

        let above_normal = super::MAX_CHAT_LINES + 400;
        for n in 0..above_normal {
            assert_eq!(chat.push_chat_line(numbered_line("ibai", n)), 0);
        }
        assert_eq!(chat.lines.len(), above_normal);
        assert_eq!(chat.dropped_lines, 0);
        assert_eq!(chat.lines.front().map(|l| l.id.as_str()), Some("msg-0"));

        // Al superar el límite de pausa se descartan sólo las más antiguas para acotar memoria.
        let extra = super::PAUSED_MAX_CHAT_LINES - above_normal + 25;
        let mut total_dropped = 0;
        for n in above_normal..(above_normal + extra) {
            total_dropped += chat.push_chat_line(numbered_line("ibai", n));
        }
        assert_eq!(chat.lines.len(), super::PAUSED_MAX_CHAT_LINES);
        assert_eq!(total_dropped, 25);
        assert_eq!(chat.dropped_lines, 25);
        assert_eq!(chat.lines.front().map(|l| l.id.as_str()), Some("msg-25"));
        assert_eq!(
            chat.total_pushed(),
            (above_normal + extra) as u64,
            "total_pushed debe reflejar líneas descartadas más las presentes"
        );
    }

    #[test]
    fn resuming_trims_paused_buffer_back_to_normal_cap() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.set_paused(true);
        let total = super::MAX_CHAT_LINES + 350;
        for n in 0..total {
            chat.push_chat_line(numbered_line("ibai", n));
        }
        assert_eq!(chat.lines.len(), total);
        let version_before = chat.lines_version;

        let trimmed = chat.set_paused(false);
        assert_eq!(trimmed, 350);
        assert_eq!(chat.lines.len(), super::MAX_CHAT_LINES);
        assert_eq!(chat.dropped_lines, 350);
        assert_eq!(chat.lines.front().map(|l| l.id.as_str()), Some("msg-350"));
        assert_eq!(
            chat.lines.back().map(|l| l.id.as_str()),
            Some(format!("msg-{}", total - 1).as_str())
        );
        assert_ne!(
            chat.lines_version, version_before,
            "recortar al reanudar debe invalidar la caché de líneas"
        );
    }

    #[test]
    fn unpaused_chat_keeps_normal_cap() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        for n in 0..(super::MAX_CHAT_LINES + 10) {
            chat.push_chat_line(numbered_line("ibai", n));
        }
        assert_eq!(chat.lines.len(), super::MAX_CHAT_LINES);
        assert_eq!(chat.dropped_lines, 10);
        assert_eq!(chat.lines.front().map(|l| l.id.as_str()), Some("msg-10"));
    }

    #[test]
    fn seq_of_line_by_seq_resume_and_clear_lines_stay_coherent() {
        let mut chat = super::ChannelChat::new("ibai", 1.0);
        chat.set_paused(true);
        for n in 0..5 {
            chat.push_chat_line(numbered_line("ibai", n));
        }
        assert_eq!(chat.seq_of(0), 0);
        assert_eq!(chat.seq_of(4), 4);
        assert_eq!(chat.line_by_seq(2).map(|l| l.id.as_str()), Some("msg-2"));

        // Simulamos expulsión de 2 líneas.
        chat.lines.pop_front();
        chat.lines.pop_front();
        chat.dropped_lines += 2;
        assert_eq!(chat.seq_of(0), 2);
        assert!(chat.line_by_seq(1).is_none());
        assert_eq!(chat.line_by_seq(2).map(|l| l.id.as_str()), Some("msg-2"));

        chat.clear_lines();
        assert!(chat.lines.is_empty());
        assert!(!chat.paused);
        assert!(chat.pause_view.is_none());
        assert_eq!(chat.dropped_lines, 5);
        assert_eq!(chat.total_pushed(), 5);
    }

    #[test]
    fn insert_history_in_paused_single_and_combined_secondary_does_not_inflate_new_count() {
        let ctx = eframe::egui::Context::default();
        let mut app = super::super::chat_pause::test_support::test_app();
        let mut chat_a = super::ChannelChat::new("canal_a", 1.0);
        let mut chat_b = super::ChannelChat::new("canal_b", 1.0);
        for n in 0..180 {
            chat_a.push_chat_line(numbered_line("canal_a", n));
            chat_b.push_chat_line(numbered_line("canal_b", n));
        }
        let mut cache = super::super::chat_list::CombinedLinesCache::default();
        let filter = super::super::chat_list::LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        let mut step = |ca: &mut super::ChannelChat,
                        cb: &mut super::ChannelChat,
                        time: f64,
                        events: Vec<eframe::egui::Event>| {
            let mut paused = None;
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(0.0, 0.0),
                    eframe::egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                eframe::egui::CentralPanel::default().show(ui, |ui| {
                    paused = super::super::chat_pause::chat_scroll_view(
                        ui,
                        super::super::chat_pause::ChatSetMut {
                            primary: ca,
                            others: std::slice::from_mut(cb),
                        },
                        &mut cache,
                        &filter,
                        200.0,
                        false,
                        |ui, lines| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &l in lines {
                                ui.label(&l.text);
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
            paused
        };

        for i in 0..4 {
            step(&mut chat_a, &mut chat_b, i as f64 * 0.05, vec![]);
        }
        let center = eframe::egui::pos2(150.0, 100.0);
        step(
            &mut chat_a,
            &mut chat_b,
            0.25,
            vec![eframe::egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat_a,
            &mut chat_b,
            0.30,
            vec![eframe::egui::Event::MouseWheel {
                unit: eframe::egui::MouseWheelUnit::Point,
                delta: eframe::egui::vec2(0.0, 500.0),
                phase: eframe::egui::TouchPhase::Move,
                source: eframe::egui::MouseWheelSource::Wheel,
                modifiers: eframe::egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(&mut chat_a, &mut chat_b, 0.30 + i as f64 * 0.05, vec![]);
        }
        assert!(chat_a.pause_view.is_some());
        let frozen_before = chat_a.pause_view.as_ref().expect("pv").rows().len();

        app.chats.insert("canal_a".into(), chat_a);
        app.chats.insert("canal_b".into(), chat_b);

        // Llega historial tardío para el canal secundario (canal_b) y para el principal (canal_a).
        let hist_b: Vec<_> = (0..15)
            .map(|i| {
                let mut l = numbered_line("canal_b", 1_000 + i);
                l.historical = true;
                l
            })
            .collect();
        let hist_a: Vec<_> = (0..10)
            .map(|i| {
                let mut l = numbered_line("canal_a", 2_000 + i);
                l.historical = true;
                l
            })
            .collect();
        app.insert_history("canal_b", hist_b);
        app.insert_history("canal_a", hist_a);

        let mut chat_a = app.chats.remove("canal_a").expect("canal_a");
        let mut chat_b = app.chats.remove("canal_b").expect("canal_b");
        assert!(chat_a.pause_view.is_some(), "la pausa debe mantenerse");
        assert_eq!(
            chat_a.pause_view.as_ref().expect("pv").rows().len(),
            frozen_before,
            "las filas congeladas no deben alterarse al insertar historial"
        );
        let paused = step(&mut chat_a, &mut chat_b, 1.00, vec![]).expect("sigue en pausa");
        assert_eq!(
            paused.1, 0,
            "el historial antepuesto no debe inflar el contador de nuevos mensajes"
        );

        // Un mensaje en directo posterior sí se cuenta exactamente como 1 nuevo.
        chat_b.push_chat_line(numbered_line("canal_b", 9_999));
        let paused2 = step(&mut chat_a, &mut chat_b, 1.05, vec![]).expect("sigue en pausa");
        assert_eq!(paused2.1, 1);
    }

    #[test]
    fn clear_all_in_pause_clears_lines_resumes_and_keeps_dropped_coherent() {
        let mut app = super::super::chat_pause::test_support::test_app();
        let mut chat = super::ChannelChat::new("canal_a", 1.0);
        chat.set_paused(true);
        for n in 0..10 {
            chat.push_chat_line(numbered_line("canal_a", n));
        }
        // Pausamos también una vista combinada sobre canal_b para comprobar que ClearAll en un
        // canal secundario limpia esa pausa y evita dejar mensajes borrados congelados.
        let mut chat_b = super::ChannelChat::new("canal_b", 1.0);
        chat_b.set_paused(true);
        chat_b.push_chat_line(numbered_line("canal_b", 0));

        // Simulamos la instantánea en canal_a y en canal_b mediante scroll real.
        let ctx = eframe::egui::Context::default();
        let mut cache = super::super::chat_list::CombinedLinesCache::default();
        let filter = super::super::chat_list::LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        for n in 10..200 {
            chat.push_chat_line(numbered_line("canal_a", n));
        }
        let mut step = |c: &mut super::ChannelChat, time: f64, events: Vec<eframe::egui::Event>| {
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(0.0, 0.0),
                    eframe::egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                eframe::egui::CentralPanel::default().show(ui, |ui| {
                    super::super::chat_pause::chat_scroll_view(
                        ui,
                        super::super::chat_pause::ChatSetMut {
                            primary: c,
                            others: &mut [],
                        },
                        &mut cache,
                        &filter,
                        200.0,
                        false,
                        |ui, lines| {
                            for &l in lines {
                                ui.label(&l.text);
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
        };
        for i in 0..4 {
            step(&mut chat, i as f64 * 0.05, vec![]);
        }
        let center = eframe::egui::pos2(150.0, 100.0);
        step(
            &mut chat,
            0.25,
            vec![eframe::egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat,
            0.30,
            vec![eframe::egui::Event::MouseWheel {
                unit: eframe::egui::MouseWheelUnit::Point,
                delta: eframe::egui::vec2(0.0, 500.0),
                phase: eframe::egui::TouchPhase::Move,
                source: eframe::egui::MouseWheelSource::Wheel,
                modifiers: eframe::egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(&mut chat, 0.30 + i as f64 * 0.05, vec![]);
        }
        assert!(chat.paused && chat.pause_view.is_some());

        app.chats.insert("canal_a".into(), chat);
        app.handle_chat(crate::chat::ChatEvent::ClearAll {
            channel: "canal_a".into(),
        });

        let chat = app.chats.get("canal_a").expect("canal_a");
        assert!(!chat.paused, "ClearAll debe sacar del modo pausa");
        assert!(chat.pause_view.is_none());
        assert_eq!(chat.dropped_lines, 200);
        assert_eq!(chat.lines.len(), 1);
        assert_eq!(
            chat.lines[0].system_text.as_deref(),
            Some("Un moderador limpió el chat.")
        );
        // También comprobamos ClearAll sobre canal_a cuando canal_b mantiene una pausa combinada
        // que incluye a canal_a: canal_b debe salir de pausa para no congelar mensajes borrados.
        let mut chat_a2 = super::ChannelChat::new("canal_a", 1.0);
        let mut chat_b2 = super::ChannelChat::new("canal_b", 1.0);
        for n in 0..180 {
            chat_a2.push_chat_line(numbered_line("canal_a", n));
            chat_b2.push_chat_line(numbered_line("canal_b", n));
        }
        let mut step_comb = |ca: &mut super::ChannelChat,
                             cb: &mut super::ChannelChat,
                             time: f64,
                             events: Vec<eframe::egui::Event>| {
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(0.0, 0.0),
                    eframe::egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                eframe::egui::CentralPanel::default().show(ui, |ui| {
                    super::super::chat_pause::chat_scroll_view(
                        ui,
                        super::super::chat_pause::ChatSetMut {
                            primary: cb,
                            others: std::slice::from_mut(ca),
                        },
                        &mut cache,
                        &filter,
                        200.0,
                        false,
                        |ui, lines| {
                            for &l in lines {
                                ui.label(&l.text);
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
        };
        for i in 0..4 {
            step_comb(&mut chat_a2, &mut chat_b2, 2.0 + i as f64 * 0.05, vec![]);
        }
        step_comb(
            &mut chat_a2,
            &mut chat_b2,
            2.25,
            vec![eframe::egui::Event::PointerMoved(center)],
        );
        step_comb(
            &mut chat_a2,
            &mut chat_b2,
            2.30,
            vec![eframe::egui::Event::MouseWheel {
                unit: eframe::egui::MouseWheelUnit::Point,
                delta: eframe::egui::vec2(0.0, 500.0),
                phase: eframe::egui::TouchPhase::Move,
                source: eframe::egui::MouseWheelSource::Wheel,
                modifiers: eframe::egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step_comb(&mut chat_a2, &mut chat_b2, 2.30 + i as f64 * 0.05, vec![]);
        }
        assert!(chat_b2.paused && chat_b2.pause_view.is_some());
        app.chats.insert("canal_a".into(), chat_a2);
        app.chats.insert("canal_b".into(), chat_b2);
        app.handle_chat(crate::chat::ChatEvent::ClearAll {
            channel: "canal_a".into(),
        });
        assert!(!app.chats["canal_a"].paused);
        assert!(!app.chats["canal_b"].paused);
        assert!(app.chats["canal_b"].pause_view.is_none());
    }

    #[test]
    fn delete_and_clear_user_mark_frozen_paused_rows_as_deleted() {
        let ctx = eframe::egui::Context::default();
        let mut app = super::super::chat_pause::test_support::test_app();
        let mut chat = super::ChannelChat::new("canal_a", 1.0);
        for n in 0..200 {
            let mut l = numbered_line("canal_a", n);
            if n == 195 {
                l.login = "troll".into();
            }
            chat.push_chat_line(l);
        }
        let mut cache = super::super::chat_list::CombinedLinesCache::default();
        let filter = super::super::chat_list::LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        };
        let mut step = |c: &mut super::ChannelChat, time: f64, events: Vec<eframe::egui::Event>| {
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::pos2(0.0, 0.0),
                    eframe::egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                eframe::egui::CentralPanel::default().show(ui, |ui| {
                    super::super::chat_pause::chat_scroll_view(
                        ui,
                        super::super::chat_pause::ChatSetMut {
                            primary: c,
                            others: &mut [],
                        },
                        &mut cache,
                        &filter,
                        200.0,
                        false,
                        |ui, lines| {
                            for &l in lines {
                                ui.label(&l.text);
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
        };
        for i in 0..4 {
            step(&mut chat, i as f64 * 0.05, vec![]);
        }
        let center = eframe::egui::pos2(150.0, 100.0);
        step(
            &mut chat,
            0.25,
            vec![eframe::egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat,
            0.30,
            vec![eframe::egui::Event::MouseWheel {
                unit: eframe::egui::MouseWheelUnit::Point,
                delta: eframe::egui::vec2(0.0, 500.0),
                phase: eframe::egui::TouchPhase::Move,
                source: eframe::egui::MouseWheelSource::Wheel,
                modifiers: eframe::egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(&mut chat, 0.30 + i as f64 * 0.05, vec![]);
        }

        app.chats.insert("canal_a".into(), chat);
        app.handle_chat(crate::chat::ChatEvent::Delete {
            channel: "canal_a".into(),
            message_id: "msg-190".into(),
        });
        app.handle_chat(crate::chat::ChatEvent::ClearUser {
            channel: "canal_a".into(),
            login: "troll".into(),
            seconds: Some(600),
        });

        let pv = app.chats["canal_a"]
            .pause_view
            .as_ref()
            .expect("sigue en pausa");
        assert!(pv.rows().iter().any(|r| r.id == "msg-190" && r.deleted));
        assert!(pv.rows().iter().any(|r| r.login == "troll" && r.deleted));
    }

    #[test]
    fn timeout_duration_uses_largest_exact_unit_with_spanish_plurals() {
        let cases = [
            (0, "0 segundos"),
            (1, "1 segundo"),
            (90, "90 segundos"),
            (60, "1 minuto"),
            (600, "10 minutos"),
            (3600, "1 hora"),
            (14400, "4 horas"),
            (86400, "1 día"),
            (604800, "7 días"),
        ];
        for (secs, want) in cases {
            assert_eq!(
                super::format_timeout_duration(secs),
                want,
                "duración para {secs} s"
            );
        }
    }

    #[test]
    fn clear_user_writes_readable_timeout_and_permanent_ban_notices() {
        let mut app = super::super::chat_pause::test_support::test_app();
        app.chats
            .insert("canal".into(), super::ChannelChat::new("canal", 1.0));

        app.handle_chat(crate::chat::ChatEvent::ClearUser {
            channel: "canal".into(),
            login: "k4l3si".into(),
            seconds: Some(14_400),
        });
        app.handle_chat(crate::chat::ChatEvent::ClearUser {
            channel: "canal".into(),
            login: "mohcursedragon".into(),
            seconds: None,
        });

        let lines = &app.chats["canal"].lines;
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0].system_text.as_deref(),
            Some("k4l3si ha sido expulsado temporalmente durante 4 horas.")
        );
        assert_eq!(
            lines[1].system_text.as_deref(),
            Some("mohcursedragon ha sido baneado permanentemente.")
        );
    }
}
