//! Piezas de interfaz reutilizables.

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Vec2};

use super::style;
use crate::images::{ImageCache, ImgKind};

/// Fundido de una imagen recién cargada sobre su recuadro o inicial de espera.
const IMG_FADE_SECS: f32 = 0.15;

/// Pinta `tex` en `rect` y devuelve su opacidad. El fundido va por URL (no por el `Id` del
/// widget): mientras no hay textura sólo se pinta `placeholder` y el fundido vuelve a 0 al
/// instante; cuando llega, la textura se funde encima en `dur`. Una imagen que ya estaba en
/// caché la primera vez que se pide sale opaca, sin animar ni repintar.
fn paint_fading(
    ui: &egui::Ui,
    tex: Option<egui::TextureId>,
    url: &str,
    rect: egui::Rect,
    radius: CornerRadius,
    dur: f32,
    placeholder: impl FnOnce(&egui::Painter),
) -> f32 {
    let id = egui::Id::unique(("img_fade", url));
    let Some(tex) = tex else {
        ui.ctx().animate_bool_with_time(id, false, 0.0);
        placeholder(ui.painter());
        return 0.0;
    };
    let t = ui.ctx().animate_bool_with_time(id, true, dur);
    if t < 1.0 {
        placeholder(ui.painter());
    }
    egui::Image::from_texture((tex, rect.size()))
        .corner_radius(radius)
        .tint(Color32::WHITE.gamma_multiply(t))
        .paint_at(ui, rect);
    t
}

/// Dibuja una imagen ajustada al tamaño pedido (o un recuadro mientras carga).
pub fn image(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    kind: ImgKind,
    size: Vec2,
    rounding: u8,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let radius = CornerRadius::same(rounding);
    let tex = images.get(url, kind).map(|(tex, _)| tex);
    paint_fading(
        ui,
        tex,
        url,
        rect,
        radius,
        style::motion(IMG_FADE_SECS),
        |p| {
            p.rect_filled(rect, radius, style::panel_hi());
        },
    );
    resp
}

/// Avatar redondo; si no hay imagen, la inicial del nombre sobre un color estable.
pub fn avatar(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    name: &str,
    size: f32,
) -> egui::Response {
    avatar_with(ui, images, url, name, size, true, ImgKind::Avatar)
}

/// Como [`avatar`], pero con resolución mayor para cabeceras y fichas de avatar único.
pub fn avatar_large(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    name: &str,
    size: f32,
) -> egui::Response {
    avatar_with(ui, images, url, name, size, true, ImgKind::AvatarLarge)
}

/// Como [`avatar`], pero la imagen aparece sin fundido (cabeceras del mosaico: ninguna
/// animación por directo).
pub fn avatar_no_fade(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    name: &str,
    size: f32,
) -> egui::Response {
    avatar_with(ui, images, url, name, size, false, ImgKind::Avatar)
}

fn avatar_with(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    name: &str,
    size: f32,
    fade: bool,
    kind: ImgKind,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(size, size), Sense::click());
    if ui.is_rect_visible(rect) {
        paint_avatar_with(ui, images, rect, url, name, fade, kind);
    }
    resp
}

/// Pinta un avatar redondo en `rect` (o la inicial mientras carga o si no hay imagen).
pub fn paint_avatar(
    ui: &egui::Ui,
    images: &mut ImageCache,
    rect: egui::Rect,
    url: &str,
    name: &str,
) {
    paint_avatar_with(ui, images, rect, url, name, true, ImgKind::Avatar);
}

/// Como [`paint_avatar`], pero con resolución mayor para cabeceras y la franja del directo.
pub fn paint_avatar_large(
    ui: &egui::Ui,
    images: &mut ImageCache,
    rect: egui::Rect,
    url: &str,
    name: &str,
) {
    paint_avatar_with(ui, images, rect, url, name, true, ImgKind::AvatarLarge);
}

fn paint_avatar_with(
    ui: &egui::Ui,
    images: &mut ImageCache,
    rect: egui::Rect,
    url: &str,
    name: &str,
    fade: bool,
    kind: ImgKind,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let tex = images.get(url, kind).map(|(tex, _)| tex);
    let size = rect.width();
    let radius = CornerRadius::same((size / 2.0) as u8);
    let initial = |p: &egui::Painter| {
        let color = style::name_color(name);
        p.circle_filled(rect.center(), size / 2.0, color.gamma_multiply(0.45));
        let initial = name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            initial,
            style::bold_font(size * 0.45),
            Color32::WHITE,
        );
    };
    match (tex, fade) {
        (Some(tex), false) => {
            egui::Image::from_texture((tex, rect.size()))
                .corner_radius(radius)
                .paint_at(ui, rect);
        }
        (None, false) => initial(ui.painter()),
        (tex, true) => {
            paint_fading(
                ui,
                tex,
                url,
                rect,
                radius,
                style::motion(IMG_FADE_SECS),
                initial,
            );
        }
    }
}

/// Imagen con su tamaño natural escalado a una altura (emotes, insignias).
pub fn inline_image(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    kind: ImgKind,
    height: f32,
) -> Option<egui::Response> {
    let (tex, px) = images.get(url, kind)?;
    let scale = height / px.y.max(1.0);
    let size = egui::vec2((px.x * scale).max(4.0), height);
    Some(ui.add(egui::Image::from_texture((tex, size)).sense(Sense::click())))
}

pub fn live_pill(ui: &mut egui::Ui, text: &str) {
    tag(ui, text, Color32::WHITE, style::LIVE);
}

/// Etiqueta pequeña con fondo (estado del chat, calidad, duración…).
pub fn tag(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(style::R_TAG)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .size(11.0)
                    .family(style::bold())
                    .color(fg),
            );
        })
        .response
}

pub fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(heading(text, 20.0));
    ui.add_space(6.0);
}

/// Texto en seminegrita (títulos, nombres).
pub fn heading(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into())
        .family(style::bold())
        .size(size)
        .color(style::TEXT)
}

pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(style::TEXT_DIM)
}

pub fn faint(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(style::TEXT_FAINT)
}

/// Rótulo de sección de la barra lateral («EN DIRECTO · 2»).
pub fn overline(text: impl Into<String>) -> RichText {
    RichText::new(text.into())
        .family(style::bold())
        .size(11.0)
        .color(style::TEXT_FAINT)
}

pub fn accent_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(text)
            .color(Color32::WHITE)
            .family(style::bold()),
    )
    .fill(style::accent())
    .stroke(egui::Stroke::NONE)
}

/// Botón sin fondo hasta que se pasa el ratón (iconos de barras y controles).
pub fn ghost_button(text: impl Into<String>, size: f32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).size(size))
        .frame_when_inactive(false)
        .min_size(egui::vec2(30.0, 28.0))
}

/// Botón de alternar de las barras: apagado es un [`ghost_button`]; encendido lleva el fondo
/// de acento de los botones activos y el texto en blanco, para que se vea de un vistazo.
pub fn toggle_button(text: impl Into<String>, size: f32, on: bool) -> egui::Button<'static> {
    if !on {
        return ghost_button(text, size).selected(false);
    }
    egui::Button::new(
        RichText::new(text.into())
            .size(size)
            .color(Color32::WHITE)
            .family(style::bold()),
    )
    .fill(style::accent())
    .stroke(egui::Stroke::NONE)
    .corner_radius(style::R_CONTROL)
    .min_size(egui::vec2(30.0, 28.0))
    .selected(true)
}

/// Duración de la transición del subrayado deslizante entre pestañas (180 ms).
const TAB_UNDERLINE_SECS: f32 = 0.18;

/// Regla pura que decide la duración de la animación del subrayado de un grupo de pestañas:
/// - `None` si no hay ninguna pestaña seleccionada en este fotograma (no pinta ni repinta);
/// - `Some(0.0)` si no había selección previa o el movimiento está apagado (salto inmediato);
/// - `Some(TAB_UNDERLINE_SECS)` al pasar de una pestaña seleccionada a otra con movimiento activo.
fn tab_underline_duration(
    had_prev_selection: bool,
    has_selection: bool,
    motion_enabled: bool,
) -> Option<f32> {
    if !has_selection {
        return None;
    }
    if !had_prev_selection {
        return Some(0.0);
    }
    Some(style::motion_duration(motion_enabled, TAB_UNDERLINE_SECS))
}

/// Cuenta como selección previa sólo la del pase inmediatamente anterior: si la fila no se
/// dibujó (barra superior oculta en pantalla completa, picker cerrado…), el subrayado aparece
/// en su sitio en vez de deslizarse desde una posición vieja.
fn tab_had_prev_selection(prev: Option<(u64, bool)>, pass_nr: u64) -> bool {
    prev.is_some_and(|(seen_pass, had_sel)| had_sel && seen_pass.saturating_add(1) == pass_nr)
}

/// Tramo del subrayado, en x relativa al borde izquierdo de la primera pestaña de la fila.
#[derive(Clone, Copy)]
struct TabUnderline {
    left: f32,
    right: f32,
    y: f32,
}

/// Agrupa una fila de pestañas para pintar un único subrayado de acento deslizante tras la fila.
pub struct TabGroup {
    id: egui::Id,
    /// Borde izquierdo de la primera pestaña: se anima relativo a él, así mover o
    /// redimensionar la fila entera (panel del chat, logotipo) no desliza el subrayado.
    origin: f32,
    selected: Option<TabUnderline>,
}

impl TabGroup {
    pub fn new(id: egui::Id) -> Self {
        Self {
            id,
            origin: f32::NAN,
            selected: None,
        }
    }

    fn register(&mut self, rect: egui::Rect, pad_x: f32, selected: bool) {
        if self.origin.is_nan() {
            self.origin = rect.left();
        }
        if selected {
            self.selected = Some(TabUnderline {
                left: rect.left() + pad_x / 2.0 - self.origin,
                right: rect.right() - pad_x / 2.0 - self.origin,
                y: rect.bottom() - 1.5,
            });
        }
    }

    /// Dibuja el subrayado deslizante tras haber pintado todas las pestañas de la fila.
    pub fn finish(self, ui: &egui::Ui) {
        self.finish_with_motion(ui, style::motion_enabled());
    }

    fn finish_with_motion(self, ui: &egui::Ui, motion_enabled: bool) {
        let ctx = ui.ctx();
        let state_id = self.id.with("has_sel");
        let pass_nr = ctx.cumulative_pass_nr();
        let prev = ctx.data(|d| d.get_temp::<(u64, bool)>(state_id));
        let has_sel = self.selected.is_some();
        ctx.data_mut(|d| d.insert_temp(state_id, (pass_nr, has_sel)));
        let had_prev = tab_had_prev_selection(prev, pass_nr);
        let (Some(dur), Some(u)) = (
            tab_underline_duration(had_prev, has_sel, motion_enabled),
            self.selected,
        ) else {
            return;
        };
        let left = ctx.animate_value_with_time(self.id.with("left"), u.left, dur);
        let right = ctx.animate_value_with_time(self.id.with("right"), u.right, dur);
        ui.painter().line_segment(
            [
                egui::pos2(self.origin + left, u.y),
                egui::pos2(self.origin + right, u.y),
            ],
            egui::Stroke::new(2.5, style::accent()),
        );
    }
}

/// Pestaña de navegación; registra su tramo horizontal en `group` cuando está activa
/// para que `TabGroup::finish` pinte el subrayado deslizante tras la fila.
pub fn nav_tab(
    ui: &mut egui::Ui,
    group: &mut TabGroup,
    label: &str,
    selected: bool,
    size: f32,
) -> egui::Response {
    nav_tab_tinted(ui, group, label, selected, size, 0.0)
}

/// Como [`nav_tab`], con el texto teñido hacia el color de acento en proporción `tint`
/// (0 = color normal, 1 = acento), p. ej. el pulso de «Momentos (n)».
pub fn nav_tab_tinted(
    ui: &mut egui::Ui,
    group: &mut TabGroup,
    label: &str,
    selected: bool,
    size: f32,
    tint: f32,
) -> egui::Response {
    let font = style::bold_font(size);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, style::TEXT);
    let pad = egui::vec2(size + 1.0, size - 1.0);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + pad, Sense::click());
    let t = ui.ctx().animate_bool_with_time(
        resp.id.with("tab"),
        selected || resp.hovered(),
        style::motion(0.1),
    );
    let base = if selected {
        style::TEXT
    } else {
        lerp_color(style::TEXT_DIM, style::TEXT, t)
    };
    let color = if tint > 0.0 {
        lerp_color(base, style::accent(), tint.min(1.0))
    } else {
        base
    };
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, color);
    group.register(rect, pad.x, selected);
    resp
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

/// Campo de texto de una línea con icono y borde de acento al tener el foco.
/// Alto máximo del interior de un buscador (sin márgenes ni borde).
const SEARCH_MAX_H: f32 = 32.0;

pub fn search_field(
    ui: &mut egui::Ui,
    text: &mut String,
    icon: &str,
    hint: &str,
    width: f32,
) -> egui::Response {
    let id = ui.next_auto_id().with("search_field");
    let focused = ui.memory(|m| m.has_focus(id));
    let stroke = if focused {
        egui::Stroke::new(1.0, style::accent())
    } else {
        egui::Stroke::new(1.0, style::border())
    };
    let framed = egui::Frame::new()
        .fill(style::input_bg())
        .stroke(stroke)
        .corner_radius(style::R_CONTROL)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| {
            // Ancho total = contenido + margen (2×8) + borde (2×1): nunca más que `width`, o un
            // panel redimensionable crecería un poco en cada fotograma.
            ui.set_width((width - 18.0).max(40.0));
            // Siempre de izquierda a derecha, aunque el contenedor vaya al revés, y con alto
            // limitado: en un contenedor vertical ocuparía todo el alto disponible.
            let row = egui::vec2(
                ui.available_width(),
                ui.available_height().min(SEARCH_MAX_H),
            );
            ui.allocate_ui_with_layout(
                row,
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(icon).color(style::TEXT_FAINT));
                    let edit = egui::TextEdit::singleline(text)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .hint_text(hint)
                        // El texto a la altura del icono, no pegado arriba de la fila.
                        .align(egui::Align2::LEFT_CENTER)
                        .min_size(egui::vec2(0.0, ui.available_height()))
                        .desired_width(ui.available_width());
                    ui.add(edit)
                },
            )
            .inner
        });
    framed.inner
}

/// Deslizador compacto (volumen) con el mismo aspecto que la línea de tiempo.
pub fn mini_slider(
    ui: &mut egui::Ui,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    width: f32,
) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(width, 20.0), Sense::click_and_drag());
    let (lo, hi) = (*range.start(), *range.end());
    if let Some(ptr) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        let f = f64::from(((ptr.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
        let new = (lo + f * (hi - lo)).round();
        if new != *value {
            *value = new;
            resp.mark_changed();
        }
    }
    let t = ui.ctx().animate_bool_with_time(
        resp.id.with("grow"),
        resp.hovered() || resp.dragged(),
        style::motion(0.1),
    );
    let track =
        egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width(), 4.0 + 2.0 * t));
    let frac = ((*value - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
    let painter = ui.painter();
    painter.rect_filled(track, 3, style::panel_hi());
    let filled = egui::Rect::from_min_max(
        track.min,
        egui::pos2(track.left() + track.width() * frac, track.bottom()),
    );
    // Gris claro: así no se confunde con la línea de tiempo, que es violeta.
    painter.rect_filled(filled, 3, style::TEXT_DIM);
    painter.circle_filled(
        egui::pos2(filled.right(), track.center().y),
        4.0 + 2.5 * t,
        Color32::WHITE,
    );
    resp
}

/// `egui::Slider` con el tirador blanco y macizo de la línea de tiempo y el volumen (el
/// tirador usa el mismo color de fondo que las casillas, por eso se cambia sólo aquí).
pub fn slider(ui: &mut egui::Ui, slider: egui::Slider<'_>) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            v.bg_fill = Color32::WHITE;
            v.fg_stroke = egui::Stroke::new(0.0, Color32::TRANSPARENT);
        }
        ui.add(slider)
    })
    .inner
}

/// Mensaje centrado para listas vacías o errores.
pub fn empty_state(ui: &mut egui::Ui, icon: &str, title: &str, detail: &str) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(icon).size(34.0).color(style::TEXT_FAINT));
        ui.add_space(6.0);
        ui.label(heading(title, 16.0));
        if !detail.is_empty() {
            ui.add(egui::Label::new(dim(detail)).wrap());
        }
    });
}

const LOADING_STEPS: usize = 8;
const LOADING_STEP_SECS: f64 = 0.125;
const LOADING_STEP_MS: u64 = 125;

/// Calcula el paso (`0..8`) del indicador de carga y la espera hasta el siguiente paso
/// (8 pasos/s alineados a `time_secs`). Nunca devuelve `0 ms`.
fn loading_step_and_wait(time_secs: f64) -> (usize, std::time::Duration) {
    if !time_secs.is_finite() || time_secs < 0.0 {
        return (0, std::time::Duration::from_millis(LOADING_STEP_MS));
    }
    let cycle = time_secs.rem_euclid(1.0);
    let step = ((cycle / LOADING_STEP_SECS).floor() as usize).min(LOADING_STEPS - 1);
    let next_boundary = (step + 1) as f64 * LOADING_STEP_SECS;
    let remaining_ms = ((next_boundary - cycle) * 1000.0).round() as u64;
    let wait_ms = remaining_ms.clamp(1, LOADING_STEP_MS);
    (step, std::time::Duration::from_millis(wait_ms))
}

/// Indicador de carga discreto (anillo de 8 puntos a 8 pasos/s). Con el movimiento apagado
/// queda estático y no programa ningún repintado.
pub fn loading(ui: &mut egui::Ui) {
    loading_with_motion(ui, style::motion_enabled());
}

fn loading_with_motion(ui: &mut egui::Ui, animated: bool) {
    let size = ui.text_style_height(&egui::TextStyle::Body).max(16.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let step = if animated {
        let time = ui.input(|i| i.time);
        let (step, wait) = loading_step_and_wait(time);
        ui.ctx().request_repaint_after(wait);
        step
    } else {
        0
    };
    let center = rect.center();
    let ring_r = size * 0.35;
    let dot_r = (size * 0.105).max(1.4);
    let painter = ui.painter();
    let accent = style::accent();
    let dim = style::TEXT_DIM;
    let base = dim.gamma_multiply(0.35);
    for i in 0..LOADING_STEPS {
        let angle = -std::f32::consts::FRAC_PI_2
            + (i as f32) * (std::f32::consts::TAU / LOADING_STEPS as f32);
        let pos = center + egui::vec2(angle.cos(), angle.sin()) * ring_r;
        let trail = (step + LOADING_STEPS - i) % LOADING_STEPS;
        let color = match trail {
            0 => accent,
            1 => lerp_color(dim, accent, 0.7),
            2 => lerp_color(dim, accent, 0.35),
            _ => base,
        };
        painter.circle_filled(pos, dot_r, color);
    }
}

/// Resultado de pulsar una tarjeta.
pub enum CardClick {
    None,
    Open,
    Secondary,
}

pub struct CardData<'a> {
    pub thumb: &'a str,
    pub kind: ImgKind,
    pub title: &'a str,
    pub line1: &'a str,
    pub line2: &'a str,
    pub badge: Option<String>,
    pub corner: Option<String>,
    pub live: bool,
    /// Avatar del canal (URL, nombre) junto al título; sólo en directos.
    pub avatar: Option<(&'a str, &'a str)>,
    /// Parte ya vista (0–1) de un vídeo, dibujada como barra bajo la miniatura.
    pub progress: Option<f32>,
    /// Muestra una estrella pequeña junto a `line1` (canales favoritos en Siguiendo).
    pub favorite: bool,
    /// Etiquetas del directo (las `tags` de Twitch), como píldoras bajo la categoría.
    pub tags: &'a [String],
}

/// Desplazamiento de la miniatura al pasar el ratón (deja ver el color de acento detrás).
const LIFT: f32 = 5.0;

/// Tarjeta con miniatura 16:9 (directos, vídeos y clips). Clic = abrir; clic derecho/central =
/// acción secundaria (p. ej. añadir al mosaico).
pub fn card(ui: &mut egui::Ui, images: &mut ImageCache, width: f32, d: &CardData<'_>) -> CardClick {
    let mut click = CardClick::None;
    ui.vertical(|ui| {
        ui.set_width(width);
        let h = (width * 9.0 / 16.0).round();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, h), Sense::click());
        let t = ui.ctx().animate_bool_with_time(
            resp.id.with("lift"),
            resp.hovered(),
            style::motion(0.12),
        );
        if ui.is_rect_visible(rect) {
            paint_lifted_thumb(ui, images, rect, t, d);
        }
        ui.add_space(4.0);
        let title_color = if t > 0.5 {
            style::accent_soft()
        } else {
            style::TEXT
        };
        let info = ui.horizontal_top(|ui| {
            if let Some((url, name)) = d.avatar {
                avatar(ui, images, url, name, 34.0);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(
                    egui::Label::new(
                        RichText::new(d.title)
                            .family(style::bold())
                            .color(title_color),
                    )
                    .truncate(),
                );
                if !d.line1.is_empty() {
                    if d.favorite {
                        let mut job = egui::text::LayoutJob::default();
                        job.append(
                            "★ ",
                            0.0,
                            egui::TextFormat::simple(egui::FontId::proportional(12.0), style::WARN),
                        );
                        job.append(
                            d.line1,
                            0.0,
                            egui::TextFormat::simple(
                                egui::FontId::proportional(13.0),
                                style::TEXT_DIM,
                            ),
                        );
                        ui.add(egui::Label::new(job).truncate());
                    } else {
                        ui.add(egui::Label::new(dim(d.line1).size(13.0)).truncate());
                    }
                }
                if !d.line2.is_empty() {
                    ui.add(egui::Label::new(faint(d.line2).size(12.0)).truncate());
                }
                if !d.tags.is_empty() {
                    card_tags(ui, d.tags, ui.available_width().min(width));
                }
            });
        });
        let info = ui.interact(info.response.rect, resp.id.with("info"), Sense::click());
        if resp.clicked() || info.clicked() {
            click = CardClick::Open;
        }
        if resp.secondary_clicked() || resp.middle_clicked() || info.secondary_clicked() {
            click = CardClick::Secondary;
        }
        resp.on_hover_text(if d.live {
            "Clic: ver · Clic derecho: añadir al mosaico"
        } else {
            "Clic: abrir"
        });
    });
    click
}

/// Etiquetas del directo bajo la categoría: como mucho 3, sin salirse del ancho de la tarjeta.
fn card_tags(ui: &mut egui::Ui, tags: &[String], max_w: f32) {
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(max_w, 17.0), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    let font = style::bold_font(10.5);
    let mut x = rect.left();
    for tag in tags.iter().take(3) {
        let galley = painter.layout_no_wrap(tag.clone(), font.clone(), style::TEXT_DIM);
        let pill_w = galley.size().x + 12.0;
        let w = pill_w.min(rect.right() - x);
        if w < 34.0 {
            break;
        }
        let pill = egui::Rect::from_min_size(egui::pos2(x, rect.top() + 0.5), egui::vec2(w, 16.0));
        painter.rect_filled(pill, CornerRadius::same(style::R_TAG), style::panel_hi());
        painter
            .with_clip_rect(pill.shrink2(egui::vec2(5.0, 0.0)))
            .galley(
                egui::pos2(
                    pill.left() + 6.0,
                    (pill.center().y - galley.size().y / 2.0).round(),
                ),
                galley,
                style::TEXT_DIM,
            );
        x = pill.right() + 4.0;
        if rect.right() - x < 40.0 {
            break;
        }
    }
}

/// Dibuja `add` en una columna de como mucho `max_w` px, centrada en el ancho disponible.
/// Se llama dentro de cada `ScrollArea` para que la barra de scroll quede en el borde de la
/// ventana y no en el del contenido.
pub fn centered(ui: &mut egui::Ui, max_w: f32, add: impl FnOnce(&mut egui::Ui)) {
    let avail = ui.available_width();
    let width = avail.min(max_w);
    let left = ((avail - width) / 2.0).max(0.0);
    let spacing = ui.spacing().item_spacing.x;
    ui.horizontal_top(|ui| {
        // Aquí, sin separación: el margen izquierdo tiene que ser exactamente el del centrado.
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(left);
        ui.vertical(|ui| {
            // Lo de dentro conserva la separación normal entre widgets.
            ui.spacing_mut().item_spacing.x = spacing;
            ui.set_width(width);
            add(ui);
        });
    });
}

fn paint_lifted_thumb(
    ui: &egui::Ui,
    images: &mut ImageCache,
    rect: egui::Rect,
    t: f32,
    d: &CardData<'_>,
) {
    let painter = ui.painter();
    let radius = CornerRadius::same(style::R_CARD);
    if t > 0.0 {
        painter.rect_filled(rect, radius, style::accent().gamma_multiply(t));
    }
    let thumb = rect.translate(egui::vec2(LIFT * t, -LIFT * t));
    let tex = images.get(d.thumb, d.kind).map(|(tex, _)| tex);
    // Cargando, o sin miniatura (p. ej. un VOD que aún se está emitiendo): recuadro con «▶».
    paint_fading(
        ui,
        tex,
        d.thumb,
        thumb,
        radius,
        style::motion(IMG_FADE_SECS),
        |p| {
            p.rect_filled(thumb, radius, style::panel_hi());
            p.text(
                thumb.center(),
                egui::Align2::CENTER_CENTER,
                "▶",
                egui::FontId::proportional(28.0),
                style::TEXT_FAINT,
            );
        },
    );
    if let Some(frac) = d.progress {
        let bar = egui::Rect::from_min_max(
            egui::pos2(thumb.left(), thumb.bottom() - 4.0),
            thumb.right_bottom(),
        );
        let bottom = CornerRadius {
            nw: 0,
            ne: 0,
            sw: style::R_CARD,
            se: style::R_CARD,
        };
        painter.rect_filled(bar, bottom, Color32::from_black_alpha(160));
        let done = egui::Rect::from_min_max(
            bar.min,
            egui::pos2(bar.left() + bar.width() * frac, bar.bottom()),
        );
        painter.rect_filled(done, CornerRadius { se: 0, ..bottom }, style::accent());
    }
    if let Some(b) = &d.badge {
        let bg = if d.live {
            style::LIVE
        } else {
            Color32::from_black_alpha(190)
        };
        overlay_tag(
            painter,
            thumb.left_top() + egui::vec2(8.0, 8.0),
            b,
            bg,
            None,
            false,
        );
    }
    if let Some(c) = &d.corner {
        overlay_tag(
            painter,
            thumb.left_bottom() + egui::vec2(8.0, -8.0),
            c,
            Color32::from_black_alpha(185),
            d.live.then_some(style::LIVE),
            true,
        );
    }
}

/// Etiqueta pintada sobre una miniatura; `dot` añade delante un punto de ese color y
/// `from_bottom` la ancla por su borde inferior.
fn overlay_tag(
    painter: &egui::Painter,
    pos: egui::Pos2,
    text: &str,
    bg: Color32,
    dot: Option<Color32>,
    from_bottom: bool,
) {
    let galley = painter.layout_no_wrap(text.to_string(), style::bold_font(11.0), Color32::WHITE);
    let dot_w = if dot.is_some() { 10.0 } else { 0.0 };
    let size = galley.size() + egui::vec2(10.0 + dot_w, 4.0);
    let min = if from_bottom {
        pos - egui::vec2(0.0, size.y)
    } else {
        pos
    };
    let rect = egui::Rect::from_min_size(min, size);
    painter.rect_filled(rect, style::R_TAG, bg);
    if let Some(color) = dot {
        painter.circle_filled(rect.left_center() + egui::vec2(8.0, 0.0), 3.0, color);
    }
    painter.galley(
        rect.min + egui::vec2(5.0 + dot_w, 2.0),
        galley,
        Color32::WHITE,
    );
}

/// Carátula de categoría (3:4) con el mismo efecto al pasar el ratón.
pub fn box_art(
    ui: &mut egui::Ui,
    images: &mut ImageCache,
    url: &str,
    name: &str,
    width: f32,
) -> bool {
    let mut clicked = false;
    ui.vertical(|ui| {
        ui.set_width(width);
        let size = egui::vec2(width, (width * 4.0 / 3.0).round());
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let t = ui.ctx().animate_bool_with_time(
            resp.id.with("lift"),
            resp.hovered(),
            style::motion(0.12),
        );
        if ui.is_rect_visible(rect) {
            let radius = CornerRadius::same(style::R_CARD);
            if t > 0.0 {
                ui.painter()
                    .rect_filled(rect, radius, style::accent().gamma_multiply(t));
            }
            let art = rect.translate(egui::vec2(LIFT * t, -LIFT * t));
            let tex = images.get(url, ImgKind::BoxArt).map(|(tex, _)| tex);
            paint_fading(
                ui,
                tex,
                url,
                art,
                radius,
                style::motion(IMG_FADE_SECS),
                |p| {
                    p.rect_filled(art, radius, style::panel_hi());
                },
            );
        }
        ui.add_space(2.0);
        let color = if t > 0.5 {
            style::accent_soft()
        } else {
            style::TEXT
        };
        let label = ui.add(
            egui::Label::new(RichText::new(name).family(style::bold()).color(color))
                .truncate()
                .sense(Sense::click()),
        );
        clicked = resp.clicked() || label.clicked();
    });
    clicked
}

/// Separación horizontal entre celdas de una rejilla.
pub(super) const GRID_GAP: f32 = 16.0;

/// Calcula `(columnas, ancho_por_tarjeta)` para repartir tarjetas en `avail` con separación
/// `gap`, sin pasar de `max_cols` columnas (`usize::MAX` para no limitar).
fn grid_layout(avail: f32, min_width: f32, gap: f32, max_cols: usize) -> (usize, f32) {
    let fit = ((avail + gap) / (min_width + gap)).floor().max(1.0) as usize;
    let cols = fit.min(max_cols.max(1));
    let width = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor();
    (cols, width)
}

fn grid_rows(
    ui: &mut egui::Ui,
    cols: usize,
    width: f32,
    gap: f32,
    count: usize,
    mut item: impl FnMut(&mut egui::Ui, usize, f32),
) {
    let mut i = 0;
    while i < count {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for _ in 0..cols {
                if i >= count {
                    break;
                }
                item(ui, i, width);
                i += 1;
            }
        });
        ui.add_space(14.0);
    }
}

/// Reparte `count` elementos en una cuadrícula de columnas del ancho disponible, sin pasar de
/// `max_cols` columnas (`usize::MAX` para no limitar).
pub fn grid(
    ui: &mut egui::Ui,
    min_width: f32,
    max_cols: usize,
    count: usize,
    item: impl FnMut(&mut egui::Ui, usize, f32),
) {
    let (cols, width) = grid_layout(ui.available_width(), min_width, GRID_GAP, max_cols);
    grid_rows(ui, cols, width, GRID_GAP, count, item);
}

/// Columnas y ancho de celda que usaría una [`grid`] con `avail` px de contenido.
pub fn grid_geometry(avail: f32, min_width: f32, max_cols: usize) -> (usize, f32) {
    grid_layout(avail, min_width, GRID_GAP, max_cols)
}

/// Rejilla truncada a una fila por defecto; si hay más elementos (hasta `max_expanded`),
/// muestra debajo un separador centrado con «Mostrar más ▾» / «Mostrar menos ▴».
pub fn expandable_grid(
    ui: &mut egui::Ui,
    min_width: f32,
    max_cols: usize,
    total: usize,
    max_expanded: usize,
    expanded: &mut bool,
    item: impl FnMut(&mut egui::Ui, usize, f32),
) {
    expandable_grid_rows(
        ui,
        min_width,
        max_cols,
        total,
        max_expanded,
        1,
        "Mostrar más ▾",
        expanded,
        item,
    );
}

/// Como [`expandable_grid`], con `collapsed_rows` filas a la vista cuando está plegada y el
/// texto `more_label` del botón que la despliega.
#[allow(clippy::too_many_arguments)]
pub fn expandable_grid_rows(
    ui: &mut egui::Ui,
    min_width: f32,
    max_cols: usize,
    total: usize,
    max_expanded: usize,
    collapsed_rows: usize,
    more_label: &str,
    expanded: &mut bool,
    item: impl FnMut(&mut egui::Ui, usize, f32),
) {
    let (cols, width) = grid_layout(ui.available_width(), min_width, GRID_GAP, max_cols);
    let capped_total = total.min(max_expanded);
    let collapsed = cols.saturating_mul(collapsed_rows.max(1));
    let shown = if *expanded {
        capped_total
    } else {
        capped_total.min(collapsed)
    };
    grid_rows(ui, cols, width, GRID_GAP, shown, item);
    if capped_total <= collapsed {
        return;
    }
    let label = if *expanded {
        "Mostrar menos ▴"
    } else {
        more_label
    };
    let row = ui.vertical_centered(|ui| {
        ui.add(
            egui::Button::new(
                RichText::new(label)
                    .size(12.5)
                    .family(style::bold())
                    .color(style::accent_soft()),
            )
            .fill(style::bg())
            .stroke(egui::Stroke::new(1.0, style::border()))
            .corner_radius(style::R_CONTROL)
            .min_size(egui::vec2(130.0, 26.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
    });
    let r = row.inner.rect;
    let full = row.response.rect;
    let y = r.center().y;
    let pad_x = 10.0;
    let stroke = egui::Stroke::new(1.0, style::border());
    if r.left() - pad_x > full.left() {
        ui.painter()
            .hline(full.left()..=(r.left() - pad_x), y, stroke);
    }
    if r.right() + pad_x < full.right() {
        ui.painter()
            .hline((r.right() + pad_x)..=full.right(), y, stroke);
    }
    if row.inner.clicked() {
        *expanded = !*expanded;
    }
}

/// Formato "1:02:03" / "02:03".
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::run_ui_once;

    /// Rellenos de rectángulos y colores de texto de un botón de alternar sin el ratón encima.
    fn toggle_paint(on: bool) -> (Vec<Color32>, Vec<Color32>) {
        let ctx = egui::Context::default();
        style::apply(&ctx, &crate::config::Config::default());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add(toggle_button("@", 14.0, on));
        });
        out.textures_delta.clear();
        let mut fills = Vec::new();
        let mut text_colors = Vec::new();
        for clipped in &out.shapes {
            match &clipped.shape {
                egui::Shape::Rect(r) if r.fill != Color32::TRANSPARENT => fills.push(r.fill),
                egui::Shape::Text(t) => text_colors.extend(
                    t.galley
                        .job
                        .sections
                        .iter()
                        .map(|s| t.override_text_color.unwrap_or(s.format.color)),
                ),
                _ => {}
            }
        }
        (fills, text_colors)
    }

    #[test]
    fn toggle_button_on_has_accent_fill_and_white_text_off_has_no_frame() {
        let (fills, texts) = toggle_paint(true);
        assert_eq!(fills, vec![style::accent()], "encendido: fondo de acento");
        assert_eq!(texts, vec![Color32::WHITE], "encendido: texto en blanco");

        let (fills, texts) = toggle_paint(false);
        assert!(fills.is_empty(), "apagado sin ratón: sin fondo ({fills:?})");
        assert_ne!(texts, vec![Color32::WHITE]);
    }

    #[test]
    fn search_field_stays_one_row_tall_in_vertical_layouts() {
        let ctx = egui::Context::default();
        let mut height = 0.0;
        run_ui_once(&ctx, egui::RawInput::default(), |ui| {
            let mut text = String::new();
            let top = ui.cursor().top();
            search_field(ui, &mut text, "🔍", "Buscar", 300.0);
            height = ui.cursor().top() - top;
        });
        // Una fila: interior + márgenes y borde + separación con el siguiente widget.
        assert!(height <= SEARCH_MAX_H + 12.0, "alto {height}");
    }

    #[test]
    fn search_field_text_is_level_with_its_icon() {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            search_field(ui, &mut text, "🔍", "Buscar", 300.0);
        });
        out.textures_delta.clear();
        let center = |wanted: &str| {
            out.shapes
                .iter()
                .find_map(|c| match &c.shape {
                    egui::Shape::Text(t) if t.galley.text() == wanted => {
                        Some(t.pos.y + t.galley.size().y / 2.0)
                    }
                    _ => None,
                })
                .expect("texto pintado")
        };
        let (icon, hint) = (center("🔍"), center("Buscar"));
        assert!((icon - hint).abs() <= 1.0, "icono {icon}, texto {hint}");
    }

    /// Regresión: el campo con marco medía 2 px más que el espacio dado y la barra lateral
    /// (redimensionable) crecía en cada fotograma hasta su máximo.
    #[test]
    fn search_field_never_exceeds_given_width() {
        let ctx = egui::Context::default();
        let mut text = String::from("canal");
        for width in [120.0_f32, 233.0, 300.0] {
            let mut measured = 0.0;
            run_ui_once(&ctx, egui::RawInput::default(), |ui| {
                let r = search_field(ui, &mut text, "#", "nombre", width);
                measured = r.rect.width();
                let outer = ui.min_rect().width();
                assert!(
                    outer <= width + 0.5,
                    "ocupa {outer} con {width} disponibles"
                );
            });
            assert!(measured > 0.0);
        }
    }

    #[test]
    fn clock_format() {
        assert_eq!(clock(0.0), "00:00");
        assert_eq!(clock(65.4), "01:05");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(clock(-5.0), "00:00");
    }

    #[test]
    fn loading_step_and_wait_aligns_to_eight_steps_per_second() {
        use std::time::Duration;

        assert_eq!(loading_step_and_wait(0.0), (0, Duration::from_millis(125)));
        assert_eq!(loading_step_and_wait(0.05), (0, Duration::from_millis(75)));
        assert_eq!(
            loading_step_and_wait(0.125),
            (1, Duration::from_millis(125))
        );
        assert_eq!(
            loading_step_and_wait(0.375),
            (3, Duration::from_millis(125))
        );
        assert_eq!(loading_step_and_wait(0.9), (7, Duration::from_millis(100)));
        assert_eq!(loading_step_and_wait(1.0), (0, Duration::from_millis(125)));
        assert_eq!(
            loading_step_and_wait(10.25),
            (2, Duration::from_millis(125))
        );
    }

    #[test]
    fn loading_step_and_wait_guards_invalid_times_and_zero_wait() {
        use std::time::Duration;

        for bad in [-1.0, -0.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                loading_step_and_wait(bad),
                (0, Duration::from_millis(125)),
                "tiempo inválido {bad:?}"
            );
        }

        let (step, wait) = loading_step_and_wait(0.124_999_9);
        assert_eq!(step, 0);
        assert!(wait >= Duration::from_millis(1), "espera {wait:?}");
        assert!(wait <= Duration::from_millis(125), "espera {wait:?}");

        let (step, wait) = loading_step_and_wait(0.999_999_9);
        assert_eq!(step, 7);
        assert!(wait >= Duration::from_millis(1), "espera {wait:?}");
        assert!(wait <= Duration::from_millis(125), "espera {wait:?}");

        let (step, wait) = loading_step_and_wait(1e300);
        assert!(step < 8);
        assert!(wait >= Duration::from_millis(1) && wait <= Duration::from_millis(125));
    }

    #[test]
    fn loading_requests_stepped_repaint_only_when_motion_enabled() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let input = egui::RawInput {
            time: Some(0.05),
            ..Default::default()
        };
        // Dos fotogramas de calentamiento para que egui estabilice el diseño inicial.
        for _ in 0..2 {
            run_ui_once(&ctx, input.clone(), |ui| {
                loading_with_motion(ui, false);
            });
        }

        let mut out_off = ctx.run_ui(input.clone(), |ui| {
            loading_with_motion(ui, false);
        });
        out_off.textures_delta.clear();
        let delay_off = out_off
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        assert_eq!(
            delay_off,
            Duration::MAX,
            "con movimiento apagado no debe programar ningún repintado"
        );

        let mut out_on = ctx.run_ui(input, |ui| {
            loading_with_motion(ui, true);
        });
        out_on.textures_delta.clear();
        let delay_on = out_on
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        assert_eq!(
            delay_on,
            Duration::from_millis(75),
            "con movimiento encendido debe pedir repintado al siguiente paso"
        );
    }

    #[test]
    fn disabled_motion_transitions_instantly_without_repaints() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_hover_transition");
        let dur = style::motion_duration(false, 0.12);
        let mut t = -1.0;

        // Estabilizar estado inicial (no hover).
        for step in 0..3 {
            let input = egui::RawInput {
                time: Some(step as f64 * 0.1),
                ..Default::default()
            };
            run_ui_once(&ctx, input, |ui| {
                t = ui.ctx().animate_bool_with_time(id, false, dur);
            });
        }
        assert_eq!(t, 0.0);

        // Activar hover con movimiento apagado: salta a 1.0 al instante y no programa repintado.
        let input = egui::RawInput {
            time: Some(0.4),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            t = ui.ctx().animate_bool_with_time(id, true, dur);
        });
        out.textures_delta.clear();
        assert_eq!(t, 1.0, "debe cambiar al instante sin interpolación");
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        assert_eq!(
            delay,
            Duration::MAX,
            "con duración 0 no debe programar repintados extra"
        );
    }

    #[test]
    fn tab_underline_duration_decides_none_snap_or_slide() {
        assert_eq!(tab_underline_duration(false, false, true), None);
        assert_eq!(tab_underline_duration(true, false, true), None);
        assert_eq!(tab_underline_duration(false, false, false), None);
        assert_eq!(tab_underline_duration(true, false, false), None);
        assert_eq!(tab_underline_duration(false, true, true), Some(0.0));
        assert_eq!(tab_underline_duration(false, true, false), Some(0.0));
        assert_eq!(
            tab_underline_duration(true, true, true),
            Some(TAB_UNDERLINE_SECS)
        );
        assert_eq!(tab_underline_duration(true, true, false), Some(0.0));
    }

    #[test]
    fn tab_group_slides_between_tabs_snaps_after_none_and_stops_repainting() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let group_id = egui::Id::unique("test_tab_group_slide");
        let a = TabUnderline {
            left: 10.0,
            right: 60.0,
            y: 30.0,
        };
        let b = TabUnderline {
            left: 80.0,
            right: 150.0,
            y: 30.0,
        };

        let run_at = |time: f64, origin: f32, sel: Option<TabUnderline>, motion: bool| {
            let input = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let mut g = TabGroup::new(group_id);
                g.origin = origin;
                g.selected = sel;
                g.finish_with_motion(ui, motion);
            });
            out.textures_delta.clear();
            let line = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::LineSegment { points, .. } => Some((points[0].x, points[1].x)),
                _ => None,
            });
            let delay = out
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .expect("viewport raíz")
                .repaint_delay;
            (line, delay)
        };
        let run =
            |time: f64, sel: Option<TabUnderline>, motion: bool| run_at(time, 0.0, sel, motion);

        // Calentamiento inicial sin selección para estabilizar egui.
        let _ = run(0.0, None, true);
        let _ = run(0.05, None, true);

        // Primera selección desde «sin selección»: aparece al instante sin deslizarse ni repintar.
        let (line, delay) = run(0.1, Some(a), true);
        assert_eq!(line, Some((10.0, 60.0)));
        assert_eq!(delay, Duration::MAX);

        // Cambio de pestaña A -> B con movimiento: arranca la interpolación y pide repintado.
        let (line, delay) = run(0.5, Some(b), true);
        assert!(line.is_some());
        assert!(
            delay < Duration::MAX,
            "debe repintar durante el deslizamiento"
        );

        // A mitad de los 180 ms (90 ms): debe estar entre A y B.
        let (line, _) = run(0.59, Some(b), true);
        let (l, r) = line.expect("subrayado visible a mitad de la transición");
        assert!(
            l > 10.0 && l < 80.0,
            "left intermedio esperado, obtenido {l}"
        );
        assert!(
            r > 60.0 && r < 150.0,
            "right intermedio esperado, obtenido {r}"
        );

        // Pasados los 180 ms: llega a B. egui da dos repintados por cada `request_repaint()`,
        // así que el fotograma siguiente ya no programa ninguno.
        let (line, _) = run(0.75, Some(b), true);
        assert_eq!(line, Some((80.0, 150.0)));
        let (line, delay) = run(0.76, Some(b), true);
        assert_eq!(line, Some((80.0, 150.0)));
        assert_eq!(delay, Duration::MAX);

        // Sin selección (p. ej. navegar a Ajustes): no pinta subrayado ni repinta.
        let (line, delay) = run(1.0, None, true);
        assert_eq!(line, None);
        assert_eq!(delay, Duration::MAX);

        // Volver a A tras «sin selección»: salta directamente a A sin deslizarse desde B.
        let (line, delay) = run(1.2, Some(a), true);
        assert_eq!(line, Some((10.0, 60.0)));
        assert_eq!(delay, Duration::MAX);

        // Con movimiento apagado: cambiar a B salta al instante sin repintar.
        let (line, delay) = run(1.5, Some(b), false);
        assert_eq!(line, Some((80.0, 150.0)));
        assert_eq!(delay, Duration::MAX);

        // La fila entera se mueve (panel redimensionado) con la misma pestaña: sigue a la
        // fila sin deslizarse ni repintar.
        let (line, delay) = run_at(1.8, 200.0, Some(b), true);
        assert_eq!(line, Some((280.0, 350.0)));
        assert_eq!(delay, Duration::MAX);

        // Un pase sin dibujar la fila (barra superior oculta en pantalla completa) y vuelta con
        // otra pestaña: aparece en su sitio, sin deslizarse desde B.
        let mut out = ctx.run_ui(
            egui::RawInput {
                time: Some(2.0),
                ..Default::default()
            },
            |_| {},
        );
        out.textures_delta.clear();
        let (line, delay) = run_at(2.2, 200.0, Some(a), true);
        assert_eq!(line, Some((210.0, 260.0)));
        assert_eq!(delay, Duration::MAX);
    }

    #[test]
    fn tab_prev_selection_only_counts_the_immediately_previous_pass() {
        assert!(!tab_had_prev_selection(None, 5));
        assert!(!tab_had_prev_selection(Some((4, false)), 5));
        assert!(tab_had_prev_selection(Some((4, true)), 5));
        assert!(!tab_had_prev_selection(Some((3, true)), 5));
        assert!(!tab_had_prev_selection(Some((5, true)), 5));
        assert!(!tab_had_prev_selection(Some((u64::MAX, true)), 0));
    }

    /// Un fotograma sin ventana pintando `tex` para `url`: opacidad y espera de repintado.
    fn fade_frame(
        ctx: &egui::Context,
        time: f64,
        url: &str,
        tex: Option<egui::TextureId>,
        dur: f32,
    ) -> (f32, std::time::Duration) {
        let input = egui::RawInput {
            time: Some(time),
            ..Default::default()
        };
        let mut t = -1.0;
        let mut out = ctx.run_ui(input, |ui| {
            let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(40.0, 40.0));
            t = paint_fading(ui, tex, url, rect, CornerRadius::ZERO, dur, |p| {
                p.rect_filled(rect, 0, style::panel_hi());
            });
        });
        out.textures_delta.clear();
        let delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("viewport raíz")
            .repaint_delay;
        (t, delay)
    }

    fn test_texture(ctx: &egui::Context) -> egui::TextureHandle {
        ctx.load_texture(
            "img_fade_test",
            egui::ColorImage::filled([1, 1], Color32::WHITE),
            egui::TextureOptions::default(),
        )
    }

    #[test]
    fn cached_image_appears_opaque_without_scheduling_repaints() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let tex = test_texture(&ctx);
        // Calentamiento: un `Context` nuevo repinta sus primeros fotogramas por sí mismo.
        fade_frame(&ctx, 0.0, "warmup", None, IMG_FADE_SECS);
        fade_frame(&ctx, 0.05, "warmup", None, IMG_FADE_SECS);

        // La primera vez que se pide ya está en caché: opaca y sin repintados.
        let cached = Some(tex.id());
        let url = "https://img.test/cached.png";
        assert_eq!(
            fade_frame(&ctx, 0.5, url, cached, IMG_FADE_SECS),
            (1.0, Duration::MAX)
        );
        assert_eq!(
            fade_frame(&ctx, 0.6, url, cached, IMG_FADE_SECS),
            (1.0, Duration::MAX)
        );
    }

    #[test]
    fn freshly_loaded_image_repaints_for_at_most_150_ms_then_stops() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let tex = test_texture(&ctx);
        let url = "https://img.test/fresh.png";
        // Mientras carga: sólo el recuadro, opacidad 0 y ningún repintado.
        fade_frame(&ctx, 0.0, url, None, IMG_FADE_SECS);
        fade_frame(&ctx, 0.05, url, None, IMG_FADE_SECS);
        assert_eq!(
            fade_frame(&ctx, 0.5, url, None, IMG_FADE_SECS),
            (0.0, Duration::MAX)
        );

        // Llega la imagen y se pinta a 60 fps hasta que deja de pedir repintados.
        let start = 1.0;
        let dt = 1.0 / 60.0;
        let mut last = 0.0;
        let mut repainting_until = None;
        for frame in 0..60 {
            let time = start + frame as f64 * dt;
            let (t, delay) = fade_frame(&ctx, time, url, Some(tex.id()), IMG_FADE_SECS);
            assert!(t >= last, "el fundido no debe retroceder ({last} → {t})");
            last = t;
            if delay == Duration::MAX {
                repainting_until = Some(time - start);
                break;
            }
        }
        let stopped_after = repainting_until.expect("debe dejar de repintar");
        assert_eq!(last, 1.0);
        // 150 ms de fundido más el fotograma de cortesía que egui añade a cada petición.
        assert!(
            stopped_after <= f64::from(IMG_FADE_SECS) + 2.0 * dt + 1e-9,
            "repintó durante {stopped_after} s"
        );
        assert_eq!(
            fade_frame(&ctx, 3.0, url, Some(tex.id()), IMG_FADE_SECS),
            (1.0, Duration::MAX)
        );

        // Si se expulsa de la caché y vuelve a cargar, se funde otra vez.
        fade_frame(&ctx, 4.0, url, None, IMG_FADE_SECS);
        let (t, delay) = fade_frame(&ctx, 4.5, url, Some(tex.id()), IMG_FADE_SECS);
        assert!(t < 1.0);
        assert_eq!(delay, Duration::ZERO);
    }

    #[test]
    fn freshly_loaded_image_is_instant_without_motion() {
        use std::time::Duration;

        let ctx = egui::Context::default();
        let tex = test_texture(&ctx);
        let url = "https://img.test/no-motion.png";
        let dur = style::motion_duration(false, IMG_FADE_SECS);
        fade_frame(&ctx, 0.0, url, None, dur);
        fade_frame(&ctx, 0.05, url, None, dur);
        assert_eq!(fade_frame(&ctx, 0.5, url, None, dur), (0.0, Duration::MAX));
        assert_eq!(
            fade_frame(&ctx, 1.0, url, Some(tex.id()), dur),
            (1.0, Duration::MAX)
        );
    }

    #[test]
    fn grid_layout_caps_columns_and_fits_the_center_width() {
        let gap = 16.0;
        // A 2000 px: 6 tarjetas de 320 y 12 portadas de 152, como Twitch.
        assert_eq!(grid_layout(2000.0, 280.0, gap, 6), (6, 320.0));
        assert_eq!(grid_layout(2000.0, 150.0, gap, 12), (12, 152.0));
        // Los vídeos (mínimo 260) no pasan de 6 aunque quepan 7.
        assert_eq!(grid_layout(2000.0, 260.0, gap, 6), (6, 320.0));
        for (avail, cols) in [
            (1760.0, 6),
            (1464.0, 5),
            (1168.0, 4),
            (872.0, 3),
            (576.0, 2),
            (575.0, 1),
        ] {
            assert_eq!(grid_layout(avail, 280.0, gap, 6).0, cols, "con {avail}");
        }
        assert_eq!(grid_layout(1976.0, 150.0, gap, 12).0, 12);
        assert_eq!(grid_layout(1975.0, 150.0, gap, 12).0, 11);
    }

    #[test]
    fn grid_layout_on_narrow_windows_and_without_cap() {
        assert_eq!(grid_layout(600.0, 280.0, 16.0, 6), (2, 292.0));
        assert_eq!(grid_layout(100.0, 280.0, 16.0, 6), (1, 100.0));
        // Sin tope, como la página de canal, manda el ancho mínimo.
        assert_eq!(grid_layout(2278.0, 260.0, 16.0, usize::MAX), (8, 270.0));
    }
}
