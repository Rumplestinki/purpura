//! Barra de controles del reproductor. Arriba, la línea de tiempo a todo el ancho; debajo,
//! dos grupos: reproducción, volumen y tiempo a la izquierda; calidad, velocidad, clip y
//! modos de vista a la derecha. El volumen es gris para no confundirlo con la línea de
//! tiempo (violeta).

use eframe::egui::{self, Color32, RichText, Sense};

use super::tile::{Props, Source, TileStatus};
use super::{App, Page, layout, modes, mosaic, style, widgets};

/// Acción diferida: se ejecuta después de dibujar, cuando ya no hay préstamos de la interfaz.
type Deferred = Box<dyn FnOnce(&mut App)>;

/// Alto de la franja de la línea de tiempo.
const SEEK_H: f32 = 12.0;
/// Duración de la animación de apertura del menú vertical de calidad (120 ms).
const QUALITY_MENU_ANIM_SECS: f32 = 0.12;
/// Ancho del contenido del menú vertical de calidad (puntos).
const QUALITY_MENU_W: f32 = 220.0;
/// Alto máximo de la lista desplazable del menú de calidad (puntos).
const QUALITY_MENU_MAX_H: f32 = 300.0;
/// Aviso al pie del menú de calidad cuando ni HEVC (`h265`) ni `av1` están activos.
const HEVC_HINT_TEXT: &str =
    "¿Buscas 1440p? Activa HEVC en Ajustes → Reproducción → Códecs de vídeo.";
/// Velocidades de los vídeos y clips (se recorren con cada clic).
pub const SPEEDS: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

/// Siguiente velocidad del ciclo; tras la última vuelve a 1×.
pub fn next_speed(current: f64) -> f64 {
    SPEEDS
        .iter()
        .copied()
        .find(|s| *s > current + 0.01)
        .unwrap_or(1.0)
}

/// «1×», «1,25×», «2×».
pub fn speed_label(speed: f64) -> String {
    let text = format!("{speed}");
    format!("{}×", text.replace('.', ","))
}

/// Margen en segundos respecto al final del búfer para considerar que el directo va al día.
///
/// En directo de baja latencia (`streamlink --twitch-low-latency` + `mpv`), los segmentos HLS
/// llegan en bloques de ~2 s y `cache_end - time_pos` oscila en diente de sierra entre 0,07 s y
/// 2,09 s (p50 = 1,08 s, p95 = 2,07 s, máx = 2,09 s medidos en directo real). Un margen de 6 s
/// absorbe ese desfase y ráfagas puntuales sin baja latencia, mantiene el tirador fijo al 100 %
/// y coincide con el indicador «● EN DIRECTO»; un salto atrás de 10 s (← / ⏪) lo separa al instante.
const LIVE_EDGE_MARGIN_SECS: f64 = 6.0;

/// Estado calculado de la barra de tiempo para un fotograma.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Timeline {
    /// Extremo izquierdo visible de la barra (segundos).
    lo: f64,
    /// Extremo derecho visible de la barra (segundos).
    hi: f64,
    /// Inicio del tramo realmente disponible en el búfer (en VOD/clips coincide con `lo`).
    buf_lo: f64,
    /// Posición real del reproductor (segundos).
    pos: f64,
    /// Fracción [0, 1] donde empieza el tramo disponible del búfer (0.0 en VOD/clips).
    buf_start_frac: f32,
    /// Fracción [0, 1] del tirador y del tramo reproducido (1.0 en el borde del directo).
    pos_frac: f32,
    /// Indica si la reproducción va al día con el borde del directo.
    at_live: bool,
}

impl Timeline {
    fn empty() -> Self {
        Self {
            lo: 0.0,
            hi: 0.0,
            buf_lo: 0.0,
            pos: 0.0,
            buf_start_frac: 0.0,
            pos_frac: 0.0,
            at_live: true,
        }
    }

    /// Instante correspondiente a una fracción [0, 1] sobre la barra visible (para tooltip).
    fn time_at(&self, frac: f32) -> f64 {
        self.lo + f64::from(frac.clamp(0.0, 1.0)) * (self.hi - self.lo)
    }

    /// Destino de salto al pulsar la barra en `frac`: en directo se limita al inicio del búfer.
    fn seek_target(&self, frac: f32) -> f64 {
        self.time_at(frac).clamp(self.buf_lo, self.hi)
    }
}

/// Límites y posición de la línea de tiempo: en directo, ventana fija de `rewind_minutes`
/// anclada al final del búfer; en VOD y clips, de `0` a `duration`.
fn compute_timeline(p: &Props, live: bool, rewind_minutes: u32) -> Timeline {
    if live {
        let (Some((cache_start, cache_end)), Some(pos)) = (p.cache, p.time_pos) else {
            return Timeline::empty();
        };
        if cache_end <= 0.0 || cache_end < cache_start {
            return Timeline::empty();
        }
        let window = f64::from(rewind_minutes.max(1)) * 60.0;
        let hi = cache_end;
        let lo = hi - window;
        let buf_lo = cache_start.clamp(lo, hi);
        let buf_start_frac = ((buf_lo - lo) / window).clamp(0.0, 1.0) as f32;
        let behind = (hi - pos).max(0.0);
        let at_live = behind < LIVE_EDGE_MARGIN_SECS;
        let pos_frac = if at_live {
            1.0
        } else {
            (((pos - lo) / window) as f32).clamp(buf_start_frac, 1.0)
        };
        Timeline {
            lo,
            hi,
            buf_lo,
            pos,
            buf_start_frac,
            pos_frac,
            at_live,
        }
    } else {
        let hi = p.duration.unwrap_or(0.0).max(0.0);
        let pos = p.time_pos.unwrap_or(0.0);
        let pos_frac = if hi > 0.0 {
            (pos / hi).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        Timeline {
            lo: 0.0,
            hi,
            buf_lo: 0.0,
            pos,
            buf_start_frac: 0.0,
            pos_frac,
            at_live: false,
        }
    }
}

/// Qué se puede hacer con el reproductor, calculado antes de dibujar.
struct Bar {
    idx: usize,
    /// Hay algo reproduciéndose (o a punto). Sin vídeo (desconectado, error) sólo quedan
    /// los botones de distribución: ni «EN DIRECTO», ni tiempo, ni calidad.
    active: bool,
    props: Props,
    live: bool,
    speed: Option<f64>,
    quality: String,
    listening: bool,
    set: layout::ControlSet,
    chat_button: bool,
    chat_shown: bool,
    chat_fits: bool,
    theater_button: bool,
    theater_on: bool,
    listen_button: bool,
}

impl App {
    pub(super) fn draw_controls(&mut self, ui: &mut egui::Ui, idx: usize) {
        let Some(t) = self.tiles.get(idx) else { return };
        let listening = t.quality == modes::AUDIO_ONLY;
        let bar = Bar {
            idx,
            active: matches!(t.status, TileStatus::Playing | TileStatus::Starting),
            props: t.props(),
            live: matches!(t.source, Some(Source::Live { .. })),
            speed: matches!(t.source, Some(Source::Vod { .. } | Source::Clip { .. }))
                .then_some(t.speed),
            quality: t.quality.clone(),
            listening,
            set: layout::ControlSet::for_width(ui.available_width()),
            // En pantalla completa no hay chat ni modo cine que cambiar.
            chat_button: !self.fullscreen && self.focused_chat_login().is_some(),
            chat_shown: !self.cfg.chat_hidden,
            chat_fits: listening
                || self.layout.chat != layout::ChatPlace::Hidden
                || self.cfg.chat_hidden,
            theater_button: !self.fullscreen && self.page == Page::Watch,
            theater_on: self.theater_active(),
            listen_button: self.can_listen(idx),
        };
        let show_quality = t.show_quality;
        let qualities = t.qualities.clone();
        // En el mosaico, también la calidad de los demás.
        let others = (self.tiles.len() > 1).then(|| self.cfg.secondary_quality.clone());
        let mut act: Vec<Deferred> = Vec::new();

        let tl = if bar.active {
            compute_timeline(&bar.props, bar.live, self.cfg.rewind_minutes)
        } else {
            Timeline::empty()
        };
        seek_bar(ui, &bar, tl, &mut act);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if bar.active {
                left_group(ui, &bar, tl, &mut act);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let menu = QualityMenuData {
                    qualities: &qualities,
                    others: others.as_deref(),
                    open: show_quality,
                    show_hevc_hint: needs_hevc_hint(&self.cfg.codecs),
                };
                right_group(ui, &bar, menu, &mut act);
            });
        });
        for f in act {
            f(self);
        }
    }
}

fn seek_bar(ui: &mut egui::Ui, bar: &Bar, tl: Timeline, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), SEEK_H),
        Sense::click_and_drag(),
    );
    let grow = ui.ctx().animate_bool_with_time(
        resp.id.with("grow"),
        resp.hovered() || resp.dragged(),
        style::motion(0.1),
    );
    let painter = ui.painter();
    // Margen para que el tirador no se salga por los lados.
    let track = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2((rect.width() - 14.0).max(8.0), 3.0 + 3.0 * grow),
    );
    painter.rect_filled(track, 3, style::panel_hi());
    if tl.hi <= tl.lo {
        return;
    }
    let buf_x = track.left() + track.width() * tl.buf_start_frac;
    let pos_x = track.left() + track.width() * tl.pos_frac;
    if bar.live && track.right() > buf_x {
        let available = egui::Rect::from_min_max(egui::pos2(buf_x, track.top()), track.max);
        painter.rect_filled(available, 3, style::border_hi());
    }
    if pos_x > buf_x {
        let filled = egui::Rect::from_min_max(
            egui::pos2(buf_x, track.top()),
            egui::pos2(pos_x, track.bottom()),
        );
        painter.rect_filled(filled, 3, style::accent());
    }
    painter.circle_filled(
        egui::pos2(pos_x, track.center().y),
        3.0 + 3.5 * grow,
        Color32::WHITE,
    );
    let frac_at = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0);
    if let Some(ptr) = resp.interact_pointer_pos()
        && (resp.clicked() || resp.drag_stopped())
    {
        let target = tl.seek_target(frac_at(ptr.x));
        act.push(Box::new(move |a| a.seek_absolute(idx, target)));
    }
    if resp.hovered()
        && let Some(ptr) = resp.hover_pos()
    {
        let t = tl.time_at(frac_at(ptr.x));
        let tip = if bar.live {
            format!("-{}", widgets::clock((tl.hi - t).max(0.0)))
        } else {
            widgets::clock(t)
        };
        resp.on_hover_text_at_pointer(tip);
    }
}

fn left_group(ui: &mut egui::Ui, bar: &Bar, tl: Timeline, act: &mut Vec<Deferred>) {
    let (idx, p) = (bar.idx, &bar.props);
    let play = if p.pause { "▶" } else { "⏸" };
    if ui
        .add(widgets::ghost_button(play, 15.0))
        .on_hover_text("Pausa (Espacio)")
        .clicked()
    {
        act.push(Box::new(move |a| {
            a.player_key(Some(idx), "space", &a.bridge.ctx.clone())
        }));
    }
    if bar.set.skip {
        for (label, secs, hint) in [("⏪", -10.0, "-10 s (←)"), ("⏩", 10.0, "+10 s (→)")] {
            if ui
                .add(widgets::ghost_button(label, 14.0))
                .on_hover_text(hint)
                .clicked()
            {
                act.push(Box::new(move |a| a.seek_relative(idx, secs)));
            }
        }
    }
    let muted = p.mute || p.volume <= 0.0;
    if ui
        .add(widgets::ghost_button(if muted { "🔇" } else { "🔊" }, 15.0))
        .on_hover_text("Silenciar (M)")
        .clicked()
    {
        act.push(Box::new(move |a| {
            a.player_key(Some(idx), "m", &a.bridge.ctx.clone())
        }));
    }
    if bar.set.volume_slider {
        let mut vol = p.volume;
        let slider = widgets::mini_slider(ui, &mut vol, 0.0..=130.0, layout::VOLUME_W)
            .on_hover_text(format!("Volumen {vol:.0} %"));
        if slider.changed() {
            act.push(Box::new(move |a| a.set_volume(idx, vol)));
        }
        ui.add_space(6.0);
    }
    if bar.live {
        let behind = (tl.hi - tl.pos).max(0.0);
        let txt = if tl.at_live {
            RichText::new("● EN DIRECTO").color(style::LIVE)
        } else {
            RichText::new(format!("-{}", widgets::clock(behind))).color(style::WARN)
        };
        let hint = if tl.at_live {
            "Estás al día con el directo"
        } else {
            "Vas por detrás: pulsa para ir al directo (L)"
        };
        if ui
            .add(egui::Button::new(txt.family(style::bold()).size(12.5)).frame(false))
            .on_hover_text(hint)
            .clicked()
        {
            act.push(Box::new(move |a| a.go_live(idx)));
        }
    } else {
        ui.label(
            widgets::dim(format!(
                "{} / {}",
                widgets::clock(tl.pos),
                widgets::clock(tl.hi)
            ))
            .size(12.5),
        );
    }
    if p.buffering {
        widgets::loading(ui);
    }
}

/// Datos de sólo lectura para el menú vertical de calidad.
struct QualityMenuData<'a> {
    qualities: &'a [String],
    others: Option<&'a str>,
    open: bool,
    show_hevc_hint: bool,
}

/// Grupo derecho, de derecha a izquierda: modos de vista | calidad, velocidad y clip.
fn right_group(ui: &mut egui::Ui, bar: &Bar, menu: QualityMenuData<'_>, act: &mut Vec<Deferred>) {
    let idx = bar.idx;
    if ui
        .add(widgets::ghost_button("⛶", 15.0))
        .on_hover_text("Pantalla completa (F)")
        .clicked()
    {
        act.push(Box::new(|a| a.toggle_fullscreen(&a.bridge.ctx.clone())));
    }
    if bar.theater_button {
        let tip = if bar.theater_on {
            "Salir del modo cine (T o Esc)"
        } else {
            "Modo cine: sólo vídeo y chat (T)"
        };
        let b = widgets::ghost_button("▭", 16.0).selected(bar.theater_on);
        if ui.add(b).on_hover_text(tip).clicked() {
            act.push(Box::new(|a| a.toggle_theater()));
        }
    }
    if bar.chat_button {
        let tip = if !bar.chat_fits {
            "La ventana es demasiado pequeña para el chat"
        } else if bar.chat_shown {
            "Ocultar chat (H)"
        } else {
            "Mostrar chat (H)"
        };
        let b = widgets::ghost_button("💬", 14.0).selected(bar.chat_shown && bar.chat_fits);
        if ui.add(b).on_hover_text(tip).clicked() {
            act.push(Box::new(|a| a.toggle_chat()));
        }
    }
    if bar.listen_button {
        let tip = if bar.listening {
            "Volver al vídeo (A)"
        } else {
            "Sólo audio: escuchar con el chat, gasta menos datos y CPU (A)"
        };
        let b = widgets::ghost_button("🎧", 14.0).selected(bar.listening);
        if ui.add(b).on_hover_text(tip).clicked() {
            act.push(Box::new(move |a| a.toggle_listen(idx)));
        }
    }
    if bar.set.pip
        && ui
            .add(widgets::ghost_button("⧉", 15.0))
            .on_hover_text("Ventana flotante siempre visible (P)")
            .clicked()
    {
        act.push(Box::new(|a| a.toggle_pip(&a.bridge.ctx.clone())));
    }
    if !bar.active {
        return;
    }
    group_separator(ui);
    if bar.set.clip
        && bar.live
        && ui
            .add(widgets::ghost_button("🎬", 14.0))
            .on_hover_text("Guardar clip local (C)")
            .clicked()
    {
        act.push(Box::new(move |a| a.save_clip(idx, None)));
    }
    if let Some(speed) = bar.speed {
        let b = widgets::ghost_button(speed_label(speed), 13.0).selected(speed != 1.0);
        let resp = ui
            .add(b)
            .on_hover_text("Velocidad: clic para cambiar, clic derecho para volver a 1×");
        if resp.clicked() {
            act.push(Box::new(move |a| a.set_speed(idx, next_speed(speed))));
        } else if resp.secondary_clicked() {
            act.push(Box::new(move |a| a.set_speed(idx, 1.0)));
        }
    }
    let qlabel = quality_label(&bar.quality);
    let qtext = if bar.set.quality_label {
        format!("⚙ {qlabel}")
    } else {
        "⚙".to_string()
    };
    let qbtn = ui
        .add(widgets::ghost_button(qtext, 13.0).selected(menu.open))
        .on_hover_text(format!("Calidad: {qlabel}"));
    let (now_open, menu_action, _) = draw_quality_menu(
        &qbtn,
        menu.qualities,
        &bar.quality,
        menu.others,
        menu.show_hevc_hint,
        menu.open,
        style::motion_enabled(),
    );
    if now_open != menu.open {
        act.push(Box::new(move |a| {
            if let Some(t) = a.tiles.get_mut(idx) {
                t.show_quality = now_open;
            }
        }));
    }
    if let Some(action) = menu_action {
        match action {
            QualityMenuAction::SetPrimary(q) => {
                act.push(Box::new(move |a| {
                    // Sólo el que tiene el foco (o un vídeo suelto) cambia la preferida;
                    // otro del mosaico cambia sólo él.
                    if idx == a.focused || a.tiles.len() == 1 {
                        a.cfg.preferred_quality = q.clone();
                        a.mark_dirty();
                    }
                    a.set_quality(idx, &q);
                }));
            }
            QualityMenuAction::SetSecondary(q) => {
                act.push(Box::new(move |a| a.set_secondary_quality(q)));
            }
            QualityMenuAction::OpenSettings => {
                act.push(Box::new(|a| {
                    if a.fullscreen {
                        a.toggle_fullscreen(&a.bridge.ctx.clone());
                    }
                    a.navigate(Page::Settings);
                }));
            }
        }
    }
}

fn group_separator(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 20.0), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        egui::Stroke::new(1.0, style::border_hi()),
    );
}

pub(super) fn quality_label(q: &str) -> String {
    match q {
        "best" => "Auto".into(),
        modes::AUDIO_ONLY => "Sólo audio".into(),
        _ => q.split(',').next().unwrap_or("").to_string(),
    }
}

/// Etiqueta de una calidad dentro del menú vertical desplegable.
fn quality_option_label(q: &str) -> String {
    match q {
        "best" => "Automática (mejor)".into(),
        modes::AUDIO_ONLY => "Sólo audio".into(),
        _ => q.to_string(),
    }
}

/// Lista de opciones del menú de calidad: «best» primero seguida de las disponibles.
fn quality_options(qualities: &[String]) -> Vec<String> {
    let mut options = Vec::with_capacity(qualities.len() + 1);
    options.push("best".to_string());
    for q in qualities {
        if q != "best" {
            options.push(q.clone());
        }
    }
    options
}

/// Duración de la animación del menú de calidad: sólo anima al abrir con movimiento activo.
fn quality_menu_anim_duration(open: bool, motion_enabled: bool) -> f32 {
    if open && motion_enabled {
        QUALITY_MENU_ANIM_SECS
    } else {
        0.0
    }
}

/// Acción disparada desde el menú vertical de calidad.
#[derive(Debug, Clone, PartialEq, Eq)]
enum QualityMenuAction {
    SetPrimary(String),
    SetSecondary(&'static str),
    OpenSettings,
}

/// Indica si conviene mostrar el aviso de 1440p/HEVC (cuando `codecs` no incluye `h265` ni `av1`).
fn needs_hevc_hint(codecs: &str) -> bool {
    !codecs.split(',').any(|c| {
        let c = c.trim();
        c.eq_ignore_ascii_case("h265") || c.eq_ignore_ascii_case("av1")
    })
}

/// Pie clicable y tenue del menú de calidad que lleva a Ajustes para activar HEVC (1440p).
fn hevc_hint_row(ui: &mut egui::Ui) -> egui::Response {
    let margin = egui::Margin::symmetric(6, 4);
    let wrap_w = (QUALITY_MENU_W - margin.sum().x).max(80.0);
    let font = egui::FontId::proportional(11.5);
    let galley = ui.painter().layout(
        HEVC_HINT_TEXT.to_string(),
        font.clone(),
        style::TEXT_FAINT,
        wrap_w,
    );
    let size = egui::vec2(QUALITY_MENU_W, galley.size().y + margin.sum().y);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let pos = egui::pos2(
            rect.left() + f32::from(margin.left),
            rect.top() + f32::from(margin.top),
        );
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(style::R_TAG), style::hover());
            let hover_galley =
                ui.painter()
                    .layout(HEVC_HINT_TEXT.to_string(), font, style::TEXT_DIM, wrap_w);
            ui.painter().galley(pos, hover_galley, style::TEXT_DIM);
        } else {
            ui.painter().galley(pos, galley, style::TEXT_FAINT);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Fila clicable del menú vertical de calidad con marca «✓» en la selección actual.
fn quality_menu_row(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let w = ui.available_width().max(QUALITY_MENU_W);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if resp.hovered() {
            style::hover()
        } else if selected {
            style::highlight_bg()
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(style::R_TAG), fill);
        }
        let painter = ui.painter();
        if selected {
            painter.text(
                egui::pos2(rect.left() + 10.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "✓",
                style::bold_font(12.5),
                style::accent_soft(),
            );
        }
        let font = if selected {
            style::bold_font(13.0)
        } else {
            egui::FontId::proportional(13.0)
        };
        let color = if selected || resp.hovered() {
            style::TEXT
        } else {
            style::TEXT_DIM
        };
        painter.text(
            egui::pos2(rect.left() + 26.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            font,
            color,
        );
    }
    resp
}

/// Dibuja el menú vertical de calidad anclado encima del botón `anchor`.
fn draw_quality_menu(
    anchor: &egui::Response,
    qualities: &[String],
    current: &str,
    others: Option<&str>,
    show_hevc_hint: bool,
    external_open: bool,
    motion_enabled: bool,
) -> (bool, Option<QualityMenuAction>, Option<egui::Rect>) {
    let popup_id = egui::Popup::default_response_id(anchor);
    let ctx = anchor.ctx.clone();
    let mem_open = if egui::Popup::is_id_open(&ctx, popup_id) && !external_open && !anchor.clicked()
    {
        egui::Popup::close_id(&ctx, popup_id);
        false
    } else {
        egui::Popup::is_id_open(&ctx, popup_id)
    };
    // Usar `Bool(!mem_open)` en vez de `Toggle` marca `just_opened = true` al reabrir
    // justo en el fotograma siguiente a un cierre con Esc.
    let open_cmd = anchor
        .clicked()
        .then_some(egui::SetOpenCommand::Bool(!mem_open));
    let anim_id = popup_id.with("open_anim");
    let anim_dur = quality_menu_anim_duration(true, motion_enabled);
    let mut action: Option<QualityMenuAction> = None;

    let popup_frame = egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::border_hi()))
        .corner_radius(style::R_CARD)
        .shadow(ctx.global_style().visuals.popup_shadow)
        .inner_margin(egui::Margin::same(8));

    let resp = egui::Popup::from_response(anchor)
        .id(popup_id)
        .open_memory(open_cmd)
        .align(egui::RectAlign::TOP_END)
        .gap(6.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(popup_frame)
        .show(|ui| {
            let anim = ui.ctx().animate_bool_with_time(anim_id, true, anim_dur);
            if anim < 1.0 {
                ui.multiply_opacity(anim);
            }
            ui.set_width(QUALITY_MENU_W);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(widgets::heading("Calidad", 13.5));
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt(("quality_list", popup_id))
                    .max_height(QUALITY_MENU_MAX_H)
                    .show(ui, |ui| {
                        ui.set_width(QUALITY_MENU_W);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for q in quality_options(qualities) {
                            let label = quality_option_label(&q);
                            if quality_menu_row(ui, &label, q == current).clicked() {
                                action = Some(QualityMenuAction::SetPrimary(q));
                                ui.close();
                            }
                        }
                        if let Some(others) = others {
                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Los demás del mosaico")
                                    .family(style::bold())
                                    .size(12.0)
                                    .color(style::TEXT_DIM),
                            )
                            .on_hover_text("Calidad de los directos pequeños del mosaico");
                            ui.add_space(2.0);
                            for q in mosaic::SECONDARY_CHOICES.iter().rev().copied() {
                                if quality_menu_row(ui, q, q == others).clicked() {
                                    action = Some(QualityMenuAction::SetSecondary(q));
                                    ui.close();
                                }
                            }
                        }
                    });
                if show_hevc_hint {
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(2.0);
                    if hevc_hint_row(ui).clicked() {
                        action = Some(QualityMenuAction::OpenSettings);
                        ui.close();
                    }
                }
            });
        });

    let is_open = egui::Popup::is_id_open(&ctx, popup_id);
    if !is_open {
        ctx.animate_bool_with_time(
            anim_id,
            false,
            quality_menu_anim_duration(false, motion_enabled),
        );
    }
    (is_open, action, resp.map(|r| r.response.rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_cycles_and_wraps_to_normal() {
        assert_eq!(next_speed(1.0), 1.25);
        assert_eq!(next_speed(1.75), 2.0);
        assert_eq!(next_speed(2.0), 1.0);
        assert_eq!(next_speed(0.5), 1.0);
        assert_eq!(speed_label(1.0), "1×");
        assert_eq!(speed_label(1.25), "1,25×");
        assert_eq!(speed_label(2.0), "2×");
    }

    #[test]
    fn quality_labels_are_short() {
        assert_eq!(quality_label("best"), "Auto");
        assert_eq!(quality_label("audio_only"), "Sólo audio");
        assert_eq!(quality_label("720p60,720p,best"), "720p60");
    }

    #[test]
    fn live_timeline_at_edge_snaps_to_one() {
        let p = Props {
            cache: Some((0.0, 400.0)),
            time_pos: Some(398.5),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
        assert_eq!(tl.pos_frac, 1.0);
        assert!(tl.at_live);
        assert_eq!(tl.lo, 100.0);
        assert_eq!(tl.hi, 400.0);
        assert_eq!(tl.buf_start_frac, 0.0);
    }

    #[test]
    fn live_timeline_with_30s_buffer_at_edge_snaps_to_one_and_marks_buffer_start() {
        let p = Props {
            cache: Some((0.0, 30.0)),
            time_pos: Some(28.5),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
        assert_eq!(tl.pos_frac, 1.0);
        assert!(tl.at_live);
        assert_eq!(tl.lo, -270.0);
        assert_eq!(tl.hi, 30.0);
        assert!(
            (tl.buf_start_frac - 0.9).abs() < 1e-5,
            "got {}",
            tl.buf_start_frac
        );
    }

    #[test]
    fn live_timeline_rewound_60s_in_300s_window_returns_expected_fraction() {
        let p_full = Props {
            cache: Some((0.0, 400.0)),
            time_pos: Some(340.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p_full, true, 5);
        assert!(!tl.at_live);
        assert!((tl.pos_frac - 0.8).abs() < 1e-5, "got {}", tl.pos_frac);
        assert_eq!(tl.buf_start_frac, 0.0);

        // Con búfer parcial de 120 s dentro de la ventana de 300 s y retroceso de 60 s.
        let p_partial = Props {
            cache: Some((0.0, 120.0)),
            time_pos: Some(60.0),
            ..Props::default()
        };
        let tl_partial = compute_timeline(&p_partial, true, 5);
        assert!(!tl_partial.at_live);
        assert!((tl_partial.buf_start_frac - 0.6).abs() < 1e-5);
        assert!((tl_partial.pos_frac - 0.8).abs() < 1e-5);
    }

    #[test]
    fn live_timeline_click_before_buffer_clamps_to_buffer_start() {
        let p = Props {
            cache: Some((10.0, 40.0)),
            time_pos: Some(39.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
        // Ventana [-260, 40], búfer [10, 40] (desde frac 0.9 hasta 1.0).
        assert_eq!(tl.seek_target(0.2), 10.0);
        assert_eq!(tl.seek_target(0.0), 10.0);
        assert!((tl.seek_target(0.95) - 25.0).abs() < 1e-5);
        assert_eq!(tl.seek_target(1.0), 40.0);
    }

    #[test]
    fn vod_timeline_behavior_is_unchanged() {
        let p = Props {
            duration: Some(120.0),
            time_pos: Some(30.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, false, 5);
        assert_eq!(tl.lo, 0.0);
        assert_eq!(tl.hi, 120.0);
        assert_eq!(tl.buf_start_frac, 0.0);
        assert!((tl.pos_frac - 0.25).abs() < 1e-5);
        assert!(!tl.at_live);
        assert!((tl.seek_target(0.5) - 60.0).abs() < 1e-5);
    }

    #[test]
    fn live_timeline_without_cache_or_pos_is_empty() {
        let p = Props {
            cache: None,
            time_pos: Some(10.0),
            ..Props::default()
        };
        let tl = compute_timeline(&p, true, 5);
        assert!(tl.hi <= tl.lo);
        assert!(tl.at_live);
    }

    #[test]
    fn quality_option_labels_and_list_order() {
        assert_eq!(quality_option_label("best"), "Automática (mejor)");
        assert_eq!(quality_option_label("audio_only"), "Sólo audio");
        assert_eq!(quality_option_label("1440p60"), "1440p60");
        assert_eq!(quality_option_label("1080p60"), "1080p60");

        let qs = vec![
            "1080p60".to_string(),
            "720p60".to_string(),
            "audio_only".to_string(),
        ];
        assert_eq!(
            quality_options(&qs),
            vec!["best", "1080p60", "720p60", "audio_only"]
        );
    }

    #[test]
    fn quality_menu_anim_duration_respects_motion_and_close() {
        assert_eq!(
            quality_menu_anim_duration(true, true),
            QUALITY_MENU_ANIM_SECS
        );
        assert_eq!(quality_menu_anim_duration(true, false), 0.0);
        assert_eq!(quality_menu_anim_duration(false, true), 0.0);
        assert_eq!(quality_menu_anim_duration(false, false), 0.0);
    }

    #[test]
    fn quality_menu_opens_above_button_selects_and_closes_on_click_or_esc() {
        let ctx = egui::Context::default();
        let qualities = vec![
            "1080p60".to_string(),
            "720p60".to_string(),
            "audio_only".to_string(),
        ];
        let mut ext_open = false;

        let mut run_frame = |time: f64, events: Vec<egui::Event>, current: &str, motion: bool| {
            ctx.global_style_mut(|s| {
                s.animation_time = style::motion_duration(motion, 0.1);
            });
            let mut btn_rect = egui::Rect::NOTHING;
            let mut open = false;
            let mut action = None;
            let mut menu_rect = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(800.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::bottom("test_bar").show(ui, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let resp = ui.button("⚙ Auto");
                        btn_rect = resp.rect;
                        let (o, a, r) = draw_quality_menu(
                            &resp,
                            &qualities,
                            current,
                            Some("480p"),
                            false,
                            ext_open,
                            motion,
                        );
                        open = o;
                        action = a;
                        menu_rect = r;
                    });
                });
            });
            ext_open = open;
            out.textures_delta.clear();
            let delay = out
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .expect("viewport raíz")
                .repaint_delay;
            (btn_rect, open, action, menu_rect, delay)
        };

        let click = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        // Dos fotogramas de calentamiento: menú cerrado y sin repintados en reposo.
        let (btn_rect, open, _, _, _) = run_frame(0.0, vec![], "best", false);
        assert!(!open);
        let _ = run_frame(0.05, vec![], "best", false);
        let (_, _, _, _, idle_delay) = run_frame(0.1, vec![], "best", false);
        assert_eq!(idle_delay, std::time::Duration::MAX);

        // Clic en el botón de calidad → abre el menú encima del botón.
        let (_, open, _, _, _) = run_frame(0.2, click(btn_rect.center()), "best", false);
        assert!(open, "el menú debe abrirse al pulsar el botón");
        // Tras el sizing pass inicial, el menú tiene rectángulo encima del botón y no repinta en bucle.
        let (_, open, _, _, _) = run_frame(0.25, vec![], "best", false);
        assert!(open);
        let (_, open, _, menu_rect, settled_delay) = run_frame(0.3, vec![], "best", false);
        assert!(open);
        let menu_rect = menu_rect.expect("el menú abierto debe tener rectángulo");
        assert!(
            menu_rect.bottom() <= btn_rect.top() + 1.0,
            "el menú ({menu_rect:?}) debe anclarse encima del botón ({btn_rect:?})"
        );
        assert_eq!(
            settled_delay,
            std::time::Duration::MAX,
            "con animaciones desactivadas y abierto en reposo no debe repintar en bucle"
        );

        // Esc cierra el menú y en reposo deja de repintar.
        let esc = vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        let (_, open, _, _, _) = run_frame(0.4, esc, "best", false);
        assert!(!open, "Esc debe cerrar el menú");

        // Reabrir y hacer clic fuera → cierra el menú.
        let (_, open, _, _, _) = run_frame(0.5, click(btn_rect.center()), "best", false);
        assert!(open);
        let (_, open, _, _, _) = run_frame(0.55, vec![], "best", false);
        assert!(open);
        let (_, open, _, _, _) = run_frame(0.6, click(egui::pos2(10.0, 10.0)), "best", false);
        assert!(!open, "hacer clic fuera debe cerrar el menú");

        // Reabrir con animación activa (120 ms): al terminar deja de repintar.
        let (_, open, _, _, _) = run_frame(1.0, click(btn_rect.center()), "best", true);
        assert!(open);
        let _ = run_frame(1.05, vec![], "best", true);
        let (_, open, _, menu_rect, _) = run_frame(1.25, vec![], "best", true);
        assert!(open);
        let (_, open, _, _, post_anim_delay) = run_frame(1.30, vec![], "best", true);
        assert!(open);
        assert_eq!(
            post_anim_delay,
            std::time::Duration::MAX,
            "tras acabar la animación de apertura no debe seguir repintando"
        );

        // Clic sobre la segunda opción («1080p60») dentro del menú → aplica calidad y cierra.
        let menu_rect = menu_rect.expect("rectángulo del menú");
        let second_row = egui::pos2(
            menu_rect.center().x,
            menu_rect.top() + 8.0 + 22.0 + 26.0 + 13.0,
        );
        let (_, open, action, _, _) = run_frame(1.4, click(second_row), "best", true);
        assert_eq!(
            action,
            Some(QualityMenuAction::SetPrimary("1080p60".into()))
        );
        assert!(!open, "elegir una calidad debe cerrar el menú");
    }

    #[test]
    fn hevc_hint_shown_only_when_h265_and_av1_are_absent() {
        assert!(needs_hevc_hint("h264"));
        assert!(needs_hevc_hint(""));
        assert!(needs_hevc_hint("H264"));
        assert!(!needs_hevc_hint("h264,h265"));
        assert!(!needs_hevc_hint("h264,h265,av1"));
        assert!(!needs_hevc_hint("av1"));
        assert!(!needs_hevc_hint("h264, H265"));
    }

    #[test]
    fn quality_menu_hevc_hint_opens_settings_and_closes_when_clicked() {
        let qualities = vec!["1080p60".to_string(), "720p60".to_string()];

        let run_case = |show_hint: bool| {
            let ctx = egui::Context::default();
            let mut ext_open = false;
            let mut run = |time: f64, events: Vec<egui::Event>| {
                ctx.global_style_mut(|s| s.animation_time = 0.0);
                let mut btn_rect = egui::Rect::NOTHING;
                let mut open = false;
                let mut action = None;
                let mut menu_rect = None;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(800.0, 600.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    egui::Panel::bottom("test_bar_hint").show(ui, |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let resp = ui.button("⚙ Auto");
                            btn_rect = resp.rect;
                            let (o, a, r) = draw_quality_menu(
                                &resp, &qualities, "best", None, show_hint, ext_open, false,
                            );
                            open = o;
                            action = a;
                            menu_rect = r;
                        });
                    });
                });
                ext_open = open;
                out.textures_delta.clear();
                (btn_rect, open, action, menu_rect)
            };
            let click = |pos: egui::Pos2| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            let (btn_rect, _, _, _) = run(0.0, vec![]);
            let _ = run(0.05, vec![]);
            let (_, open, _, _) = run(0.1, click(btn_rect.center()));
            assert!(open);
            let _ = run(0.15, vec![]);
            let (_, open, _, menu_rect) = run(0.2, vec![]);
            assert!(open);
            let rect = menu_rect.expect("rectángulo del menú");
            let footer_pt = egui::pos2(rect.center().x, rect.bottom() - 16.0);
            let (_, open_after, action, _) = run(0.25, click(footer_pt));
            (rect.height(), open_after, action)
        };

        let (h_without, _, _) = run_case(false);
        let (h_with, open_after, action) = run_case(true);
        assert!(
            h_with > h_without + 20.0,
            "con el aviso de 1440p el menú debe crecer ({h_with} vs {h_without})"
        );
        assert_eq!(action, Some(QualityMenuAction::OpenSettings));
        assert!(!open_after, "pulsar el aviso debe cerrar el menú");
    }
}
