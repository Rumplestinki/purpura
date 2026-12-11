//! Tema visual, tipografía y fuentes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};

use crate::config::Config;

/// Colores que cambian con el tema: superficies (normal u OLED) y acento elegido.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    // Superficies, de la más profunda a la más elevada.
    pub bg: Color32,
    pub panel: Color32,
    pub surface: Color32,
    pub panel_hi: Color32,
    pub hover: Color32,
    pub input_bg: Color32,
    pub border: Color32,
    pub border_hi: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub accent_dim: Color32,
    pub highlight_bg: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Superficies del tema normal y del OLED (negro puro: las pantallas OLED apagan esos píxeles).
const SURFACES: [[Color32; 8]; 2] = [
    [
        rgb(11, 11, 16),
        rgb(18, 18, 25),
        rgb(25, 25, 34),
        rgb(33, 32, 45),
        rgb(45, 43, 61),
        rgb(15, 15, 21),
        rgb(42, 40, 56),
        rgb(66, 62, 88),
    ],
    [
        rgb(0, 0, 0),
        rgb(8, 8, 11),
        rgb(15, 15, 20),
        rgb(25, 24, 33),
        rgb(38, 36, 50),
        rgb(5, 5, 8),
        rgb(32, 30, 42),
        rgb(56, 52, 74),
    ],
];

/// Colores de acento disponibles: (clave en la configuración, nombre, color).
pub const ACCENTS: [(&str, &str, Color32); 6] = [
    ("violeta", "Violeta", rgb(139, 92, 246)),
    ("azul", "Azul", rgb(59, 130, 246)),
    ("turquesa", "Turquesa", rgb(20, 184, 166)),
    ("verde", "Verde", rgb(34, 197, 94)),
    ("naranja", "Naranja", rgb(249, 115, 22)),
    ("rosa", "Rosa", rgb(236, 72, 153)),
];

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

impl Palette {
    pub fn new(accent_key: &str, oled: bool) -> Self {
        let s = SURFACES[usize::from(oled)];
        let accent = ACCENTS
            .iter()
            .find(|(k, _, _)| *k == accent_key)
            .map_or(ACCENTS[0].2, |(_, _, c)| *c);
        Self {
            bg: s[0],
            panel: s[1],
            surface: s[2],
            panel_hi: s[3],
            hover: s[4],
            input_bg: s[5],
            border: s[6],
            border_hi: s[7],
            accent,
            // Versión clara para texto sobre fondo oscuro y oscura para rellenos.
            accent_soft: mix(accent, Color32::WHITE, 0.35),
            accent_dim: mix(accent, Color32::BLACK, 0.54),
            highlight_bg: mix(accent, s[0], 0.72),
        }
    }
}

static PALETTE: RwLock<Option<Palette>> = RwLock::new(None);
static MOTION: AtomicBool = AtomicBool::new(true);

/// Duración base de las transiciones de egui cuando las animaciones están activas.
const ANIMATION_TIME: f32 = 0.1;

/// Decide si las animaciones están efectivas según la configuración, Windows y si la ventana
/// está minimizada u oculta en la bandeja.
pub fn effective_motion(cfg_animations: bool, system_animations: bool, paused: bool) -> bool {
    cfg_animations && system_animations && !paused
}

/// Versión pura de `motion` para calcular la duración según un estado concreto.
pub fn motion_duration(enabled: bool, secs: f32) -> f32 {
    if enabled { secs } else { 0.0 }
}

/// Indica si las animaciones de la interfaz están activas en este fotograma.
pub fn motion_enabled() -> bool {
    MOTION.load(Ordering::Relaxed)
}

/// Devuelve `secs` si el movimiento está activo o `0.0` si está apagado.
pub fn motion(secs: f32) -> f32 {
    motion_duration(motion_enabled(), secs)
}

/// Ajusta `animation_time` en `ctx` únicamente si difiere del estado deseado, evitando mutar
/// el estilo global de forma redundante en cada fotograma.
fn sync_context_motion(ctx: &egui::Context, enabled: bool) {
    let target = motion_duration(enabled, ANIMATION_TIME);
    if ctx.global_style().animation_time != target {
        ctx.global_style_mut(|s| {
            s.animation_time = target;
        });
    }
}

/// Actualiza el indicador global de movimiento y el `animation_time` del contexto.
pub fn set_motion(ctx: &egui::Context, enabled: bool) {
    MOTION.store(enabled, Ordering::Relaxed);
    sync_context_motion(ctx, enabled);
}

pub fn palette() -> Palette {
    PALETTE
        .read()
        .ok()
        .and_then(|p| *p)
        .unwrap_or_else(|| Palette::new("violeta", false))
}

pub fn bg() -> Color32 {
    palette().bg
}
pub fn panel() -> Color32 {
    palette().panel
}
pub fn surface() -> Color32 {
    palette().surface
}
pub fn panel_hi() -> Color32 {
    palette().panel_hi
}
pub fn hover() -> Color32 {
    palette().hover
}
pub fn input_bg() -> Color32 {
    palette().input_bg
}
pub fn border() -> Color32 {
    palette().border
}
pub fn border_hi() -> Color32 {
    palette().border_hi
}
pub fn accent() -> Color32 {
    palette().accent
}
pub fn accent_soft() -> Color32 {
    palette().accent_soft
}
pub fn accent_dim() -> Color32 {
    palette().accent_dim
}
pub fn highlight_bg() -> Color32 {
    palette().highlight_bg
}

/// Aplica el tema de la configuración (acento y OLED) a toda la interfaz.
pub fn apply_theme(ctx: &egui::Context, cfg: &Config) {
    if let Ok(mut p) = PALETTE.write() {
        *p = Some(Palette::new(&cfg.accent, cfg.oled));
    }
    ctx.set_visuals(visuals());
}

pub const TEXT: Color32 = Color32::from_rgb(237, 236, 245);
pub const TEXT_DIM: Color32 = Color32::from_rgb(158, 157, 178);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(112, 111, 132);

/// Morado claro de los enlaces del chat, como el de Twitch en tema oscuro (`#BF94FF`).
pub const LINK: Color32 = Color32::from_rgb(0xBF, 0x94, 0xFF);

pub const LIVE: Color32 = Color32::from_rgb(235, 64, 72);
pub const OK: Color32 = Color32::from_rgb(52, 199, 112);
pub const WARN: Color32 = Color32::from_rgb(240, 180, 60);
pub const MENTION_BG: Color32 = Color32::from_rgb(70, 30, 40);

/// Radios de esquina: tarjetas y grupos, controles, etiquetas pequeñas.
pub const R_CARD: u8 = 10;
pub const R_CONTROL: u8 = 8;
pub const R_TAG: u8 = 5;

/// Ancho máximo del contenido de las páginas de navegación: 6 tarjetas de 320 px con 16 de
/// separación, como Twitch en una ventana de 2560. Si no cabe, manda el ancho disponible.
pub const CONTENT_MAX_W: f32 = 2000.0;

const SEMIBOLD: &str = "semibold";

/// Fuente seminegrita (Segoe UI Semibold) para títulos y nombres.
pub fn bold() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}

pub fn bold_font(size: f32) -> FontId {
    FontId::new(size, bold())
}

pub fn apply(ctx: &egui::Context, cfg: &Config) {
    ctx.set_fonts(fonts());
    ctx.add_glyph_rasterizer(crate::emoji::rasterizer());
    apply_theme(ctx, cfg);
    ctx.global_style_mut(|s| {
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, bold_font(20.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.menu_margin = egui::Margin::same(6);
        s.spacing.slider_rail_height = 4.0;
        // Transiciones cortas: sólo repintan mientras duran.
        s.animation_time = motion_duration(motion_enabled(), ANIMATION_TIME);
    });
    ctx.set_zoom_factor(cfg.ui_scale);
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.panel_fill = panel();
    v.window_fill = surface();
    v.window_stroke = Stroke::new(1.0, border());
    v.window_corner_radius = CornerRadius::same(R_CARD);
    v.menu_corner_radius = CornerRadius::same(R_CONTROL);
    v.window_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };
    v.popup_shadow = egui::Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(100),
    };
    v.extreme_bg_color = input_bg();
    v.text_edit_bg_color = Some(input_bg());
    v.faint_bg_color = panel_hi();
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = accent_soft();
    v.selection.bg_fill = accent_dim();
    v.selection.stroke = Stroke::new(1.0, accent_soft());
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;

    let w = &mut v.widgets;
    let radius = CornerRadius::same(R_CONTROL);
    w.noninteractive.bg_stroke = Stroke::new(1.0, border());
    w.noninteractive.corner_radius = radius;
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);

    w.inactive.bg_fill = panel_hi();
    w.inactive.weak_bg_fill = panel_hi();
    w.inactive.bg_stroke = Stroke::new(1.0, border());
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = radius;

    w.hovered.bg_fill = hover();
    w.hovered.weak_bg_fill = hover();
    w.hovered.bg_stroke = Stroke::new(1.0, border_hi());
    w.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = accent_dim();
    w.active.weak_bg_fill = accent_dim();
    w.active.bg_stroke = Stroke::new(1.0, accent());
    w.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    w.open.bg_fill = hover();
    w.open.weak_bg_fill = hover();
    w.open.bg_stroke = Stroke::new(1.0, border_hi());
    w.open.corner_radius = radius;
    v
}

fn fonts_dir() -> std::path::PathBuf {
    std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("Fonts")
}

/// Proyecta en memoria un archivo de fuentes de Windows en vez de copiarlo: el sistema
/// comparte esas páginas con su caché de archivos y sólo carga las partes que se usan (la
/// fuente de emoji pesa 13 MB y las CJK casi 20). Cada archivo se proyecta una sola vez.
type FontMaps = HashMap<&'static str, Option<&'static [u8]>>;

fn mapped_font(name: &'static str) -> Option<&'static [u8]> {
    static MAPPED: Mutex<Option<FontMaps>> = Mutex::new(None);
    let mut guard = MAPPED.lock().ok()?;
    let cache = guard.get_or_insert_with(HashMap::new);
    *cache
        .entry(name)
        .or_insert_with(|| map_file(&fonts_dir().join(name)))
}

fn map_file(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
    };

    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if len == 0 {
        return None;
    }
    // SAFETY: `file` es un identificador válido durante la llamada; la proyección y la
    // vista mantienen el archivo abierto aunque se cierren los identificadores. La vista
    // (sólo lectura, `len` bytes) no se libera nunca, así que el slice vive lo que el proceso.
    unsafe {
        let mapping = CreateFileMappingW(
            HANDLE(file.as_raw_handle()),
            None,
            PAGE_READONLY,
            0,
            0,
            windows::core::PCWSTR::null(),
        )
        .ok()?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        let _ = CloseHandle(mapping);
        if view.Value.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(view.Value.cast::<u8>(), len))
    }
}

/// Segoe UI (normal y seminegrita) como fuentes principales; de respaldo, símbolos, emoji
/// y CJK (coreano, chino, japonés) para nombres y títulos de todo el mundo.
fn fonts() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let mut add = |key: &str, file: &'static str| -> Option<String> {
        let bytes = mapped_font(file)?;
        defs.font_data
            .insert(key.into(), Arc::new(FontData::from_static(bytes)));
        Some(key.to_string())
    };
    let regular = add("segoe", "segoeui.ttf");
    let semibold = add("segoe-sb", "seguisb.ttf");
    let fallback: Vec<String> = [
        ("segoe-sym", "seguisym.ttf"),
        ("segoe-emoji", "seguiemj.ttf"),
        ("malgun", "malgun.ttf"),
        ("yahei", "msyh.ttc"),
        ("gothic", "msgothic.ttc"),
    ]
    .into_iter()
    .filter_map(|(key, file)| add(key, file))
    .collect();

    let defaults = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let proportional: Vec<String> = regular
        .iter()
        .cloned()
        .chain(defaults.iter().cloned())
        .chain(fallback.iter().cloned())
        .collect();
    let semibold_list: Vec<String> = semibold
        .into_iter()
        .chain(proportional.iter().cloned())
        .collect();
    defs.families.insert(FontFamily::Proportional, proportional);
    defs.families.insert(bold(), semibold_list);
    if let Some(mono) = defs.families.get_mut(&FontFamily::Monospace) {
        mono.extend(fallback);
    }
    defs
}

/// Los colores de nombre muy oscuros se aclaran para que se lean sobre fondo oscuro.
pub fn readable(rgb: [u8; 3]) -> Color32 {
    let [r, g, b] = rgb;
    let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if lum >= 90.0 {
        return Color32::from_rgb(r, g, b);
    }
    let k = 90.0 / lum.max(1.0);
    let lift = |c: u8| ((c as f32 * k).max(c as f32 + 60.0)).min(255.0) as u8;
    Color32::from_rgb(lift(r), lift(g), lift(b))
}

/// Color estable para usuarios sin color elegido.
pub fn name_color(login: &str) -> Color32 {
    const PALETTE: [[u8; 3]; 10] = [
        [255, 99, 99],
        [99, 179, 255],
        [99, 230, 140],
        [255, 170, 80],
        [200, 130, 255],
        [255, 120, 200],
        [80, 220, 220],
        [230, 210, 90],
        [160, 200, 120],
        [255, 140, 120],
    ];
    let h = login
        .bytes()
        .fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let c = PALETTE[(h % PALETTE.len() as u32) as usize];
    Color32::from_rgb(c[0], c[1], c[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::epaint::text::{Fonts, TextOptions};

    #[test]
    fn readable_lifts_dark_user_colors_and_keeps_bright_ones() {
        let dark = readable([12, 8, 30]);
        let lum =
            0.299 * f32::from(dark.r()) + 0.587 * f32::from(dark.g()) + 0.114 * f32::from(dark.b());
        assert!(lum >= 90.0, "un color oscuro debe aclararse (lum={lum})");
        // Los colores ya legibles se dejan tal cual.
        assert_eq!(readable([200, 120, 40]), Color32::from_rgb(200, 120, 40));
    }

    #[test]
    fn maps_system_font_once() {
        let a = mapped_font("segoeui.ttf").expect("Segoe UI existe en Windows");
        let b = mapped_font("segoeui.ttf").expect("segunda vez");
        assert!(std::ptr::eq(a, b), "debe reutilizar la misma proyección");
        // Cabecera TrueType (0x00010000) u OpenType ('OTTO').
        assert!(a.starts_with(&[0, 1, 0, 0]) || a.starts_with(b"OTTO"));
    }

    #[test]
    fn missing_font_is_none() {
        assert!(mapped_font("no-existe-purpura.ttf").is_none());
    }

    /// Lo que se pinta de `text`: ancho y, por glifo visible, posición y píxeles del atlas.
    fn drawn(fonts: &mut Fonts, text: &str, size: f32, ppp: f32) -> (f32, Vec<DrawnGlyph>) {
        let galley = fonts.with_pixels_per_point(ppp).layout_no_wrap(
            text.to_owned(),
            FontId::proportional(size),
            Color32::WHITE,
        );
        let atlas = fonts.image();
        let glyphs = galley.rows[0]
            .glyphs
            .iter()
            .filter(|g| g.uv_rect.max != g.uv_rect.min)
            .map(|g| {
                let (min, max) = (g.uv_rect.min, g.uv_rect.max);
                let pixels = (min[1]..max[1])
                    .flat_map(|y| (min[0]..max[0]).map(move |x| (x, y)))
                    .map(|(x, y)| atlas[(usize::from(x), usize::from(y))])
                    .collect();
                (
                    g.pos.x,
                    g.uv_rect.offset,
                    g.uv_rect.size,
                    g.is_color,
                    pixels,
                )
            })
            .collect();
        (galley.size().x, glyphs)
    }

    type DrawnGlyph = (f32, egui::Vec2, egui::Vec2, bool, Vec<Color32>);

    fn app_fonts() -> Fonts {
        Fonts::new(TextOptions::default(), fonts())
    }

    /// Los iconos de la interfaz que son emoji, tal como los escribe el código.
    const ICONS: [&str; 29] = [
        "🔊", "🔇", "🎧", "🎬", "💬", "🔔", "🔕", "⏪", "⏩", "🔍", "🔒", "👤", "👥", "🌙", "🌐",
        "🔥", "💎", "👑", "🎁", "⚡", "📣", "👋", "💜", "🧹", "⛔", "📋", "🚫", "🔗", "📺",
    ];

    #[test]
    fn icons_with_text_selector_look_as_before_color_emoji() {
        let mut before = app_fonts();
        let mut after = app_fonts().with_glyph_rasterizer(crate::emoji::rasterizer());
        for icon in ICONS {
            let text = format!("{icon}\u{FE0E} 12");
            for (size, ppp) in [(14.0, 1.0), (14.0, 1.5), (32.0, 1.25)] {
                let old = drawn(&mut before, &format!("{icon} 12"), size, ppp);
                let new = drawn(&mut after, &text, size, ppp);
                let colored = drawn(&mut after, icon, size, ppp);
                assert!(
                    colored.1[0].3,
                    "sin selector, {icon} sí saldría en color (si no, la prueba no vale)"
                );
                assert!(!new.1.iter().any(|g| g.3), "{icon} no debe salir en color");
                assert_eq!(new.1.len(), 3, "{icon}: icono y dos cifras");
                assert_eq!(
                    old, new,
                    "{icon} a {size} px (×{ppp}) debe verse como antes"
                );
            }
        }
    }

    #[test]
    fn effective_motion_requires_config_system_and_not_paused() {
        for (cfg_animations, system_animations, paused, want) in [
            (true, true, false, true),
            (false, true, false, false),
            (true, false, false, false),
            (true, true, true, false),
            (false, false, true, false),
        ] {
            assert_eq!(
                effective_motion(cfg_animations, system_animations, paused),
                want,
                "cfg={cfg_animations}, system={system_animations}, paused={paused}"
            );
        }
    }

    #[test]
    fn motion_duration_returns_zero_when_disabled() {
        assert_eq!(motion_duration(true, 0.12), 0.12);
        assert_eq!(motion_duration(false, 0.12), 0.0);
        assert_eq!(motion_duration(true, 0.1), 0.1);
        assert_eq!(motion_duration(false, 0.1), 0.0);
    }

    #[test]
    fn sync_context_motion_updates_animation_time_without_global_races() {
        let ctx = egui::Context::default();
        sync_context_motion(&ctx, true);
        assert_eq!(ctx.global_style().animation_time, 0.1);

        sync_context_motion(&ctx, false);
        assert_eq!(ctx.global_style().animation_time, 0.0);

        // Llamar de nuevo con el mismo estado mantiene el valor.
        sync_context_motion(&ctx, false);
        assert_eq!(ctx.global_style().animation_time, 0.0);

        sync_context_motion(&ctx, true);
        assert_eq!(ctx.global_style().animation_time, 0.1);
    }

    #[test]
    fn set_motion_updates_global_flag_and_context() {
        static MOTION_TEST_LOCK: Mutex<()> = Mutex::new(());
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                MOTION.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let _lock = MOTION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = Restore;
        let ctx = egui::Context::default();

        set_motion(&ctx, false);
        assert!(!motion_enabled());
        assert_eq!(motion(0.12), 0.0);
        assert_eq!(ctx.global_style().animation_time, 0.0);

        set_motion(&ctx, true);
        assert!(motion_enabled());
        assert_eq!(motion(0.12), 0.12);
        assert_eq!(ctx.global_style().animation_time, 0.1);
    }
}
