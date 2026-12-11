//! Franja de información bajo el vídeo, como la de twitch.tv. A la izquierda, el avatar (con
//! aro rojo y «EN DIRECTO» en directo), el nombre con la insignia de verificado, el título y
//! la categoría con las etiquetas. A la derecha, «Siguiendo» (sólo lectura), «Acerca de»,
//! los espectadores y el tiempo en directo, Compartir y «⋮». En VOD y clips, fecha y
//! duración en lugar de espectadores. Sin peticiones nuevas por fotograma: todo sale de lo
//! que ya está cargado (directos, usuarios por lotes, canales seguidos, página del canal).

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Sense};

use super::controls_overflow::{menu_row, popup};
use super::tile::{MAX_TILES, Source, TileStatus};
use super::{App, Loadable, Page, style, widgets};
use crate::streamlink;

/// Margen interior de la franja: a los lados, y arriba y abajo.
pub(super) const INFO_MARGIN: egui::Vec2 = egui::vec2(12.0, 8.0);
/// Lado del avatar.
const AVATAR: f32 = 56.0;
/// Distancia del borde del avatar al centro del aro rojo en directo.
const AVATAR_RING_GAP: f32 = 1.5;
/// Grosor del aro rojo en directo.
const AVATAR_RING_STROKE: f32 = 2.5;
/// Espacio reservado alrededor del avatar para que el aro (con antialiasing) no se recorte.
const AVATAR_RING_PAD: f32 = 4.0;
/// Alto de cada fila de botones de la derecha.
const ROW_H: f32 = 28.0;
/// Separación entre la columna de la izquierda y la de la derecha.
const COLUMN_GAP: f32 = 16.0;
/// Relleno horizontal de las píldoras de etiquetas.
const PILL_PAD_X: f32 = 8.0;
/// Separación entre etiquetas.
const PILL_GAP: f32 = 6.0;
/// Cada cuánto cambia el tiempo en directo (como mucho un repintado por segundo).
const CLOCK_TICK: Duration = Duration::from_secs(1);
/// Espera antes de volver a pedir los usuarios de un lote que falló.
const CHANNEL_USERS_RETRY: Duration = Duration::from_secs(5 * 60);
/// Tamaño del tiempo en directo y de los espectadores (antes 13 px).
const LIVE_STATS_FONT: f32 = 15.0;
/// Lo que crece la fila de datos al pasar de 13 a 15 px. [`InfoFit`] lo suma a sus umbrales
/// para que «Compartir» y el tiempo no se corten con la franja estrecha.
const LIVE_STATS_GROWTH: f32 = 18.0;
/// Cuánto se confirma en el botón que el enlace se copió («✓ Copiado»).
const SHARE_CONFIRM: Duration = Duration::from_millis(1_500);

/// Qué se está viendo.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Live,
    Vod,
    Clip,
}

impl Kind {
    fn of(source: &Source) -> Self {
        match source {
            Source::Live { .. } => Kind::Live,
            Source::Vod { .. } => Kind::Vod,
            Source::Clip { .. } => Kind::Clip,
        }
    }
}

/// El dato de Helix si lo hay y no está vacío; si no, `fallback` (lo que dio Streamlink).
fn pick(from_info: Option<&String>, fallback: &str) -> String {
    from_info
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

/// Datos de la franja, reunidos antes de dibujar para no tener préstamos de `App`.
struct InfoData {
    login: String,
    name: String,
    avatar: String,
    kind: Kind,
    /// En directo y reproduciéndose: aro rojo y «EN DIRECTO».
    on_air: bool,
    verified: bool,
    following: bool,
    favorite: bool,
    muted: bool,
    title: String,
    category: String,
    game_id: Option<String>,
    tags: Vec<String>,
    viewers: Option<u64>,
    started_at: Option<String>,
    /// Fecha del VOD o del clip («2026-12-01»), si la página del canal está cargada.
    date: Option<String>,
    /// Duración del VOD o del clip en segundos (la de mpv).
    duration: Option<f64>,
    share_url: String,
    can_mosaic: bool,
}

/// Lo que se ha pulsado en la franja; se aplica después de dibujar.
#[derive(Debug, Clone, PartialEq)]
enum InfoAction {
    Channel,
    Category { id: String, name: String },
    CategoryWeb(String),
    Share,
    OpenTwitch,
    Favorite,
    Mosaic,
    Mute,
    About,
}

/// Qué cabe en la franja según su ancho.
#[derive(Debug, Clone, Copy, PartialEq)]
struct InfoFit {
    /// «Compartir», «Acerca de» y «Siguiendo» con texto (si no, sólo el icono).
    labels: bool,
    /// Tiempo en directo, o fecha y duración en VOD y clips.
    clock: bool,
}

impl InfoFit {
    fn for_width(width: f32) -> Self {
        Self {
            labels: width >= 900.0 + LIVE_STATS_GROWTH,
            clock: width >= 560.0 + LIVE_STATS_GROWTH,
        }
    }
}

/// Tiempo en directo como en Twitch: «1:02:03», horas sin ceros a la izquierda.
fn live_clock(secs: i64) -> String {
    let s = secs.max(0);
    format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// Segundos desde `started_at` (RFC 3339) hasta `now`; `None` si la fecha no se entiende.
fn live_secs(started_at: &str, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
    let start = chrono::DateTime::parse_from_rfc3339(started_at).ok()?;
    Some(
        (now - start.with_timezone(&chrono::Utc))
            .num_seconds()
            .max(0),
    )
}

/// Cuántas etiquetas de anchos `widths` caben en `room`; si no caben todas, deja sitio para
/// la píldora «+N» (de ancho `more_w`).
fn tags_that_fit(widths: &[f32], room: f32, more_w: f32) -> usize {
    let total: f32 = widths.iter().map(|w| w + PILL_GAP).sum();
    if total <= room {
        return widths.len();
    }
    let mut used = more_w + PILL_GAP;
    widths
        .iter()
        .take_while(|w| {
            used += *w + PILL_GAP;
            used <= room
        })
        .count()
}

/// Texto de la píldora de las etiquetas que no caben («+3»); nada si caben todas.
fn more_tags_label(hidden: usize) -> Option<String> {
    (hidden > 0).then(|| format!("+{hidden}"))
}

/// Enlace de Twitch para una categoría sin página en la app (sin identificador).
fn category_web_url(name: &str) -> String {
    reqwest::Url::parse_with_params("https://www.twitch.tv/search", &[("term", name)])
        .map(String::from)
        .unwrap_or_else(|_| "https://www.twitch.tv/directory".into())
}

impl App {
    /// Franja del recuadro `idx` (en el mosaico, el que tiene el foco). `about_fits`: hay alto
    /// para desplegar «Acerca de» bajo el vídeo; si no, ese botón lleva a la página del canal.
    pub(super) fn draw_info(&mut self, ui: &mut egui::Ui, idx: usize, about_fits: bool) {
        let Some(d) = self.info_data(idx) else { return };
        let rect = ui.max_rect();
        let fit = InfoFit::for_width(rect.width() - self.show_chat_button_width());
        let mut action = None;
        let right_edge = self.draw_info_right(ui, rect, &d, fit, about_fits, &mut action);
        let left = egui::Rect::from_min_max(
            rect.min,
            egui::pos2((right_edge - COLUMN_GAP).max(rect.left()), rect.bottom()),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(left)
                .layout(egui::Layout::left_to_right(egui::Align::Min)),
        );
        child.set_clip_rect(left.intersect(ui.clip_rect()));
        draw_info_left(&mut child, &mut self.images, &d, &mut action);
        if d.started_at.is_some() && fit.clock {
            self.schedule_clock_tick(ui.ctx());
        }
        if let Some(a) = action {
            self.apply_info_action(a, &d, about_fits, ui.ctx());
        }
    }

    /// El tiempo en directo avanza con los repintados normales del reproductor; esto sólo
    /// pide uno al segundo como mucho, y nunca con la ventana minimizada u oculta.
    fn schedule_clock_tick(&self, ctx: &egui::Context) {
        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        if !self.hidden && !minimized {
            ctx.request_repaint_after(CLOCK_TICK);
        }
    }

    fn info_data(&self, idx: usize) -> Option<InfoData> {
        let t = self.tiles.get(idx)?;
        let source = t.source.as_ref()?;
        let login = source.login().to_lowercase();
        let kind = Kind::of(source);
        // Los datos del directo actual no describen un VOD ni un clip del mismo canal.
        let info = self.stream_info.get(&login).filter(|_| kind == Kind::Live);
        let title = match source {
            Source::Vod { title, .. } | Source::Clip { title, .. } => title.clone(),
            Source::Live { .. } => pick(info.map(|s| &s.title), &t.meta.title),
        };
        let author = if t.meta.author.is_empty() {
            &login
        } else {
            &t.meta.author
        };
        Some(InfoData {
            name: pick(info.map(|s| &s.user_name), author),
            avatar: self.avatars.get(&login).cloned().unwrap_or_default(),
            on_air: kind == Kind::Live && t.status == TileStatus::Playing,
            verified: self
                .broadcaster_types
                .get(&login)
                .is_some_and(|b| b == "partner"),
            following: self.follows(&login),
            favorite: self.is_favorite(&login),
            muted: self.cfg.muted_channels.contains(&login),
            title,
            category: pick(info.map(|s| &s.game_name), &t.meta.category),
            game_id: info.map(|s| s.game_id.clone()).filter(|g| !g.is_empty()),
            tags: info.map(|s| s.tags.clone()).unwrap_or_default(),
            viewers: info.map(|s| s.viewer_count),
            started_at: info.map(|s| s.started_at.clone()).filter(|s| !s.is_empty()),
            date: self.recording_date(&login, source),
            duration: (kind != Kind::Live).then(|| t.props().duration).flatten(),
            share_url: share_url(source),
            can_mosaic: self.tiles.len() < MAX_TILES,
            kind,
            login,
        })
    }

    /// El usuario sigue a `login` (según la lista de seguidos que ya se carga).
    fn follows(&self, login: &str) -> bool {
        self.followed
            .iter()
            .any(|c| c.broadcaster_login.eq_ignore_ascii_case(login))
    }

    /// Fecha del VOD o del clip según la página del canal, si está cargada.
    fn recording_date(&self, login: &str, source: &Source) -> Option<String> {
        let Some(Loadable::Ready(page)) = self.channel_pages.get(login) else {
            return None;
        };
        let created = match source {
            Source::Vod { id, .. } => page
                .videos
                .iter()
                .find(|v| &v.id == id)?
                .created_at
                .as_str(),
            Source::Clip { url, .. } => page
                .clips
                .iter()
                .find(|c| &c.url == url)?
                .created_at
                .as_str(),
            Source::Live { .. } => return None,
        };
        created.get(..10).map(str::to_string)
    }

    /// Pide por lotes los usuarios de los canales abiertos de los que aún no se sabe el tipo
    /// (insignia de verificado; de paso llega el avatar). Un marcador vacío evita repetir la
    /// petición mientras llega la respuesta. Tras un lote fallido espera
    /// [`CHANNEL_USERS_RETRY`] antes de volver a pedir.
    pub(super) fn request_channel_users(&mut self) {
        if self
            .channel_users_retry_at
            .is_some_and(|at| Instant::now() < at)
        {
            return;
        }
        let mut logins: Vec<String> = self
            .tiles
            .iter()
            .filter_map(|t| t.source.as_ref().map(|s| s.login().to_lowercase()))
            .filter(|l| !l.is_empty() && !self.broadcaster_types.contains_key(l))
            .collect();
        logins.sort();
        logins.dedup();
        if logins.is_empty() {
            return;
        }
        for l in &logins {
            self.broadcaster_types.insert(l.clone(), String::new());
        }
        let (b, h) = (self.bridge.clone(), self.helix.clone());
        self.bridge.spawn(async move {
            match h.users_by_login(&logins).await {
                Ok(users) => b.send(super::Event::Users(users)),
                Err(e) => {
                    log::warn!("tipo de canal: {e:#}");
                    b.send(super::Event::ChannelUsersFailed(logins));
                }
            }
        });
    }

    /// El lote de `logins` falló: quita sus marcadores (solo los que siguen vacíos; si el tipo
    /// llegó por otra vía se respeta) para volver a pedirlos pasada la espera.
    pub(super) fn handle_channel_users_failed(&mut self, logins: Vec<String>) {
        for l in &logins {
            if self.broadcaster_types.get(l).is_some_and(String::is_empty) {
                self.broadcaster_types.remove(l);
            }
        }
        self.channel_users_retry_at = Some(Instant::now() + CHANNEL_USERS_RETRY);
        // Un solo repintado diferido para que el reintento llegue aunque la ventana esté quieta.
        self.bridge.ctx.request_repaint_after(CHANNEL_USERS_RETRY);
    }

    /// Columna derecha, de derecha a izquierda. Devuelve dónde empieza (su borde izquierdo).
    fn draw_info_right(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        d: &InfoData,
        fit: InfoFit,
        about_fits: bool,
        action: &mut Option<InfoAction>,
    ) -> f32 {
        let share_copied = self
            .share_copied_at
            .is_some_and(|at| at.elapsed() < SHARE_CONFIRM);
        let mut col = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Max)),
        );
        col.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        let about_open = self.cfg.about_open && about_fits;
        // Cada fila en su propio recuadro de `ROW_H`: con `with_layout` los botones se
        // centraban en todo el alto que quedaba y la fila de abajo se salía de la franja.
        let row = egui::Layout::right_to_left(egui::Align::Center);
        let row_size = egui::vec2(rect.width(), ROW_H);
        let top = col.allocate_ui_with_layout(row_size, row, |ui| {
            ui.set_height(ROW_H);
            self.show_chat_button(ui);
            top_row(ui, d, fit, about_open, about_fits, action);
        });
        let bottom = col.allocate_ui_with_layout(row_size, row, |ui| {
            ui.set_height(ROW_H);
            bottom_row(ui, d, fit, share_copied, action);
        });
        top.response.rect.left().min(bottom.response.rect.left())
    }

    fn apply_info_action(
        &mut self,
        action: InfoAction,
        d: &InfoData,
        about_fits: bool,
        ctx: &egui::Context,
    ) {
        match action {
            InfoAction::Channel => self.navigate(Page::Channel(d.login.clone())),
            InfoAction::Category { id, name } => self.navigate(Page::Category { id, name }),
            InfoAction::CategoryWeb(name) => {
                let _ = open::that(category_web_url(&name));
            }
            InfoAction::Share => {
                if super::clipboard::copy_text(ctx, &d.share_url) {
                    // Confirmación en el propio botón: no depende del aviso flotante, que
                    // puede quedar tapado por el vídeo.
                    self.share_copied_at = Some(Instant::now());
                    ctx.request_repaint_after(SHARE_CONFIRM);
                } else {
                    self.notice("No se pudo copiar el enlace");
                }
            }
            InfoAction::OpenTwitch => {
                let _ = open::that(streamlink::channel_url(&d.login));
            }
            InfoAction::Favorite => self.toggle_favorite(&d.login),
            InfoAction::Mosaic => {
                self.navigate(Page::Following);
                self.notice(
                    "Elige otro directo: clic derecho en una tarjeta para añadirlo al mosaico.",
                );
            }
            InfoAction::Mute => {
                self.apply_side_action(super::rail::SideAction::ToggleMute(d.login.clone()))
            }
            InfoAction::About if about_fits => self.toggle_about(),
            InfoAction::About => self.navigate(Page::Channel(d.login.clone())),
        }
    }
}

/// Enlace que copia Compartir: el canal en directo; el vídeo o el clip si es eso lo que se ve.
fn share_url(source: &Source) -> String {
    match source {
        Source::Live { login } => streamlink::channel_url(login),
        Source::Vod { id, .. } => streamlink::vod_url(id),
        Source::Clip { url, .. } => url.clone(),
    }
}

/// Fila de arriba a la derecha: «Acerca de» y «Siguiendo».
fn top_row(
    ui: &mut egui::Ui,
    d: &InfoData,
    fit: InfoFit,
    about_open: bool,
    about_fits: bool,
    action: &mut Option<InfoAction>,
) {
    let label = if fit.labels { "ℹ Acerca de" } else { "ℹ" };
    let hint = if about_fits {
        "Acerca de: descripción, redes, horario y etiquetas (I)"
    } else {
        "Acerca de (la ventana es baja: se abre la página del canal)"
    };
    if ui
        .add(widgets::ghost_button(label, 13.0).selected(about_open))
        .on_hover_text(hint)
        .clicked()
    {
        *action = Some(InfoAction::About);
    }
    if d.following {
        following_badge(ui, fit.labels);
    }
}

/// «Siguiendo» de sólo lectura: la API ya no deja seguir ni dejar de seguir.
fn following_badge(ui: &mut egui::Ui, label: bool) {
    let text = if label { "♥ Siguiendo" } else { "♥" };
    egui::Frame::new()
        .fill(style::panel_hi())
        .corner_radius(style::R_CONTROL)
        .inner_margin(egui::Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .family(style::bold())
                    .size(13.0)
                    .color(style::accent_soft()),
            );
        })
        .response
        .on_hover_text("Sigues este canal. Para dejar de seguirlo, ábrelo en Twitch (menú ⋮).");
}

/// Fila de abajo a la derecha: «⋮», Compartir y, en directo, tiempo y espectadores (en VOD y
/// clips, duración y fecha).
fn bottom_row(
    ui: &mut egui::Ui,
    d: &InfoData,
    fit: InfoFit,
    share_copied: bool,
    action: &mut Option<InfoAction>,
) {
    if let Some(a) = more_menu(ui, d) {
        *action = Some(a);
    }
    let share = share_label(share_copied, fit.labels);
    if ui
        .add(widgets::ghost_button(share, 13.0))
        .on_hover_text(if share_copied {
            "Enlace copiado"
        } else {
            "Copiar el enlace"
        })
        .clicked()
    {
        *action = Some(InfoAction::Share);
    }
    ui.add_space(4.0);
    if d.kind == Kind::Live {
        live_stats(ui, d, fit);
    } else if fit.clock {
        recording_stats(ui, d);
    }
}

/// Texto de «Compartir»: normal, o la confirmación de que se copió (sólo el icono si la
/// franja es estrecha).
fn share_label(copied: bool, labels: bool) -> &'static str {
    match (copied, labels) {
        (true, true) => "✓ Copiado",
        (true, false) => "✓",
        (false, true) => "🔗\u{FE0E} Compartir",
        (false, false) => "🔗\u{FE0E}",
    }
}

fn live_stats(ui: &mut egui::Ui, d: &InfoData, fit: InfoFit) {
    let clock = d
        .started_at
        .as_deref()
        .and_then(|s| live_secs(s, chrono::Utc::now()));
    if let Some(secs) = clock.filter(|_| fit.clock) {
        ui.label(
            RichText::new(live_clock(secs))
                .size(LIVE_STATS_FONT)
                .color(style::TEXT),
        )
        .on_hover_text("Tiempo en directo");
    }
    if let Some(v) = d.viewers {
        ui.label(
            RichText::new(format!("👤\u{FE0E} {}", crate::helix::compact_number(v)))
                .family(style::bold())
                .size(LIVE_STATS_FONT)
                .color(style::LIVE),
        )
        .on_hover_text(format!("{v} espectadores"));
    }
}

fn recording_stats(ui: &mut egui::Ui, d: &InfoData) {
    if let Some(secs) = d.duration.filter(|s| *s > 0.0) {
        ui.label(widgets::dim(widgets::clock(secs)).size(13.0))
            .on_hover_text("Duración");
    }
    if let Some(date) = &d.date {
        ui.label(widgets::dim(date).size(13.0))
            .on_hover_text("Fecha");
    }
}

/// Botón «⋮» y su menú con las acciones del canal que ya existen en la app.
fn more_menu(ui: &mut egui::Ui, d: &InfoData) -> Option<InfoAction> {
    let id = egui::Id::unique("menu_canal_franja");
    let open = egui::Popup::is_id_open(ui.ctx(), id);
    let anchor = ui
        .add(widgets::ghost_button("⋮", 16.0).selected(open))
        .on_hover_text("Más opciones del canal");
    popup(&anchor, id, |ui| {
        let mut pick = None;
        for (icon, label, on, act) in more_items(d) {
            if menu_row(ui, icon, label, "", on).clicked() {
                pick = Some(act);
                ui.close();
            }
        }
        pick
    })
    .flatten()
}

/// Filas del menú «⋮»: icono, texto, si está activo y la acción.
fn more_items(d: &InfoData) -> Vec<(&'static str, &'static str, bool, InfoAction)> {
    let mut items = vec![("↗", "Abrir en Twitch", false, InfoAction::OpenTwitch)];
    let fav = if d.favorite {
        ("★", "Quitar de favoritos", true)
    } else {
        ("☆", "Añadir a favoritos", false)
    };
    items.push((fav.0, fav.1, fav.2, InfoAction::Favorite));
    if d.can_mosaic {
        items.push(("⊞", "Añadir al mosaico", false, InfoAction::Mosaic));
    }
    items.push((
        "📺\u{FE0E}",
        "Ver canal, vídeos y clips",
        false,
        InfoAction::Channel,
    ));
    let mute = if d.muted {
        ("🔔\u{FE0E}", "Activar avisos del canal", true)
    } else {
        ("🔕\u{FE0E}", "Silenciar avisos del canal", false)
    };
    items.push((mute.0, mute.1, mute.2, InfoAction::Mute));
    items
}

/// Columna izquierda: avatar y, al lado, nombre, título y categoría con etiquetas.
fn draw_info_left(
    ui: &mut egui::Ui,
    images: &mut crate::images::ImageCache,
    d: &InfoData,
    action: &mut Option<InfoAction>,
) {
    ui.spacing_mut().item_spacing.x = 12.0;
    avatar_block(ui, images, d, action);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 2.0);
        name_row(ui, d, action);
        ui.add(
            egui::Label::new(
                RichText::new(&d.title)
                    .family(style::bold())
                    .size(13.5)
                    .color(style::TEXT),
            )
            .truncate(),
        )
        .on_hover_text(&d.title);
        category_row(ui, d, action);
    });
}

fn avatar_block(
    ui: &mut egui::Ui,
    images: &mut crate::images::ImageCache,
    d: &InfoData,
    action: &mut Option<InfoAction>,
) {
    let live_pill = d.on_air.then(|| {
        let galley =
            ui.painter()
                .layout_no_wrap("EN DIRECTO".into(), style::bold_font(9.5), Color32::WHITE);
        let size = galley.size() + egui::vec2(8.0, 1.0);
        (galley, size)
    });
    let ring_span = AVATAR + 2.0 * AVATAR_RING_PAD;
    let block_w = match &live_pill {
        Some((_, size)) => ring_span.max(size.x),
        None => ring_span,
    };
    let bottom_extra = match &live_pill {
        Some((_, size)) => (1.0 + size.y / 2.0).max(AVATAR_RING_PAD),
        None => AVATAR_RING_PAD,
    };
    let content_h = AVATAR_RING_PAD + AVATAR + bottom_extra;
    let block_h = ui.available_height().max(content_h);

    let (block_rect, resp) = ui.allocate_exact_size(egui::vec2(block_w, block_h), Sense::click());
    let resp = resp.on_hover_text("Ver canal, vídeos y clips");
    if resp.clicked() {
        *action = Some(InfoAction::Channel);
    }

    let top_slack = ((block_rect.height() - content_h) / 2.0).max(0.0);
    let avatar_top = block_rect.top() + top_slack + AVATAR_RING_PAD;
    let avatar_rect = egui::Rect::from_center_size(
        egui::pos2(block_rect.center().x, avatar_top + AVATAR / 2.0),
        egui::Vec2::splat(AVATAR),
    );
    widgets::paint_avatar_large(ui, images, avatar_rect, &d.avatar, &d.login);

    if let Some((galley, pill_size)) = live_pill {
        let painter = ui.painter();
        let ring = egui::Stroke::new(AVATAR_RING_STROKE, style::LIVE);
        painter.circle_stroke(avatar_rect.center(), AVATAR / 2.0 + AVATAR_RING_GAP, ring);
        paint_live_badge(painter, avatar_rect, galley, pill_size);
    }
}

/// «EN DIRECTO» centrado en el borde inferior del avatar, como en Twitch.
fn paint_live_badge(
    painter: &egui::Painter,
    avatar: egui::Rect,
    galley: std::sync::Arc<egui::Galley>,
    size: egui::Vec2,
) {
    let center = egui::pos2(avatar.center().x, avatar.bottom() + 1.0);
    let pill = egui::Rect::from_center_size(center, size);
    painter.rect_filled(pill, style::R_TAG, style::LIVE);
    painter.galley(pill.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

fn name_row(ui: &mut egui::Ui, d: &InfoData, action: &mut Option<InfoAction>) {
    ui.horizontal(|ui| {
        let name = egui::Label::new(widgets::heading(&d.name, 17.0)).sense(Sense::click());
        if ui
            .add(name)
            .on_hover_text("Ver canal, vídeos y clips")
            .clicked()
        {
            *action = Some(InfoAction::Channel);
        }
        if d.verified {
            verified_badge(ui);
        }
        match d.kind {
            Kind::Vod => {
                widgets::tag(ui, "VÍDEO", style::TEXT, style::panel_hi());
            }
            Kind::Clip => {
                widgets::tag(ui, "CLIP", style::TEXT, style::panel_hi());
            }
            Kind::Live => {}
        }
    });
}

/// Insignia de socio verificado: círculo violeta con una marca blanca.
fn verified_badge(ui: &mut egui::Ui) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    painter.circle_filled(c, 7.5, style::accent());
    let stroke = egui::Stroke::new(1.8, Color32::WHITE);
    let (a, b, e) = (
        c + egui::vec2(-3.6, 0.2),
        c + egui::vec2(-1.1, 2.7),
        c + egui::vec2(3.7, -2.5),
    );
    painter.line_segment([a, b], stroke);
    painter.line_segment([b, e], stroke);
    resp.on_hover_text("Socio verificado");
}

fn category_row(ui: &mut egui::Ui, d: &InfoData, action: &mut Option<InfoAction>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = PILL_GAP;
        if !d.category.is_empty() {
            category_link(ui, d, action);
            ui.add_space(4.0);
        }
        tag_pills(ui, &d.tags);
    });
}

/// Categoría en violeta: lleva a su página en la app o, sin identificador, a Twitch.
fn category_link(ui: &mut egui::Ui, d: &InfoData, action: &mut Option<InfoAction>) {
    let text = RichText::new(&d.category)
        .color(style::accent_soft())
        .family(style::bold())
        .size(13.0);
    let hint = if d.game_id.is_some() {
        "Ver más directos de esta categoría"
    } else {
        "Buscar esta categoría en Twitch"
    };
    let link = ui
        .add(egui::Label::new(text).sense(Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint);
    if link.hovered() {
        let y = link.rect.bottom() - 1.0;
        let stroke = egui::Stroke::new(1.0, style::accent_soft());
        ui.painter().hline(link.rect.x_range(), y, stroke);
    }
    if link.clicked() {
        let name = d.category.clone();
        *action = Some(match &d.game_id {
            Some(id) => InfoAction::Category {
                id: id.clone(),
                name,
            },
            None => InfoAction::CategoryWeb(name),
        });
    }
}

fn pill_text(text: &str) -> RichText {
    RichText::new(text)
        .family(style::bold())
        .size(11.5)
        .color(style::TEXT_DIM)
}

fn pill_width(ui: &egui::Ui, text: &str) -> f32 {
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_string(), style::bold_font(11.5), style::TEXT_DIM);
    galley.size().x + 2.0 * PILL_PAD_X
}

fn tag_pill(ui: &mut egui::Ui, text: &str) -> egui::Response {
    egui::Frame::new()
        .fill(style::panel_hi())
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(PILL_PAD_X as i8, 2))
        .show(ui, |ui| ui.label(pill_text(text)))
        .response
}

/// Etiquetas como píldoras; las que no caben, en «+N» con la lista en la descripción.
fn tag_pills(ui: &mut egui::Ui, tags: &[String]) {
    if tags.is_empty() {
        return;
    }
    let widths: Vec<f32> = tags.iter().map(|t| pill_width(ui, t)).collect();
    let more_w = pill_width(ui, &format!("+{}", tags.len()));
    let shown = tags_that_fit(&widths, ui.available_width(), more_w);
    for t in &tags[..shown] {
        tag_pill(ui, t);
    }
    if let Some(label) = more_tags_label(tags.len() - shown) {
        tag_pill(ui, &label).on_hover_text(tags[shown..].join(" · "));
    }
}

#[cfg(test)]
mod tests {
    use super::super::chat_pause::test_support::test_app;
    use super::super::tile;
    use super::*;
    use crate::helix;

    #[test]
    fn live_clock_counts_hours_minutes_and_seconds_like_twitch() {
        assert_eq!(live_clock(0), "0:00:00");
        assert_eq!(live_clock(59), "0:00:59");
        assert_eq!(live_clock(3_723), "1:02:03");
        assert_eq!(live_clock(26 * 3600 + 5), "26:00:05");
        assert_eq!(live_clock(-4), "0:00:00");
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-07T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(live_secs("2026-12-07T10:58:57Z", now), Some(3_663));
        assert_eq!(live_secs("2026-12-07T12:00:09Z", now), Some(0));
        assert_eq!(live_secs("no es fecha", now), None);
    }

    #[test]
    fn tags_leave_room_for_plus_n_with_the_rest() {
        let widths = [60.0, 80.0, 50.0, 70.0];
        // Caben todas: no hay «+N».
        let all = tags_that_fit(&widths, 400.0, 30.0);
        assert_eq!(all, 4);
        assert_eq!(more_tags_label(widths.len() - all), None);
        // 66 + 86 = 152, y «+N» (30 + 6) cabe en 190; la tercera ya no.
        let some = tags_that_fit(&widths, 190.0, 30.0);
        assert_eq!(some, 2);
        assert_eq!(more_tags_label(widths.len() - some).as_deref(), Some("+2"));
        // Sin sitio para ninguna: sólo «+4».
        let none = tags_that_fit(&widths, 40.0, 30.0);
        assert_eq!(none, 0);
        assert_eq!(more_tags_label(widths.len() - none).as_deref(), Some("+4"));
        assert_eq!(tags_that_fit(&[], 10.0, 30.0), 0);
    }

    #[test]
    fn narrow_strip_keeps_icons_and_drops_the_clock_last() {
        let wide = InfoFit::for_width(1200.0);
        assert!(wide.labels && wide.clock);
        let mid = InfoFit::for_width(700.0);
        assert!(!mid.labels && mid.clock);
        let narrow = InfoFit::for_width(480.0);
        assert!(!narrow.labels && !narrow.clock);
    }

    #[test]
    fn share_button_confirms_the_copy_and_info_fit_counts_the_bigger_stats() {
        assert_eq!(share_label(false, true), "🔗\u{FE0E} Compartir");
        assert_eq!(share_label(true, true), "✓ Copiado");
        assert_eq!(share_label(false, false), "🔗\u{FE0E}");
        assert_eq!(share_label(true, false), "✓");
        // La fila de datos es más ancha a 15 px: los umbrales suben con ella.
        assert!(!InfoFit::for_width(900.0).labels);
        assert!(InfoFit::for_width(920.0).labels);
        assert!(!InfoFit::for_width(570.0).clock);
        assert!(InfoFit::for_width(580.0).clock);
    }

    fn partner(login: &str, kind: &str) -> helix::User {
        serde_json::from_value(serde_json::json!({
            "id": format!("id-{login}"),
            "login": login,
            "display_name": login.to_uppercase(),
            "broadcaster_type": kind,
            "profile_image_url": format!("https://cdn/{login}.png"),
        }))
        .expect("usuario")
    }

    #[test]
    fn loaded_users_mark_partners_as_verified_in_the_strip() {
        let mut app = test_app();
        app.tiles.push(tile::tests::new_for_test(1, "Ibai"));
        app.handle_event(super::super::Event::Users(vec![partner("ibai", "partner")]));
        let d = app.info_data(0).expect("franja");
        assert!(d.verified);
        assert_eq!(d.avatar, "https://cdn/ibai.png");
        app.handle_event(super::super::Event::Users(vec![partner(
            "ibai",
            "affiliate",
        )]));
        assert!(!app.info_data(0).expect("franja").verified);
    }

    #[test]
    fn channel_users_are_requested_once_per_channel() {
        let mut app = test_app();
        app.tiles.push(tile::tests::new_for_test(1, "ibai"));
        app.tiles.push(tile::tests::new_for_test(2, "xqc"));
        app.request_channel_users();
        assert_eq!(app.broadcaster_types.len(), 2);
        // El marcador vacío evita pedirlos otra vez en el fotograma siguiente.
        app.broadcaster_types
            .insert("ibai".into(), "partner".into());
        app.request_channel_users();
        assert_eq!(
            app.broadcaster_types.get("ibai").map(String::as_str),
            Some("partner")
        );
        assert_eq!(
            app.broadcaster_types.get("xqc").map(String::as_str),
            Some("")
        );
    }

    /// Directo con todo lo que puede llevar la franja: verificado, seguido, categoría,
    /// etiquetas, espectadores y tiempo en directo.
    fn app_with_full_strip() -> App {
        let mut app = test_app();
        app.tiles.push(tile::tests::new_for_test(1, "caseoh_"));
        let stream = serde_json::json!({
            "user_id": "1",
            "user_login": "caseoh_",
            "user_name": "caseoh_",
            "game_id": "509658",
            "game_name": "Just Chatting",
            "title": "LOSING MY MIND",
            "viewer_count": 56_500,
            "started_at": "2026-12-07T10:00:00Z",
            "tags": ["English", "DropsEnabled"],
        });
        let stream = serde_json::from_value(stream).expect("directo");
        app.stream_info.insert("caseoh_".into(), stream);
        app.broadcaster_types
            .insert("caseoh_".into(), "partner".into());
        let followed = serde_json::json!([{
            "broadcaster_id": "1",
            "broadcaster_login": "caseoh_",
            "broadcaster_name": "caseoh_",
        }]);
        app.followed = serde_json::from_value(followed).expect("seguidos");
        app
    }

    /// Dibuja la franja como el reproductor (alto `INFO_H` con su margen) y devuelve su
    /// interior (sin el margen) y las figuras pintadas con su recorte.
    fn strip_shapes(app: &mut App, width: f32) -> (egui::Rect, Vec<egui::epaint::ClippedShape>) {
        let ctx = egui::Context::default();
        style::apply(&ctx, &app.cfg);
        let size = egui::vec2(width, super::super::layout::INFO_H);
        let strip = egui::Rect::from_min_size(egui::pos2(0.0, 600.0), size);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 1000.0));
        let mut shapes = Vec::new();
        // Un contexto nuevo repinta sus dos primeros fotogramas: se mira el tercero.
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                app.strip(ui, strip, style::panel(), INFO_MARGIN, |a, ui| {
                    a.draw_info(ui, 0, true)
                });
            });
            out.textures_delta.clear();
            shapes = out.shapes;
        }
        (strip.shrink2(INFO_MARGIN), shapes)
    }

    /// Dibuja la franja como el reproductor (alto `INFO_H` con su margen) y devuelve su
    /// interior (sin el margen) y cada texto pintado con su recuadro de tinta.
    fn strip_texts(app: &mut App, width: f32) -> (egui::Rect, Vec<(String, egui::Rect)>) {
        let (inner, shapes) = strip_shapes(app, width);
        let texts = shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => {
                    Some((t.galley.text().to_string(), t.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect();
        (inner, texts)
    }

    #[test]
    fn live_avatar_ring_and_badge_are_not_clipped_inside_strip() {
        for width in [1178.0, 640.0] {
            let mut app = app_with_full_strip();
            let (inner, shapes) = strip_shapes(&mut app, width);

            let ring = shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.stroke.color == style::LIVE => {
                    let r = c.radius + c.stroke.width / 2.0;
                    Some((
                        s.clip_rect,
                        egui::Rect::from_center_size(c.center, egui::Vec2::splat(r * 2.0)),
                    ))
                }
                _ => None,
            });
            let (ring_clip, ring_rect) =
                ring.unwrap_or_else(|| panic!("falta el aro rojo del avatar a {width} px"));
            assert!(
                ring_clip.contains_rect(ring_rect),
                "el aro rojo {ring_rect:?} se recorta contra su clip {ring_clip:?} a {width} px"
            );
            assert!(
                inner.contains_rect(ring_rect),
                "el aro rojo {ring_rect:?} se sale del interior de la franja {inner:?} a {width} px"
            );

            let pill = shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == style::LIVE => Some((s.clip_rect, r.rect)),
                _ => None,
            });
            let (pill_clip, pill_rect) =
                pill.unwrap_or_else(|| panic!("falta la etiqueta EN DIRECTO a {width} px"));
            assert!(
                pill_clip.contains_rect(pill_rect),
                "la etiqueta EN DIRECTO {pill_rect:?} se recorta contra su clip {pill_clip:?} a {width} px"
            );
            assert!(
                inner.contains_rect(pill_rect),
                "la etiqueta EN DIRECTO {pill_rect:?} se sale del interior {inner:?} a {width} px"
            );
        }
    }

    #[test]
    fn every_row_of_the_strip_is_drawn_inside_it() {
        let viewers = format!("👤\u{FE0E} {}", helix::compact_number(56_500));
        let always = [
            "caseoh_",
            "LOSING MY MIND",
            "Just Chatting",
            "English",
            "EN DIRECTO",
        ];
        let wide = ["ℹ Acerca de", "♥ Siguiendo", "🔗\u{FE0E} Compartir"];
        for (width, labels) in [(1178.0, &wide[..]), (950.0, &wide[..]), (640.0, &[][..])] {
            let mut app = app_with_full_strip();
            let (inner, texts) = strip_texts(&mut app, width);
            let expected = always
                .iter()
                .chain(labels)
                .copied()
                .chain([viewers.as_str()]);
            for text in expected {
                let found = texts.iter().find(|(t, _)| t == text);
                let Some((_, rect)) = found else {
                    panic!("«{text}» no se dibuja a {width} px: {texts:?}");
                };
                assert!(
                    inner.expand(0.5).contains_rect(*rect),
                    "«{text}» se sale del interior de la franja {inner:?} a {width} px: {rect:?}"
                );
            }
        }
    }

    #[test]
    fn category_without_id_goes_to_twitch_search() {
        assert_eq!(
            category_web_url("Just Chatting"),
            "https://www.twitch.tv/search?term=Just+Chatting"
        );
    }
}
