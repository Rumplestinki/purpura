//! Pausa del desplazamiento del chat: instantánea congelada con copia propia de las filas
//! visibles, conteo de mensajes nuevos, banner flotante y salida al cambiar de contexto.

use std::sync::Arc;

use eframe::egui;

use super::chat_list::{CombinedLinesCache, LineFilter};
use super::chat_store::ChannelChat;
use super::{App, widgets};
use crate::chat::ChatLine;

/// Mensajes que se dibujan como máximo (los demás se conservan para los momentos y el historial).
pub(super) const VISIBLE_LINES: usize = 220;
/// Margen en puntos desde el fondo del chat para considerar que el usuario pausó el desplazamiento.
const PAUSED_SCROLL_MARGIN: f32 = 40.0;
/// Tope visual del contador de mensajes nuevos en el botón de chat en pausa.
const PAUSED_NEW_CAP: usize = 99;
/// Desplazamiento vertical adicional para asegurar el salto al final en `scroll_to_rect`.
const SCROLL_BOTTOM_OVERSHOOT: f32 = 1000.0;
/// Separación inferior entre el banner de pausa y el borde de la lista de mensajes.
const PAUSED_BANNER_BOTTOM_MARGIN: f32 = 8.0;
/// Margen lateral mínimo del banner de pausa respecto a la lista.
const PAUSED_BANNER_SIDE_MARGIN: f32 = 8.0;

/// Vista inmutable sobre el canal principal y los secundarios del chat combinado.
#[derive(Clone, Copy)]
pub(super) struct ChatSet<'a> {
    pub(super) primary: &'a ChannelChat,
    pub(super) others: &'a [ChannelChat],
}

impl<'a> ChatSet<'a> {
    pub(super) fn is_combined(self) -> bool {
        !self.others.is_empty()
    }

    pub(super) fn iter(self) -> impl Iterator<Item = &'a ChannelChat> {
        std::iter::once(self.primary).chain(self.others.iter())
    }

    pub(super) fn channel(self, src: usize) -> Option<&'a ChannelChat> {
        if src == 0 {
            Some(self.primary)
        } else {
            self.others.get(src - 1)
        }
    }

    pub(super) fn line(self, src: usize, idx: usize) -> Option<&'a ChatLine> {
        self.channel(src).and_then(|c| c.lines.get(idx))
    }
}

/// Vista mutable sobre el canal principal y los secundarios del chat combinado.
pub(super) struct ChatSetMut<'a> {
    pub(super) primary: &'a mut ChannelChat,
    pub(super) others: &'a mut [ChannelChat],
}

impl ChatSetMut<'_> {
    pub(super) fn as_ref(&self) -> ChatSet<'_> {
        ChatSet {
            primary: self.primary,
            others: self.others,
        }
    }

    fn is_combined(&self) -> bool {
        !self.others.is_empty()
    }

    fn clear_pause(&mut self) {
        self.primary.resume();
        for c in self.others.iter_mut() {
            c.resume();
        }
    }

    fn set_all_paused(&mut self, paused: bool) {
        self.primary.set_paused(paused);
        for c in self.others.iter_mut() {
            c.set_paused(paused);
        }
    }
}

/// Texto del botón flotante mientras el chat está en pausa.
fn paused_button_label(new_messages: usize) -> String {
    match new_messages {
        0 => "⏸ Chat en pausa · ir al final".to_string(),
        1 => "⏸ Chat en pausa · 1 nuevo · ir al final".to_string(),
        2..=PAUSED_NEW_CAP => format!("⏸ Chat en pausa · {new_messages} nuevos · ir al final"),
        _ => format!("⏸ Chat en pausa · {PAUSED_NEW_CAP}+ nuevos · ir al final"),
    }
}

#[derive(Debug, Clone)]
struct PausedChannel {
    login: String,
    last_counted_seq: u64,
}

/// Instantánea congelada de las filas visibles al pausar el chat: guarda su propia copia de
/// hasta `VISIBLE_LINES` mensajes para que las expulsiones del búfer no borren ni desplacen
/// lo que el usuario está leyendo.
#[derive(Debug, Clone)]
pub(super) struct PausedView {
    pub(super) combined: bool,
    channels: Vec<PausedChannel>,
    rows: Vec<ChatLine>,
    pub(super) new_count: usize,
}

impl PausedView {
    fn capture(combined: bool, chats: ChatSet<'_>, rows: Vec<ChatLine>) -> Self {
        let channels = chats
            .iter()
            .map(|c| PausedChannel {
                login: c.login.clone(),
                last_counted_seq: c.total_pushed(),
            })
            .collect();
        Self {
            combined,
            channels,
            rows,
            new_count: 0,
        }
    }

    /// Cuenta los mensajes visibles llegados desde el último fotograma en todos los canales activos.
    fn sync_incoming(&mut self, chats: ChatSet<'_>, filter: &LineFilter<'_>) {
        for c in chats.iter() {
            let total = c.total_pushed();
            let Some(ch) = self.channels.iter_mut().find(|ch| ch.login == c.login) else {
                self.channels.push(PausedChannel {
                    login: c.login.clone(),
                    last_counted_seq: total,
                });
                continue;
            };
            if total > ch.last_counted_seq {
                for line in c.lines_since(ch.last_counted_seq) {
                    if filter.shows(line) {
                        self.new_count = self.new_count.saturating_add(1);
                    }
                }
                ch.last_counted_seq = total;
            }
        }
    }

    /// Desplaza el cursor de `login` cuando se antepone historial para no contarlo como nuevo.
    fn shift_cursor(&mut self, login: &str, prepended: u64) {
        if let Some(ch) = self.channels.iter_mut().find(|ch| ch.login == login) {
            ch.last_counted_seq = ch.last_counted_seq.saturating_add(prepended);
        }
    }

    /// Indica si esta instantánea sigue algún mensaje o canal de `login`.
    fn tracks_channel(&self, login: &str) -> bool {
        self.channels.iter().any(|ch| ch.login == login)
    }

    /// Marca como eliminados los mensajes congelados de `login` en `channel`.
    fn mark_user_deleted(&mut self, channel: &str, login: &str) {
        for row in &mut self.rows {
            if row.channel == channel && row.login == login {
                row.deleted = true;
            }
        }
    }

    /// Marca como eliminado el mensaje `message_id` congelado en `channel`.
    fn mark_message_deleted(&mut self, channel: &str, message_id: &str) {
        for row in &mut self.rows {
            if row.channel == channel && row.id == message_id {
                row.deleted = true;
            }
        }
    }

    fn visible_indices(&self, filter: &LineFilter<'_>) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(i, l)| filter.shows(l).then_some(i))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn rows(&self) -> &[ChatLine] {
        &self.rows
    }
}

/// Dibuja el banner flotante «Chat en pausa · ir al final» en la parte inferior de `rect`.
pub(super) fn draw_paused_banner(
    ctx: &egui::Context,
    rect: egui::Rect,
    login: &str,
    new_count: usize,
) -> egui::Response {
    let label = paused_button_label(new_count);
    let pos = egui::pos2(rect.center().x, rect.bottom() - PAUSED_BANNER_BOTTOM_MARGIN);
    egui::Area::new(egui::Id::unique(("chat_paused", login)))
        .order(egui::Order::Middle)
        .pivot(egui::Align2::CENTER_BOTTOM)
        .fixed_pos(pos)
        .constrain_to(rect)
        .fade_in(false)
        .show(ctx, |ui| {
            // Sin esto el área sólo tiene de ancho lo que va del centro al borde derecho y el
            // texto se parte en tres líneas; así sólo se parte si no cabe en la lista.
            ui.set_max_width(rect.width() - 2.0 * PAUSED_BANNER_SIDE_MARGIN);
            ui.add(widgets::accent_button(&label))
        })
        .inner
}

/// Pide al `ScrollArea` saltar al fondo con coordenadas finitas (en egui 0.38 un desplazamiento
/// gigante como `f32::MAX / 4.0` desborda el resorte elástico en `inf`/`NaN` y acaba en `0.0`).
fn scroll_to_bottom(ui: &egui::Ui) {
    let r = ui.min_rect();
    let bottom = r.bottom();
    ui.scroll_to_rect(
        egui::Rect::from_min_max(
            egui::pos2(r.left(), bottom),
            egui::pos2(r.left(), bottom + SCROLL_BOTTOM_OVERSHOOT),
        ),
        Some(egui::Align::BOTTOM),
    );
}

pub(super) enum ChatScrollPlan {
    Paused {
        combined: bool,
        view: PausedView,
        visible: Vec<usize>,
    },
    Live {
        combined: bool,
        entries: Arc<[(usize, usize)]>,
        skip: usize,
    },
}

impl ChatScrollPlan {
    fn combined(&self) -> bool {
        match self {
            Self::Paused { combined, .. } | Self::Live { combined, .. } => *combined,
        }
    }

    fn snapshot_lines<'a>(&'a self, chats: ChatSet<'a>) -> Vec<&'a ChatLine> {
        match self {
            Self::Paused { view, visible, .. } => {
                visible.iter().filter_map(|&i| view.rows.get(i)).collect()
            }
            Self::Live { entries, skip, .. } => entries[*skip..]
                .iter()
                .filter_map(|&(src, idx)| chats.line(src, idx))
                .collect(),
        }
    }
}

pub(super) fn prepare_chat_scroll(
    mut chats: ChatSetMut<'_>,
    cache: &mut CombinedLinesCache,
    filter: &LineFilter<'_>,
    jump: bool,
) -> ChatScrollPlan {
    let combined = chats.is_combined();
    if jump
        || chats
            .primary
            .pause_view
            .as_ref()
            .is_some_and(|pv| pv.combined != combined)
    {
        chats.clear_pause();
    }
    if let Some(mut view) = chats.primary.pause_view.take() {
        view.sync_incoming(chats.as_ref(), filter);
        let visible = view.visible_indices(filter);
        return ChatScrollPlan::Paused {
            combined,
            view,
            visible,
        };
    }
    let entries = cache.get_or_build(filter, chats.as_ref());
    let skip = entries.len().saturating_sub(VISIBLE_LINES);
    ChatScrollPlan::Live {
        combined,
        entries,
        skip,
    }
}

fn configure_scroll_area(
    ui: &egui::Ui,
    scroll_salt: (&str, &str, bool),
    list_h: f32,
    jump: bool,
) -> egui::ScrollArea {
    let mut area = egui::ScrollArea::vertical()
        .id_salt(scroll_salt)
        .max_height(list_h);
    if jump {
        let scroll_id = ui.make_persistent_id(egui::IdSalt::new(scroll_salt));
        if let Some(prev) = egui::scroll_area::State::load(ui.ctx(), scroll_id)
            && prev.overscroll().y != 0.0
        {
            area = area.vertical_scroll_offset(prev.clamped_offset().y);
        }
        area = area.animated(false);
    }
    area.auto_shrink([false, false]).stick_to_bottom(true)
}

fn finish_chat_scroll(
    ctx: &egui::Context,
    mut chats: ChatSetMut<'_>,
    plan: ChatScrollPlan,
    inner_rect: egui::Rect,
    scrolled_up: bool,
) -> Option<(egui::Rect, usize)> {
    match plan {
        ChatScrollPlan::Paused { view, .. } if scrolled_up => {
            let new_count = view.new_count;
            chats.primary.pause_view = Some(view);
            chats.set_all_paused(true);
            Some((inner_rect, new_count))
        }
        ChatScrollPlan::Paused { .. } => {
            chats.clear_pause();
            chats.primary.jump_bottom = true;
            ctx.request_repaint();
            None
        }
        ChatScrollPlan::Live {
            combined,
            entries,
            skip,
        } if scrolled_up => {
            let rows = entries[skip..]
                .iter()
                .filter_map(|&(src, idx)| chats.as_ref().line(src, idx).cloned())
                .collect();
            chats.primary.pause_view = Some(PausedView::capture(combined, chats.as_ref(), rows));
            chats.set_all_paused(true);
            Some((inner_rect, 0))
        }
        ChatScrollPlan::Live { .. } => None,
    }
}

pub(super) fn run_chat_scroll_plan(
    ui: &mut egui::Ui,
    chats: ChatSetMut<'_>,
    plan: ChatScrollPlan,
    list_h: f32,
    jump: bool,
    mut render_rows: impl FnMut(&mut egui::Ui, &[&ChatLine]),
) -> Option<(egui::Rect, usize)> {
    let scroll_salt = ("chat_scroll", chats.primary.login.as_str(), plan.combined());
    let area = configure_scroll_area(ui, scroll_salt, list_h, jump);
    let out = {
        let lines = plan.snapshot_lines(chats.as_ref());
        area.show(ui, |ui| {
            render_rows(ui, &lines);
            if jump {
                scroll_to_bottom(ui);
            }
        })
    };
    let current_offset = out.state.clamped_offset().y;
    let max_offset = (out.content_size.y - out.inner_rect.height()).max(0.0);
    let scrolled_up = !jump && current_offset < max_offset - PAUSED_SCROLL_MARGIN;
    finish_chat_scroll(ui.ctx(), chats, plan, out.inner_rect, scrolled_up)
}

impl App {
    /// Aplica `f` a cada instantánea en pausa (sus filas son copias y no ven los cambios del búfer).
    fn for_each_pause_view(&mut self, mut f: impl FnMut(&mut PausedView)) {
        for pv in self
            .chats
            .values_mut()
            .filter_map(|c| c.pause_view.as_mut())
        {
            f(pv);
        }
    }

    /// Mueve los cursores de `login` tras anteponer `prepended` líneas de historial.
    pub(super) fn shift_pause_cursors(&mut self, login: &str, prepended: u64) {
        self.for_each_pause_view(|pv| pv.shift_cursor(login, prepended));
    }

    /// Lleva a las filas congeladas el borrado de los mensajes de un usuario.
    pub(super) fn mark_paused_user_deleted(&mut self, channel: &str, login: &str) {
        self.for_each_pause_view(|pv| pv.mark_user_deleted(channel, login));
    }

    /// Lleva a las filas congeladas el borrado de un mensaje concreto.
    pub(super) fn mark_paused_message_deleted(&mut self, channel: &str, message_id: &str) {
        self.for_each_pause_view(|pv| pv.mark_message_deleted(channel, message_id));
    }

    /// Reanuda las pausas que muestran `channel` (p. ej. tras limpiar su chat un moderador).
    pub(super) fn resume_pauses_showing(&mut self, channel: &str) {
        for chat in self.chats.values_mut() {
            if chat
                .pause_view
                .as_ref()
                .is_some_and(|pv| pv.tracks_channel(channel))
            {
                chat.resume();
            }
        }
    }

    /// Sale de la pausa en todos los chats activos y recorta al tope normal.
    pub(super) fn clear_all_chat_pauses(&mut self) {
        for chat in self.chats.values_mut() {
            chat.resume();
        }
    }

    /// Como `clear_all_chat_pauses`, incluido `chat`, que está prestado a la vista fuera del
    /// mapa (pestaña Momentos o ficha de usuario: la lista no se dibuja).
    pub(super) fn resume_chat_and_others(&mut self, chat: &mut ChannelChat) {
        chat.resume();
        self.clear_all_chat_pauses();
    }

    /// Sale de la pausa en cualquier chat que no pertenezca al conjunto `active`.
    pub(super) fn clear_inactive_chat_pauses(&mut self, active: &[String]) {
        for chat in self.chats.values_mut() {
            if !active.iter().any(|login| login == &chat.login) {
                chat.resume();
            }
        }
    }

    /// Sincroniza el estado de pausa tras cambiar o cerrar reproductores del mosaico.
    pub(super) fn sync_chat_pauses_after_tile_change(&mut self) {
        let Some(focused) = self.focused_chat_login() else {
            self.clear_all_chat_pauses();
            return;
        };
        let combined = self.combined_chat_active();
        if let Some(chat) = self.chats.get_mut(&focused)
            && chat
                .pause_view
                .as_ref()
                .is_some_and(|pv| pv.combined != combined)
        {
            self.clear_all_chat_pauses();
            return;
        }
        if combined {
            let active = self.mosaic_chat_logins();
            self.clear_inactive_chat_pauses(&active);
        } else {
            self.clear_inactive_chat_pauses(std::slice::from_ref(&focused));
        }
    }
}

#[cfg(test)]
pub(super) fn chat_scroll_view(
    ui: &mut egui::Ui,
    chats: ChatSetMut<'_>,
    cache: &mut CombinedLinesCache,
    filter: &LineFilter<'_>,
    list_h: f32,
    jump: bool,
    render_rows: impl FnMut(&mut egui::Ui, &[&ChatLine]),
) -> Option<(egui::Rect, usize)> {
    let plan = prepare_chat_scroll(
        ChatSetMut {
            primary: chats.primary,
            others: chats.others,
        },
        cache,
        filter,
        jump,
    );
    run_chat_scroll_plan(ui, chats, plan, list_h, jump, render_rows)
}

/// Arnés de pruebas compartido por los módulos del chat.
#[cfg(test)]
pub(super) mod test_support {
    use super::*;

    /// `App` mínima para pruebas: sin sesión, sin reproductores y con la ventana de 1280×760.
    pub(in crate::app) fn test_app() -> App {
        let ctx = egui::Context::default();
        let cfg = crate::config::Config::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime de prueba");
        let rt = runtime.handle().clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let bridge = super::super::Bridge {
            rt: rt.clone(),
            tx,
            ctx: ctx.clone(),
        };
        let http = crate::http_client();
        let store = crate::auth::SessionStore::default();
        let helix = crate::helix::Helix::new(http.clone(), store.clone());
        let (chat_tx, _chat_rx) = tokio::sync::mpsc::unbounded_channel();
        let images = crate::images::ImageCache::new(http.clone(), rt, ctx);
        App {
            cfg,
            cfg_dirty: false,
            last_save: std::time::Instant::now(),
            runtime: Some(runtime),
            bridge,
            rx,
            http,
            store,
            helix,
            session_seen: 0,
            session_epoch: 0,
            session_checked: true,
            chat_tx,
            images,
            main_hwnd: None,
            tools: super::super::Tools {
                streamlink: None,
                mpv: None,
                input_conf: None,
                mpv_media_controls: None,
            },
            page: super::super::Page::Watch,
            page_epoch: 0,
            back_stack: Vec::new(),
            explore_tab: super::super::ExploreTab::Categories,
            following_tab: super::super::FollowingTab::Summary,
            following_live_expanded: false,
            followed_live: Vec::new(),
            followed_live_ver: 0,
            followed: Vec::new(),
            followed_ver: 0,
            offline_count_cache: Default::default(),
            avatars: std::collections::HashMap::new(),
            avatars_cache: Default::default(),
            layout: super::super::layout::Layout::compute(
                1280.0,
                760.0,
                super::super::layout::Prefs {
                    sidebar_width: 240.0,
                    sidebar_collapsed: false,
                    chat_wanted: true,
                    chat_width: 340.0,
                    theater: false,
                },
            ),
            followed_polled: None,
            followed_channels_polled: None,
            alert_state: crate::alerts::AlertState::new(),
            followed_error: None,
            top_games: super::super::Loadable::Idle,
            categories: Default::default(),
            home: Default::default(),
            following_extra: Default::default(),
            streams: std::collections::HashMap::new(),
            streams_cache: Default::default(),
            search: (String::new(), super::super::Loadable::Idle),
            channel_pages: std::collections::HashMap::new(),
            channel_pages_cache: Default::default(),
            about: std::collections::HashMap::new(),
            about_cache: Default::default(),
            stream_info: std::collections::HashMap::new(),
            stream_info_polled: None,
            broadcaster_types: std::collections::HashMap::new(),
            channel_users_retry_at: None,
            login_state: super::super::LoginState::Idle,
            login_attempt: 0,
            client_id_input: String::new(),
            chats: std::collections::HashMap::new(),
            global_emotes: crate::emotes::EmoteMap::new(),
            global_emotes_ver: 0,
            recent_emotes_ver: 0,
            hidden_words_cache: Default::default(),
            combined_chat_cache: Default::default(),
            global_badges: super::super::BadgeMap::new(),
            channel_badges: std::collections::HashMap::new(),
            channel_badges_cache: Default::default(),
            tiles: Vec::new(),
            focused: 0,
            next_tile_id: 1,
            swaps: Default::default(),
            next_swap_id: 1,
            fullscreen: false,
            pip: None,
            power: Default::default(),
            last_reminder_check: None,
            desktop_ready: false,
            tray: None,
            media: None,
            hidden: false,
            system_animations: false,
            quitting: false,
            pending_show: false,
            pending_quit: false,
            pending_media: Vec::new(),
            pending_click: None,
            solo: None,
            parked: Default::default(),
            last_dblclick: None,
            last_click: None,
            roles: Default::default(),
            direct_cache: Default::default(),
            chat_window: false,
            chat_window_framed: false,
            open_input: String::new(),
            search_suggest: Default::default(),
            search_input: String::new(),
            notices: std::collections::VecDeque::new(),
            share_copied_at: None,
            pending_channel: None,
            pending_channel_since: None,
            mini_rect: None,
            sidebar_gen: 0,
            sidebar_drag_from: None,
            updates: Default::default(),
            install: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::LineKind;

    fn line(login: &str, text: &str, mention: bool) -> ChatLine {
        let mut l = super::super::chat_store::make_system_line("canal", "");
        l.login = login.to_string();
        l.text = text.to_string();
        l.kind = LineKind::Normal;
        l.system_text = None;
        l.mention = mention;
        l
    }

    fn default_filter() -> LineFilter<'static> {
        LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: false,
            bots: &[],
            hidden_words: &[],
            ignored: &[],
        }
    }

    /// Rectángulo final del banner tras dos fotogramas por cada contador de `counts` (como en
    /// la app: se pausa con 0 nuevos y el contador sube después).
    fn banner_rect(list: egui::Rect, counts: &[usize]) -> egui::Rect {
        let ctx = egui::Context::default();
        let mut rect = egui::Rect::NOTHING;
        let frames = counts.iter().flat_map(|&n| [n, n]);
        for (frame, new_count) in frames.enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(2400.0, 900.0),
                )),
                time: Some(frame as f64 / 60.0),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                rect = draw_paused_banner(ui.ctx(), list, "canal", new_count).rect;
            });
            out.textures_delta.clear();
        }
        rect
    }

    #[test]
    fn paused_banner_is_one_centered_line_when_it_fits_and_stays_inside_the_list() {
        let wide = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(2000.0, 600.0));
        let one_line = banner_rect(wide, &[150]);

        // Una lista con sitio de sobra para «99+ nuevos» (antes el texto se partía en tres
        // líneas porque el área sólo tenía de ancho lo que va del centro al borde derecho).
        let list_w = one_line.width() + 2.0 * PAUSED_BANNER_SIDE_MARGIN + 20.0;
        let list = egui::Rect::from_min_size(egui::pos2(940.0, 90.0), egui::vec2(list_w, 600.0));
        let r = banner_rect(list, &[0, 1, 37, 150]);
        assert!(
            (r.height() - one_line.height()).abs() < 0.5,
            "cabe y no debe partirse: alto {} frente a {}",
            r.height(),
            one_line.height()
        );
        assert!(
            (r.center().x - list.center().x).abs() <= 1.0,
            "centrado: {r:?}"
        );
        assert!((list.bottom() - PAUSED_BANNER_BOTTOM_MARGIN - r.bottom()).abs() <= 1.0);

        // En una lista estrecha se parte, pero no se sale de ella.
        let narrow_w = one_line.width() * 0.6;
        let narrow =
            egui::Rect::from_min_size(egui::pos2(940.0, 90.0), egui::vec2(narrow_w, 600.0));
        let r = banner_rect(narrow, &[0, 150]);
        assert!(r.height() > one_line.height());
        assert!(
            r.left() >= narrow.left() - 0.5 && r.right() <= narrow.right() + 0.5,
            "{r:?}"
        );
    }

    #[test]
    fn paused_button_label_formats_zero_singular_plural_and_cap() {
        assert_eq!(paused_button_label(0), "⏸ Chat en pausa · ir al final");
        assert_eq!(
            paused_button_label(1),
            "⏸ Chat en pausa · 1 nuevo · ir al final"
        );
        assert_eq!(
            paused_button_label(37),
            "⏸ Chat en pausa · 37 nuevos · ir al final"
        );
        assert_eq!(
            paused_button_label(99),
            "⏸ Chat en pausa · 99 nuevos · ir al final"
        );
        assert_eq!(
            paused_button_label(100),
            "⏸ Chat en pausa · 99+ nuevos · ir al final"
        );
        assert_eq!(
            paused_button_label(5_000),
            "⏸ Chat en pausa · 99+ nuevos · ir al final"
        );
    }

    #[test]
    fn paused_view_counts_visible_new_messages_single_and_combined() {
        let mut chat_a = ChannelChat::new("canal_a", 1.0);
        let mut chat_b = ChannelChat::new("canal_b", 1.0);
        chat_a.set_paused(true);
        chat_b.set_paused(true);

        let mut l0 = line("ana", "inicial a", false);
        l0.id = "a-0".into();
        chat_a.push_chat_line(l0);
        let mut l1 = line("luis", "inicial b", false);
        l1.id = "b-0".into();
        chat_b.push_chat_line(l1);

        let bots = vec!["nightbot".to_string()];
        let filter = LineFilter {
            me: "yo",
            only_mentions: false,
            hide_bots: true,
            bots: &bots,
            hidden_words: &[],
            ignored: &[],
        };

        let others = [chat_b];
        let chats = ChatSet {
            primary: &chat_a,
            others: &others,
        };
        let rows = vec![chat_a.lines[0].clone(), others[0].lines[0].clone()];
        let mut pv = PausedView::capture(true, chats, rows);
        assert_eq!(pv.new_count, 0);

        let mut others = others;
        // Llegan 2 mensajes visibles (uno en cada canal) y 1 de bot filtrado.
        chat_a.push_chat_line(line("eva", "nuevo en a", false));
        chat_a.push_chat_line(line("nightbot", "comando de bot", false));
        others[0].push_chat_line(line("pepe", "nuevo en b", false));

        pv.sync_incoming(
            ChatSet {
                primary: &chat_a,
                others: &others,
            },
            &filter,
        );
        assert_eq!(
            pv.new_count, 2,
            "debe contar visibles de ambos canales y omitir bots"
        );

        // Volver a sincronizar sin mensajes nuevos no duplica la cuenta.
        pv.sync_incoming(
            ChatSet {
                primary: &chat_a,
                others: &others,
            },
            &filter,
        );
        assert_eq!(pv.new_count, 2);
    }

    #[test]
    fn paused_view_keeps_frozen_rows_independent_of_buffer_eviction() {
        let mut chat = ChannelChat::new("canal", 1.0);
        chat.set_paused(true);
        for n in 0..5 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        let chats = ChatSet {
            primary: &chat,
            others: &[],
        };
        let rows: Vec<ChatLine> = chat.lines.iter().cloned().collect();
        let pv = PausedView::capture(false, chats, rows);
        assert_eq!(pv.rows().len(), 5);

        // Expulsar todas las líneas originales del búfer no altera la instantánea congelada.
        for n in 5..(super::super::chat_store::PAUSED_MAX_CHAT_LINES + 500) {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        assert!(chat.dropped_lines >= 500);
        let texts: Vec<&str> = pv.rows().iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["m-0", "m-1", "m-2", "m-3", "m-4"]);
    }

    #[test]
    fn paused_chat_keeps_read_message_stationary_after_5000_new_messages() {
        let ctx = egui::Context::default();
        let mut chat = ChannelChat::new("rapido", 1.0);
        let mut cache = CombinedLinesCache::default();
        let filter = default_filter();
        for n in 0..260 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }

        let run_frame = |chat: &mut ChannelChat,
                         cache: &mut CombinedLinesCache,
                         time: f64,
                         events: Vec<egui::Event>|
         -> (Option<(egui::Rect, usize)>, Option<f32>, Option<String>) {
            let mut paused = None;
            let mut target_y = None;
            let mut banner_text = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    paused = chat_scroll_view(
                        ui,
                        ChatSetMut {
                            primary: chat,
                            others: &mut [],
                        },
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, lines| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &l in lines {
                                let resp = ui.label(&l.text);
                                if l.text == "m-220" {
                                    target_y = Some(resp.rect.top());
                                }
                            }
                        },
                    );
                    if let Some((r, new_count)) = paused {
                        let btn = draw_paused_banner(ui.ctx(), r, &chat.login, new_count);
                        banner_text = Some(paused_button_label(new_count));
                        if btn.clicked() {
                            chat.jump_bottom = true;
                            ui.ctx().request_repaint();
                        }
                    }
                });
            });
            out.textures_delta.clear();
            (paused, target_y, banner_text)
        };

        for i in 0..4 {
            run_frame(&mut chat, &mut cache, i as f64 * 0.05, vec![]);
        }
        let center = egui::pos2(150.0, 100.0);
        run_frame(
            &mut chat,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        run_frame(
            &mut chat,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 600.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let mut paused0 = None;
        let mut y0 = None;
        for step in 1..=12 {
            let (p, y, _) = run_frame(&mut chat, &mut cache, 0.30 + step as f64 * 0.05, vec![]);
            paused0 = p;
            y0 = y;
        }
        assert!(paused0.is_some(), "debe entrar en pausa tras subir");
        let y0 = y0.expect("m-220 debe seguir dibujado");

        // Llegan 5.000 mensajes nuevos: toda la instantánea original sale del búfer acotado,
        // pero PausedView guarda su copia propia y m-220 ni desaparece ni se mueve.
        for n in 260..5260 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        assert_eq!(
            chat.lines.len(),
            super::super::chat_store::PAUSED_MAX_CHAT_LINES
        );
        let (paused1, y1, banner_text) = run_frame(&mut chat, &mut cache, 1.00, vec![]);
        let (_, new_count) = paused1.expect("debe seguir en pausa tras 5000 mensajes");
        assert!(new_count >= super::super::chat_store::PAUSED_MAX_CHAT_LINES);
        assert_eq!(
            banner_text.as_deref(),
            Some("⏸ Chat en pausa · 99+ nuevos · ir al final")
        );
        let y1 = y1.expect("m-220 no debe desaparecer tras 5000 mensajes nuevos");
        assert!(
            (y1 - y0).abs() <= 0.5,
            "m-220 se movió de {y0} a {y1} tras 5000 mensajes nuevos"
        );
    }

    #[test]
    fn clicking_jump_bottom_button_resumes_at_latest_message_and_trims_buffer() {
        let ctx = egui::Context::default();
        let mut chat = ChannelChat::new("canal", 1.0);
        let mut cache = CombinedLinesCache::default();
        let filter = default_filter();
        for n in 0..200 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }

        #[derive(Default)]
        struct FrameInfo {
            paused_rect: Option<egui::Rect>,
            new_count: usize,
            btn_rect: Option<egui::Rect>,
            clicked: bool,
            last_rendered: Option<String>,
            scroll_offset: f32,
        }

        let step = |chat: &mut ChannelChat,
                    cache: &mut CombinedLinesCache,
                    time: f64,
                    events: Vec<egui::Event>|
         -> FrameInfo {
            let mut info = FrameInfo::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(420.0, 320.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    let paused = chat_scroll_view(
                        ui,
                        ChatSetMut {
                            primary: chat,
                            others: &mut [],
                        },
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, lines| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &l in lines {
                                ui.label(&l.text);
                                info.last_rendered = Some(l.text.clone());
                            }
                        },
                    );
                    let id = ui.make_persistent_id(egui::IdSalt::new((
                        "chat_scroll",
                        chat.login.as_str(),
                        false,
                    )));
                    if let Some(st) = egui::scroll_area::State::load(ui.ctx(), id) {
                        info.scroll_offset = st.clamped_offset().y;
                    }
                    if let Some((r, new_count)) = paused {
                        info.paused_rect = Some(r);
                        info.new_count = new_count;
                        let btn = draw_paused_banner(ui.ctx(), r, &chat.login, new_count);
                        info.btn_rect = Some(btn.rect);
                        if btn.clicked() {
                            info.clicked = true;
                            chat.jump_bottom = true;
                            ui.ctx().request_repaint();
                        }
                    }
                });
            });
            out.textures_delta.clear();
            info
        };

        for i in 0..4 {
            step(&mut chat, &mut cache, i as f64 * 0.05, vec![]);
        }
        let center = egui::pos2(150.0, 100.0);
        step(
            &mut chat,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 500.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let mut s = FrameInfo::default();
        for i in 1..=10 {
            s = step(&mut chat, &mut cache, 0.30 + i as f64 * 0.05, vec![]);
        }
        assert!(s.paused_rect.is_some(), "debe estar pausado tras subir");

        for n in 200..1800 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        assert_eq!(chat.lines.len(), 1800);
        step(&mut chat, &mut cache, 0.90, vec![]);
        s = step(&mut chat, &mut cache, 0.95, vec![]);
        assert_eq!(s.new_count, 1600);
        let paused_rect = s.paused_rect.expect("zona pausada");
        let btn_rect = s.btn_rect.expect("rect del botón");
        assert!(
            btn_rect.bottom() <= paused_rect.bottom() + 0.5,
            "el botón ({btn_rect:?}) no debe salirse por debajo de la lista ({paused_rect:?})"
        );

        let click_pos = btn_rect.center();
        step(
            &mut chat,
            &mut cache,
            1.00,
            vec![egui::Event::PointerMoved(click_pos)],
        );
        step(
            &mut chat,
            &mut cache,
            1.05,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let release = step(
            &mut chat,
            &mut cache,
            1.10,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(release.clicked, "el clic en «ir al final» debe registrarse");

        for k in 0..4 {
            s = step(&mut chat, &mut cache, 1.15 + k as f64 * 0.05, vec![]);
        }
        assert!(
            s.paused_rect.is_none(),
            "tras pulsar «ir al final» no debe seguir en pausa"
        );
        assert!(!chat.paused);
        assert_eq!(
            chat.lines.len(),
            super::super::chat_store::MAX_CHAT_LINES,
            "al reanudar debe recortar al tope normal MAX_CHAT_LINES"
        );
        assert_eq!(s.last_rendered.as_deref(), Some("m-1799"));
        assert!(
            s.scroll_offset > 100.0,
            "debe estar al final, no arriba en 0.0 (offset={})",
            s.scroll_offset
        );

        for n in 1800..1810 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        for k in 0..3 {
            s = step(&mut chat, &mut cache, 1.40 + k as f64 * 0.05, vec![]);
        }
        assert!(
            s.paused_rect.is_none(),
            "stick_to_bottom debe seguir activo tras reanudar"
        );
        assert_eq!(s.last_rendered.as_deref(), Some("m-1809"));
    }

    #[test]
    fn scrolling_manually_to_bottom_resumes_synchronizes_and_trims_buffer() {
        let ctx = egui::Context::default();
        let mut chat = ChannelChat::new("canal", 1.0);
        let mut cache = CombinedLinesCache::default();
        let filter = default_filter();
        for n in 0..200 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }

        let step = |chat: &mut ChannelChat,
                    cache: &mut CombinedLinesCache,
                    time: f64,
                    events: Vec<egui::Event>|
         -> (Option<(egui::Rect, usize)>, Option<String>) {
            let mut paused = None;
            let mut last_rendered = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    paused = chat_scroll_view(
                        ui,
                        ChatSetMut {
                            primary: chat,
                            others: &mut [],
                        },
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, lines| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &l in lines {
                                ui.label(&l.text);
                                last_rendered = Some(l.text.clone());
                            }
                        },
                    );
                });
            });
            out.textures_delta.clear();
            (paused, last_rendered)
        };

        for i in 0..4 {
            step(&mut chat, &mut cache, i as f64 * 0.05, vec![]);
        }
        let center = egui::pos2(150.0, 100.0);
        step(
            &mut chat,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 400.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(&mut chat, &mut cache, 0.30 + i as f64 * 0.05, vec![]);
        }

        for n in 200..1800 {
            chat.push_chat_line(line(
                "ana",
                &format!("m-{n} texto largo acumulado mientras el chat estaba pausado en directo"),
                false,
            ));
        }
        assert_eq!(chat.lines.len(), 1800);
        let (paused, _) = step(&mut chat, &mut cache, 0.90, vec![]);
        assert_eq!(paused.map(|(_, c)| c), Some(1600));

        step(
            &mut chat,
            &mut cache,
            0.95,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -600.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let mut paused_after = None;
        let mut last = None;
        for i in 1..=12 {
            let (p, l) = step(&mut chat, &mut cache, 0.95 + i as f64 * 0.05, vec![]);
            paused_after = p;
            last = l;
        }
        assert!(
            paused_after.is_none(),
            "bajar a mano hasta el final debe reanudar sin quedarse atascado en pausa"
        );
        assert!(!chat.paused);
        assert_eq!(chat.lines.len(), super::super::chat_store::MAX_CHAT_LINES);
        assert!(
            last.as_deref().is_some_and(|t| t.starts_with("m-1799")),
            "debe mostrar el último mensaje acumulado, obtuvo {last:?}"
        );

        for n in 1800..1810 {
            chat.push_chat_line(line("ana", &format!("m-{n}"), false));
        }
        for i in 0..3 {
            let (p, l) = step(&mut chat, &mut cache, 1.65 + i as f64 * 0.05, vec![]);
            paused_after = p;
            last = l;
        }
        assert!(
            paused_after.is_none(),
            "stick_to_bottom debe reactivarse al bajar a mano"
        );
        assert_eq!(last.as_deref(), Some("m-1809"));
    }

    #[test]
    fn clicking_jump_bottom_in_combined_chat_resumes_and_trims_all_channels() {
        let ctx = egui::Context::default();
        let mut chat_a = ChannelChat::new("canal_a", 1.0);
        let mut others = vec![ChannelChat::new("canal_b", 1.0)];
        let mut cache = CombinedLinesCache::default();
        let filter = default_filter();
        let base = chrono::Local::now();
        for n in 0..100 {
            let mut la = line("ana", &format!("a-{n}"), false);
            la.time = base + chrono::Duration::milliseconds((n * 2) as i64);
            chat_a.push_chat_line(la);
            let mut lb = line("luis", &format!("b-{n}"), false);
            lb.time = base + chrono::Duration::milliseconds((n * 2 + 1) as i64);
            others[0].push_chat_line(lb);
        }

        let step = |chat: &mut ChannelChat,
                    others: &mut [ChannelChat],
                    cache: &mut CombinedLinesCache,
                    time: f64,
                    events: Vec<egui::Event>|
         -> (Option<(egui::Rect, usize)>, Option<egui::Rect>, bool) {
            let mut paused = None;
            let mut btn_rect = None;
            let mut clicked = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(420.0, 320.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let jump = std::mem::take(&mut chat.jump_bottom);
                    paused = chat_scroll_view(
                        ui,
                        ChatSetMut {
                            primary: chat,
                            others,
                        },
                        cache,
                        &filter,
                        200.0,
                        jump,
                        |ui, lines| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for &l in lines {
                                ui.label(&l.text);
                            }
                        },
                    );
                    if let Some((r, new_count)) = paused {
                        let btn = draw_paused_banner(ui.ctx(), r, &chat.login, new_count);
                        btn_rect = Some(btn.rect);
                        if btn.clicked() {
                            clicked = true;
                            chat.jump_bottom = true;
                            ui.ctx().request_repaint();
                        }
                    }
                });
            });
            out.textures_delta.clear();
            (paused, btn_rect, clicked)
        };

        for i in 0..4 {
            step(
                &mut chat_a,
                &mut others,
                &mut cache,
                i as f64 * 0.05,
                vec![],
            );
        }
        let center = egui::pos2(150.0, 100.0);
        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            0.25,
            vec![egui::Event::PointerMoved(center)],
        );
        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            0.30,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 500.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for i in 1..=10 {
            step(
                &mut chat_a,
                &mut others,
                &mut cache,
                0.30 + i as f64 * 0.05,
                vec![],
            );
        }
        assert!(chat_a.paused && others[0].paused);

        for n in 100..1700 {
            let mut la = line("ana", &format!("a-{n}"), false);
            la.time = base + chrono::Duration::milliseconds((n * 2) as i64);
            chat_a.push_chat_line(la);
            let mut lb = line("luis", &format!("b-{n}"), false);
            lb.time = base + chrono::Duration::milliseconds((n * 2 + 1) as i64);
            others[0].push_chat_line(lb);
        }
        assert_eq!(chat_a.lines.len(), 1700);
        assert_eq!(others[0].lines.len(), 1700);
        let (_, btn_rect, _) = step(&mut chat_a, &mut others, &mut cache, 0.90, vec![]);
        let (paused, btn_rect2, _) = step(&mut chat_a, &mut others, &mut cache, 0.95, vec![]);
        assert_eq!(paused.map(|(_, c)| c), Some(3200));
        let click_pos = btn_rect2.or(btn_rect).expect("rect del botón").center();

        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            1.00,
            vec![egui::Event::PointerMoved(click_pos)],
        );
        step(
            &mut chat_a,
            &mut others,
            &mut cache,
            1.05,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let (_, _, clicked) = step(
            &mut chat_a,
            &mut others,
            &mut cache,
            1.10,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(clicked);

        let mut last_paused = None;
        for k in 0..4 {
            let (p, _, _) = step(
                &mut chat_a,
                &mut others,
                &mut cache,
                1.15 + k as f64 * 0.05,
                vec![],
            );
            last_paused = p;
        }
        assert!(last_paused.is_none());
        assert!(!chat_a.paused && !others[0].paused);
        assert_eq!(chat_a.lines.len(), super::super::chat_store::MAX_CHAT_LINES);
        assert_eq!(
            others[0].lines.len(),
            super::super::chat_store::MAX_CHAT_LINES
        );
    }

    #[test]
    fn context_switches_moments_user_card_focus_and_end_combined_exit_pause() {
        let ctx = egui::Context::default();
        let mut app = test_support::test_app();
        let mut chat_a = ChannelChat::new("canal_a", 1.0);
        let mut chat_b = ChannelChat::new("canal_b", 1.0);
        chat_a.set_paused(true);
        chat_b.set_paused(true);
        for n in 0..2_000 {
            chat_a.push_chat_line(line("ana", &format!("a-{n}"), false));
            chat_b.push_chat_line(line("luis", &format!("b-{n}"), false));
        }
        chat_a.pause_view = Some(PausedView::capture(
            true,
            ChatSet {
                primary: &chat_a,
                others: std::slice::from_ref(&chat_b),
            },
            vec![chat_a.lines[0].clone()],
        ));
        app.chats.insert("canal_a".into(), chat_a);
        app.chats.insert("canal_b".into(), chat_b);

        // 1. Pestaña Momentos: salen de pausa ambos canales y recortan a MAX_CHAT_LINES.
        app.cfg.moments_tab = true;
        app.chats.get_mut("canal_a").expect("a").tab = super::super::ChatTab::Moments;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_focused_chat(ui, "canal_a");
        });
        out.textures_delta.clear();
        assert!(!app.chats["canal_a"].paused);
        assert!(!app.chats["canal_b"].paused);
        assert!(app.chats["canal_a"].pause_view.is_none());
        assert_eq!(
            app.chats["canal_a"].lines.len(),
            super::super::chat_store::MAX_CHAT_LINES
        );
        assert_eq!(
            app.chats["canal_b"].lines.len(),
            super::super::chat_store::MAX_CHAT_LINES
        );

        // 2. Ficha de usuario: vuelve a pausarse y al abrir user_card sale de pausa.
        {
            let ca = app.chats.get_mut("canal_a").expect("a");
            ca.tab = super::super::ChatTab::Chat;
            ca.set_paused(true);
            ca.pause_view = Some(PausedView::capture(
                false,
                ChatSet {
                    primary: ca,
                    others: &[],
                },
                vec![ca.lines[0].clone()],
            ));
            ca.user_card = Some(super::super::UserCard {
                login: "ana".into(),
                user_id: "1".into(),
                display: "Ana".into(),
                channel: "canal_a".into(),
                color: None,
                badges: Vec::new(),
                info: None,
            });
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_focused_chat(ui, "canal_a");
        });
        out.textures_delta.clear();
        assert!(!app.chats["canal_a"].paused);
        assert!(app.chats["canal_a"].pause_view.is_none());

        // 3. Cambio de foco y fin del chat combinado (`clear_pause(chat, [])`):
        //    al dibujar `canal_b` en modo individual, `canal_a` que quedó atrás sale de pausa.
        {
            let ca = app.chats.get_mut("canal_a").expect("a");
            ca.user_card = None;
            ca.set_paused(true);
            ca.pause_view = Some(PausedView::capture(
                true,
                ChatSet {
                    primary: ca,
                    others: &[],
                },
                vec![ca.lines[0].clone()],
            ));
            for n in 2_000..2_500 {
                ca.push_chat_line(line("ana", &format!("a-{n}"), false));
            }
            assert_eq!(ca.lines.len(), 2_000);
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.draw_focused_chat(ui, "canal_b");
        });
        out.textures_delta.clear();
        assert!(!app.chats["canal_a"].paused);
        assert!(app.chats["canal_a"].pause_view.is_none());
        assert_eq!(
            app.chats["canal_a"].lines.len(),
            super::super::chat_store::MAX_CHAT_LINES
        );

        // 4. Fin del chat combinado en el mismo canal: `prepare_chat_scroll` con `others = []`
        //    limpia `pv.combined == true` y `get_or_build` no procesa 3000 líneas de canales previos.
        let mut cache = CombinedLinesCache::default();
        let filter = default_filter();
        let cb = app.chats.get_mut("canal_b").expect("b");
        cb.set_paused(true);
        cb.pause_view = Some(PausedView::capture(
            true,
            ChatSet {
                primary: cb,
                others: &[],
            },
            vec![cb.lines[0].clone()],
        ));
        let plan = prepare_chat_scroll(
            ChatSetMut {
                primary: cb,
                others: &mut [],
            },
            &mut cache,
            &filter,
            false,
        );
        assert!(matches!(plan, ChatScrollPlan::Live { .. }));
        assert!(!cb.paused);
        assert!(cb.pause_view.is_none());
        assert_eq!(cb.lines.len(), super::super::chat_store::MAX_CHAT_LINES);
        let entries = cache.get_or_build(
            &filter,
            ChatSet {
                primary: &app.chats["canal_a"],
                others: std::slice::from_ref(&app.chats["canal_b"]),
            },
        );
        assert_eq!(
            entries.len(),
            2 * super::super::chat_store::MAX_CHAT_LINES,
            "tras salir de pausa en ambos canales, get_or_build no debe arrastrar 3000 líneas"
        );
    }
}
