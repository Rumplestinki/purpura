//! Emojis en color, como en Twitch. egui sólo pinta contornos y no une las secuencias
//! (🐻‍❄️ salía como 🐻 y ❄ en blanco y negro), así que cada grupo con presentación de emoji
//! se dibuja con DirectWrite y Direct2D (Segoe UI Emoji). egui lo guarda en su atlas: se
//! dibuja una vez por grupo, familia y tamaño.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

use eframe::egui::{
    self, Color32, ColorImage, FontPriority, GlyphBitmap, GlyphRasterizer, RasterizedGlyph,
};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_CLUSTER_METRICS, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_LINE_METRICS, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteFontFace,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::core::{BOOL, PCWSTR, w};

const FAMILY: PCWSTR = w!("Segoe UI Emoji");
/// Lado máximo del lienzo: de sobra para el texto más grande de la interfaz.
const MAX_SIDE: i32 = 512;
/// Puntos de código de un grupo en color; la secuencia real más larga (un beso con tonos) tiene 10.
const MAX_CHARS: usize = 10;

/// Para `egui::Context::add_glyph_rasterizer`: pregunta antes que las fuentes y devuelve
/// `None` (se pinta como siempre) para todo lo que no sea un emoji.
pub fn rasterizer() -> GlyphRasterizer {
    GlyphRasterizer::new("purpura::emoji", |request| {
        draw(request.cluster, request.font_size_px)
    })
    .with_priority(FontPriority::Highest)
}

/// Lo que se intenta dibujar en color: lo que Unicode muestra como emoji (UTS #51) con la forma
/// de una secuencia. Los iconos de la interfaz llevan U+FE0E para seguir en blanco y negro;
/// ⚙ ★ ✔ ❤ sin U+FE0F, igual.
fn is_color_cluster(cluster: &str) -> bool {
    egui::has_emoji_presentation(cluster) && is_emoji_sequence(cluster)
}

/// Tecla (1️⃣), bandera o emojis unidos por ZWJ, cada uno con selector o tono como mucho.
/// Cada grupo distinto que se dibuja cuesta unos milisegundos y sitio en el atlas: sin esto,
/// desde el chat se inventan sin fin (etiquetas, uniones o selectores repetidos).
fn is_emoji_sequence(cluster: &str) -> bool {
    if cluster.chars().count() > MAX_CHARS {
        return false;
    }
    if let Some(rest) = cluster.strip_prefix(|c: char| matches!(c, '0'..='9' | '#' | '*')) {
        return matches!(rest, "\u{20E3}" | "\u{FE0F}\u{20E3}");
    }
    is_flag(cluster)
        || cluster.split('\u{200D}').all(|element| {
            let mut chars = element.chars();
            chars.next().is_some_and(is_pictograph)
                && matches!(
                    (chars.next(), chars.next()),
                    (None | Some('\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}'), None)
                )
        })
}

/// Los bloques de símbolos y pictogramas donde están los emojis; ni marcas ni invisibles.
fn is_pictograph(c: char) -> bool {
    matches!(
        c,
        '©' | '®'
            | '\u{203C}'
            | '\u{2049}'
            | '\u{2100}'..='\u{2BFF}'
            | '\u{3030}'
            | '\u{303D}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1F000}'..='\u{1FAFF}'
    )
}

/// Dos letras regionales. Windows no tiene banderas: salen como «ES», dos dibujos.
fn is_flag(cluster: &str) -> bool {
    let regional = |c| matches!(c, '\u{1F1E6}'..='\u{1F1FF}');
    cluster.chars().count() == 2 && cluster.chars().all(regional)
}

/// ¿Lo convierte DirectWrite en un solo dibujo? Una combinación inventada (😀‍🐸) sale como
/// varios. Cuentan los grupos con ancho: algunas secuencias reales (el apretón de manos con
/// tonos) se componen con una pieza de ancho cero.
fn is_single_glyph(layout: &IDWriteTextLayout) -> windows::core::Result<bool> {
    // Con `MAX_CHARS` puntos de código no puede haber más grupos que unidades UTF-16.
    let mut clusters = [DWRITE_CLUSTER_METRICS::default(); 2 * MAX_CHARS];
    let mut count = 0;
    // SAFETY: DirectWrite escribe como mucho `clusters.len()` elementos.
    unsafe { layout.GetClusterMetrics(Some(&mut clusters), &mut count)? };
    let visible = clusters.iter().take(count as usize);
    Ok(visible.filter(|c| c.width > 0.0).count() == 1)
}

fn draw(cluster: &str, size_px: f32) -> Option<RasterizedGlyph> {
    thread_local! {
        // Sin destructor: al cerrar el proceso, soltar objetos COM bajo el cargador de
        // Windows puede bloquearse. Viven lo que Purpura.
        static PAINTER: RefCell<Option<ManuallyDrop<Painter>>> = const { RefCell::new(None) };
    }
    if !is_color_cluster(cluster) {
        return None;
    }
    PAINTER.with_borrow_mut(|slot| {
        let result = match slot {
            Some(painter) => painter.draw(cluster, size_px),
            None => Painter::new()
                .and_then(|p| slot.insert(ManuallyDrop::new(p)).draw(cluster, size_px)),
        };
        result.unwrap_or_else(|err| {
            // Se pinta como antes; los recursos se vuelven a crear en el siguiente emoji.
            log::warn!("no se pudo dibujar un emoji en color: {err}");
            drop(slot.take().map(ManuallyDrop::into_inner));
            None
        })
    })
}

/// Recursos de DirectWrite y Direct2D, creados con el primer emoji.
struct Painter {
    dwrite: IDWriteFactory,
    face: IDWriteFontFace,
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}

impl Painter {
    fn new() -> anyhow::Result<Self> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            // Por programa: para unos pocos píxeles no compensa crear un dispositivo en la GPU.
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let white = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        // SAFETY: creación estándar de factorías y recursos COM; los punteros de salida
        // apuntan a variables vivas.
        unsafe {
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            dwrite.GetSystemFontCollection(&mut fonts, false)?;
            let fonts = fonts.ok_or_else(|| anyhow::anyhow!("sin colección de fuentes"))?;
            let (mut index, mut exists) = (0, BOOL::default());
            fonts.FindFamilyName(FAMILY, &mut index, &mut exists)?;
            anyhow::ensure!(exists.as_bool(), "no está Segoe UI Emoji");
            let face = fonts
                .GetFontFamily(index)?
                .GetFirstMatchingFont(
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                )?
                .CreateFontFace()?;
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = d2d.CreateDCRenderTarget(&props)?;
            // Sin ClearType: sobre fondo transparente dejaría flecos de color.
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = target.CreateSolidColorBrush(&white, None)?;
            Ok(Self {
                dwrite,
                face,
                target,
                brush,
            })
        }
    }

    /// ¿Tiene Segoe UI Emoji cada carácter visible del grupo? Si no (un emoji más nuevo que
    /// el Windows instalado), DirectWrite pintaría un hueco: mejor dejarlo como antes.
    fn supports(&self, cluster: &str) -> anyhow::Result<bool> {
        let codepoints: Vec<u32> = cluster
            .chars()
            // Las uniones y el selector de emoji no tienen dibujo propio.
            .filter(|c| !matches!(c, '\u{200D}' | '\u{FE0F}'))
            .map(u32::from)
            .collect();
        let mut glyphs = vec![0u16; codepoints.len()];
        // SAFETY: ambos búferes tienen `codepoints.len()` elementos.
        unsafe {
            self.face.GetGlyphIndices(
                codepoints.as_ptr(),
                u32::try_from(codepoints.len())?,
                glyphs.as_mut_ptr(),
            )?;
        }
        Ok(!glyphs.contains(&0))
    }

    fn layout(&self, cluster: &str, size_px: f32) -> anyhow::Result<IDWriteTextLayout> {
        let text: Vec<u16> = cluster.encode_utf16().collect();
        // SAFETY: la factoría está viva y los literales terminan en NUL.
        unsafe {
            let format = self.dwrite.CreateTextFormat(
                FAMILY,
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px,
                w!("es-ES"),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let side = MAX_SIDE as f32;
            Ok(self.dwrite.CreateTextLayout(&text, &format, side, side)?)
        }
    }

    fn draw(&self, cluster: &str, size_px: f32) -> anyhow::Result<Option<RasterizedGlyph>> {
        if !self.supports(cluster)? {
            return Ok(None);
        }
        let layout = self.layout(cluster, size_px)?;
        if !is_flag(cluster) && !is_single_glyph(&layout)? {
            return Ok(None);
        }
        let mut metrics = DWRITE_TEXT_METRICS::default();
        let mut lines = [DWRITE_LINE_METRICS::default()];
        let mut line_count = 0;
        // SAFETY: los punteros de salida apuntan a variables vivas.
        unsafe {
            layout.GetMetrics(&mut metrics)?;
            layout.GetLineMetrics(Some(&mut lines), &mut line_count)?;
        }
        let advance = metrics.widthIncludingTrailingWhitespace;
        // Margen para lo que se salga de la caja del texto.
        let pad = (size_px / 4.0).ceil();
        let width = (advance + 2.0 * pad).ceil() as i32;
        let height = (metrics.height + 2.0 * pad).ceil() as i32;
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
            return Ok(None);
        }

        let canvas = Canvas::new(width, height)?;
        let rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        // SAFETY: el lienzo sigue vivo durante todo el `BeginDraw` .. `EndDraw`.
        unsafe {
            self.target.BindDC(canvas.dc, &rect)?;
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F::default()));
            self.target.DrawTextLayout(
                windows::Foundation::Numerics::Vector2 { x: pad, y: pad },
                &layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
            self.target.EndDraw(None, None)?;
        }

        let Some((image, [x, y])) = crop(canvas.pixels(), width as usize) else {
            return Ok(None);
        };
        Ok(Some(RasterizedGlyph {
            bitmap: GlyphBitmap {
                image,
                offset_px: egui::vec2(x as f32 - pad, y as f32 - (pad + lines[0].baseline).round()),
                is_color: true,
            },
            advance_px: advance,
        }))
    }
}

/// DIB de 32 bits (BGRA premultiplicado, de arriba abajo) seleccionado en su propio DC.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *const u8,
    len: usize,
}

impl Canvas {
    fn new(width: i32, height: i32) -> anyhow::Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: DC de memoria propio; si falla la creación del DIB, se borra aquí.
        unsafe {
            let dc = CreateCompatibleDC(None);
            anyhow::ensure!(!dc.is_invalid(), "CreateCompatibleDC falló");
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .inspect_err(|_| {
                    let _ = DeleteDC(dc);
                })?;
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            Ok(Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast(),
                len: width as usize * height as usize * 4,
            })
        }
    }

    fn pixels(&self) -> &[u8] {
        // SAFETY: `bits` apunta a los `len` bytes del DIB, que vive lo que `self`; `GdiFlush`
        // termina lo pendiente de GDI antes de leerlos.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, self.len)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: se restaura el objeto anterior antes de borrar el DIB y el DC propios.
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Recorta el BGRA a los píxeles con algo pintado, para no gastar atlas en el margen.
/// Devuelve la imagen y su esquina dentro del lienzo, o `None` si está vacío.
fn crop(bgra: &[u8], width: usize) -> Option<(ColorImage, [usize; 2])> {
    let (pixels, _) = bgra.as_chunks::<4>();
    let [x0, y0, x1, y1] = pixels
        .iter()
        .enumerate()
        .filter(|(_, px)| px[3] != 0)
        .map(|(i, _)| [i % width, i / width, i % width, i / width])
        .reduce(|[a, b, c, d], [x, y, ..]| [a.min(x), b.min(y), c.max(x), d.max(y)])?;
    let size = [x1 - x0 + 1, y1 - y0 + 1];
    let cropped = pixels
        .chunks_exact(width)
        .skip(y0)
        .take(size[1])
        .flat_map(|row| &row[x0..=x1])
        .map(|&[b, g, r, a]| Color32::from_rgba_premultiplied(r, g, b, a))
        .collect();
    Some((ColorImage::new(size, cropped), [x0, y0]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::epaint::text::{Fonts, TextOptions};
    use eframe::egui::{FontDefinitions, FontId};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn is_colorful(glyph: &RasterizedGlyph) -> bool {
        let mut pixels = glyph.bitmap.image.pixels().iter();
        pixels.any(|p| p.r().abs_diff(p.b()) > 60)
    }

    #[test]
    fn only_emoji_presentation_clusters_are_drawn_in_color() {
        for cluster in [
            "😀",
            "🌐",
            "🐻\u{200D}❄\u{FE0F}",
            "👨\u{200D}👩\u{200D}👧",
            "❤\u{FE0F}",
            "⚙\u{FE0F}",
            "👍🏽",
            "🇪🇸",
            "1\u{FE0F}\u{20E3}",
        ] {
            assert!(is_color_cluster(cluster), "{cluster:?}");
        }
        for cluster in [
            "a",
            "ñ",
            "1",
            "…",
            "漢",
            "⚙",
            "★",
            "✔",
            "❤",
            "🛡",
            "🔊\u{FE0E}",
            "⏪\u{FE0E}",
            // Un U+FE0F suelto tras una letra o una cifra no las convierte en emoji.
            "a\u{FE0F}",
            "1\u{FE0F}",
        ] {
            assert!(!is_color_cluster(cluster), "{cluster:?}");
            assert!(draw(cluster, 20.0).is_none(), "{cluster:?}");
        }
    }

    #[test]
    fn joins_a_zwj_sequence_into_one_color_glyph() {
        let bear = draw("🐻", 40.0).expect("oso");
        let polar = draw("🐻\u{200D}❄\u{FE0F}", 40.0).expect("oso polar");
        assert_eq!(polar.advance_px, bear.advance_px, "un dibujo, no dos");
        assert!(polar.bitmap.is_color);
        assert!(is_colorful(&draw("🏆", 40.0).expect("copa")));
        // Alrededor de la línea base, como el texto: sube más de lo que baja.
        let [_, height] = bear.bitmap.image.resolution();
        let top = bear.bitmap.offset_px.y;
        assert!(
            top < 0.0 && -top > top + height as f32,
            "top={top} alto={height}"
        );
    }

    /// Un carácter que Segoe UI Emoji no tiene (aquí, sin asignar aún) no deja un hueco.
    #[test]
    fn what_the_emoji_font_lacks_is_left_to_the_other_fonts() {
        assert!(is_color_cluster("\u{1FAFF}\u{FE0F}"));
        assert!(draw("\u{1FAFF}\u{FE0F}", 20.0).is_none());
    }

    #[test]
    fn real_sequences_are_drawn_as_one_color_glyph() {
        let single = draw("😀", 40.0).expect("cara").advance_px;
        for cluster in [
            "👨\u{200D}👩\u{200D}👧\u{200D}👦",
            "🐻\u{200D}❄\u{FE0F}",
            "🐻\u{200D}❄",
            "🏳\u{FE0F}\u{200D}🌈",
            "👩🏽\u{200D}💻",
            // Se componen con una pieza de ancho cero.
            "🧑🏻\u{200D}❤\u{FE0F}\u{200D}💋\u{200D}🧑🏼",
            "🫱🏻\u{200D}🫲🏿",
            "👍🏽",
            "1\u{FE0F}\u{20E3}",
        ] {
            let glyph = draw(cluster, 40.0).unwrap_or_else(|| panic!("{cluster:?}"));
            assert!(glyph.bitmap.is_color, "{cluster:?}");
            assert!(
                glyph.advance_px <= single * 1.05,
                "{cluster:?}: un solo dibujo"
            );
        }
        // Windows no tiene banderas: dos letras, a propósito.
        assert!(draw("🇪🇸", 40.0).is_some());
    }

    /// Lo que se puede inventar desde el chat se pinta como antes: ni se dibuja ni va al atlas.
    #[test]
    fn made_up_combinations_are_left_to_the_other_fonts() {
        for cluster in [
            // Uniones que no existen: DirectWrite las saca como varios dibujos.
            "😀\u{200D}🐸",
            "😀\u{200D}😀\u{200D}🐸",
            "👦\u{200D}👨\u{200D}🐸",
            "🐱\u{200D}👤",
            // Un tono sobre algo que no lo admite.
            "🐻🏽",
            // Estas DirectWrite las dibujaría como una sola: las descarta su forma.
            "😀\u{200D}",
            "😀\u{200D}\u{200C}",
            "😀\u{20E3}",
            "👍🏽🏿",
            "😀\u{FE0F}\u{FE0F}",
            "🏴\u{E0061}\u{E0062}\u{E0063}\u{E007F}",
            // Más larga que cualquier secuencia real.
            "😀\u{200D}😀\u{200D}😀\u{200D}😀\u{200D}😀\u{200D}😀",
        ] {
            assert!(draw(cluster, 20.0).is_none(), "{cluster:?}");
        }
    }

    #[test]
    fn crops_to_the_painted_pixels_and_swaps_to_rgb() {
        assert!(crop(&[0; 4 * 4 * 3], 4).is_none(), "lienzo vacío");
        let mut bgra = [0; 4 * 4 * 3];
        bgra[(4 + 2) * 4..(4 + 3) * 4].copy_from_slice(&[10, 20, 30, 255]);
        let (image, corner) = crop(&bgra, 4).expect("un píxel");
        assert_eq!(corner, [2, 1]);
        assert_eq!(image.resolution(), [1, 1]);
        assert_eq!(image.pixels(), [Color32::from_rgb(30, 20, 10)]);
    }

    /// Cada emoji se dibuja una vez; al repetirlo sale del atlas de egui.
    /// Con `--nocapture` enseña lo que tarda cada pasada.
    #[test]
    fn repeated_emoji_come_from_the_atlas() {
        const EMOJI: [&str; 20] = [
            "😀",
            "😂",
            "🥹",
            "😍",
            "🤔",
            "😭",
            "🔥",
            "🏆",
            "🌐",
            "🐻\u{200D}❄\u{FE0F}",
            "🎮",
            "🎉",
            "💀",
            "👀",
            "👍🏽",
            "🙏",
            "❤\u{FE0F}",
            "✨",
            "🚀",
            "🐱",
        ];
        let drawn = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&drawn);
        let inner = rasterizer();
        let counted = GlyphRasterizer::new("prueba::contado", move |request| {
            let glyph = (inner.rasterize)(request);
            counter.fetch_add(usize::from(glyph.is_some()), Ordering::Relaxed);
            glyph
        })
        .with_priority(FontPriority::Highest);
        let mut fonts = Fonts::new(TextOptions::default(), FontDefinitions::default())
            .with_glyph_rasterizer(counted);
        // Textos distintos, para que no responda la caché de líneas ya maquetadas.
        let mut pass = |prefix: &str| {
            let start = Instant::now();
            for emoji in EMOJI {
                let galley = fonts.with_pixels_per_point(1.25).layout_no_wrap(
                    format!("{prefix}{emoji}"),
                    FontId::proportional(14.0),
                    Color32::WHITE,
                );
                let glyph = &galley.rows[0].glyphs[prefix.chars().count()];
                assert!(glyph.is_color, "{emoji}");
            }
            start.elapsed()
        };
        let first = pass("a ");
        let repeated = pass("b ");
        assert_eq!(drawn.load(Ordering::Relaxed), EMOJI.len());

        // Combinaciones inventadas, todas distintas: no se dibuja ni una.
        let start = Instant::now();
        for a in EMOJI {
            for b in EMOJI {
                fonts.with_pixels_per_point(1.25).layout_no_wrap(
                    format!("{a}\u{200D}{b}\u{200D}🐸"),
                    FontId::proportional(14.0),
                    Color32::WHITE,
                );
            }
        }
        let made_up = start.elapsed();
        println!(
            "20 emojis la primera vez: {first:?}; repetidos: {repeated:?}; \
             400 combinaciones inventadas: {made_up:?}"
        );
        assert_eq!(drawn.load(Ordering::Relaxed), EMOJI.len());
    }

    /// Los iconos de la interfaz se quedan en blanco y negro: un literal con emoji sin
    /// U+FE0E saldría en color.
    #[test]
    fn interface_literals_keep_the_text_selector() {
        fn scan(dir: &std::path::Path, bare: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("src") {
                let path = entry.expect("entrada").path();
                if path.is_dir() {
                    scan(&path, bare);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let code = std::fs::read_to_string(&path).expect("fuente");
                let before_tests = code.lines().take_while(|l| l.trim() != "#[cfg(test)]");
                for (n, line) in before_tests.enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    let naked = line.char_indices().any(|(i, c)| {
                        !c.is_ascii()
                            && is_color_cluster(c.encode_utf8(&mut [0; 4]))
                            && !line[i + c.len_utf8()..].starts_with(r"\u{FE0E}")
                    });
                    if naked {
                        bare.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
        let mut bare = Vec::new();
        scan(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut bare,
        );
        assert!(bare.is_empty(), "añade \\u{{FE0E}} al icono: {bare:#?}");
    }
}
