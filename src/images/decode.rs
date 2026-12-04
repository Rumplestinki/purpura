//! Decodificación segura y reescalado de imágenes (PNG, JPEG, GIF y WebP animados).

use std::io::Cursor;

use anyhow::Context;
use image::{AnimationDecoder, ImageDecoder, ImageFormat, ImageReader, RgbaImage};

use super::{BYTES_PER_RGBA_PIXEL, Decoded, Frame};

/// Dimensión máxima (ancho o alto, en píxeles) permitida al decodificar una imagen (2048 px).
/// Lo más grande que se muestra en la interfaz es 440×250 y los emotes 4x de 7TV miden 128 px
/// de alto, así que 2048 px sobra y frena bombas de dimensiones.
const MAX_DECODE_DIM: u32 = 2048;

/// Número de lienzos RGBA presupuestados en `MAX_DECODE_ALLOC` (2 lienzos a tamaño máximo).
const DECODE_BUFFERS: u64 = 2;

/// Memoria máxima que el decodificador puede reservar por imagen (32 MiB): presupuesta
/// `DECODE_BUFFERS` lienzos RGBA a `MAX_DECODE_DIM`. GIF y WebP animados pueden llegar a
/// reservar ~3 búferes intermedios, así que este tope frena imágenes desproporcionadas
/// mientras las miniaturas (440×248) y emotes reales caben holgadamente.
const MAX_DECODE_ALLOC: u64 = (MAX_DECODE_DIM as u64)
    * (MAX_DECODE_DIM as u64)
    * (BYTES_PER_RGBA_PIXEL as u64)
    * DECODE_BUFFERS;

/// Límite de fotogramas decodificados por animación (~8 s a 30 fps) para acotar RAM y GPU.
const MAX_ANIM_FRAMES: usize = 240;

/// Duración por defecto (en ms) cuando un fotograma GIF/WebP omite o declara un retardo inválido.
const DEFAULT_FRAME_DELAY_MS: u32 = 100;

/// Retardo mínimo (en ms) considerado válido en la cabecera de un fotograma animado; valores
/// iguales o menores se normalizan a `DEFAULT_FRAME_DELAY_MS` como hacen los navegadores.
const MIN_HEADER_DELAY_MS: u32 = 10;

fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// Comprueba las dimensiones declaradas en cabecera WebP antes de decodificar: acotar ancho y
/// alto a `MAX_DECODE_DIM` limita directamente el tamaño de los búferes RGBA internos de WebP.
fn check_webp_dimensions((w, h): (u32, u32)) -> anyhow::Result<()> {
    anyhow::ensure!(
        w <= MAX_DECODE_DIM && h <= MAX_DECODE_DIM,
        "imagen WebP excede el límite de dimensiones ({w}×{h} > {MAX_DECODE_DIM}×{MAX_DECODE_DIM})"
    );
    Ok(())
}

fn decode_anim_frames(
    frames: image::Frames<'_>,
    max: (u32, u32),
    animated: bool,
) -> anyhow::Result<Vec<Frame>> {
    let mut out = Vec::new();
    for f in frames.take(if animated { MAX_ANIM_FRAMES } else { 1 }) {
        let f = f?;
        let (num, den) = f.delay().numer_denom_ms();
        let ms = num.checked_div(den).unwrap_or(DEFAULT_FRAME_DELAY_MS);
        // Reducimos cada fotograma al vuelo antes de guardarlo para no retener
        // cientos de fotogramas a resolución completa en memoria.
        let image = fit(f.into_buffer(), max);
        out.push(Frame {
            delay_ms: if ms <= MIN_HEADER_DELAY_MS {
                DEFAULT_FRAME_DELAY_MS
            } else {
                ms
            },
            image,
        });
    }
    Ok(out)
}

fn static_frame(img: image::DynamicImage, max: (u32, u32)) -> Vec<Frame> {
    vec![Frame {
        image: fit(img.into_rgba8(), max),
        delay_ms: 0,
    }]
}

/// Decodifica PNG/JPEG/GIF/WebP (animados incluidos) y reduce el tamaño si hace falta.
pub fn decode(bytes: &[u8], max: (u32, u32), animated: bool) -> anyhow::Result<Decoded> {
    let format = image::guess_format(bytes).context("formato de imagen desconocido")?;
    let limits = decode_limits();
    let frames = match format {
        ImageFormat::Gif => {
            let mut dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
            dec.set_limits(limits)?;
            decode_anim_frames(dec.into_frames(), max, animated)?
        }
        ImageFormat::WebP => {
            let mut dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))?;
            check_webp_dimensions(dec.dimensions())?;
            dec.set_limits(limits)?;
            if dec.has_animation() {
                // Como los navegadores: se ignora el color de fondo del archivo (a menudo negro
                // opaco) y se compone sobre transparente.
                dec.set_background_color(image::Rgba([0, 0, 0, 0]))?;
                decode_anim_frames(dec.into_frames(), max, animated)?
            } else {
                static_frame(image::DynamicImage::from_decoder(dec)?, max)
            }
        }
        _ => {
            let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
            reader.limits(limits);
            static_frame(reader.decode()?, max)
        }
    };
    anyhow::ensure!(!frames.is_empty(), "imagen sin fotogramas");
    Ok(Decoded { frames })
}

fn fit(img: RgbaImage, (max_w, max_h): (u32, u32)) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w <= max_w && h <= max_h {
        return img;
    }
    let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

#[cfg(test)]
pub(super) fn png(w: u32, h: u32) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, image::Rgba([200, 10, 10, 255]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("codificar png");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gif(frames: usize) -> Vec<u8> {
        gif_sized(8, 8, frames)
    }

    fn gif_sized(w: u32, h: u32, frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            for i in 0..frames {
                let img = RgbaImage::from_pixel(w, h, image::Rgba([(i * 40) as u8, 0, 0, 255]));
                let frame =
                    image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(50, 1));
                enc.encode_frame(frame).expect("fotograma gif");
            }
        }
        out
    }

    fn webp(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 10, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
            .expect("codificar webp");
        out
    }

    #[test]
    fn decodes_and_downscales_png() {
        let d = decode(&png(400, 100), (128, 64), true).expect("png");
        assert_eq!(d.frames.len(), 1);
        assert_eq!(d.frames[0].image.dimensions(), (128, 32));
    }

    #[test]
    fn decodes_animated_gif() {
        let d = decode(&gif(3), (64, 64), true).expect("gif");
        assert_eq!(d.frames.len(), 3);
        assert_eq!(d.frames[0].delay_ms, 50);
        let still = decode(&gif(3), (64, 64), false).expect("gif estático");
        assert_eq!(still.frames.len(), 1);
    }

    #[test]
    fn decodes_large_animated_gif_downscaling_each_frame() {
        let bytes = gif_sized(512, 512, 30);
        let d = decode(&bytes, (64, 64), true).expect("gif 512x512x30");
        assert_eq!(d.frames.len(), 30);
        for frame in &d.frames {
            let (w, h) = frame.image.dimensions();
            assert!(w <= 64 && h <= 64, "fotograma excede 64x64: {w}x{h}");
        }
    }

    #[test]
    fn rejects_images_exceeding_decode_dimension_limit() {
        let oversized = MAX_DECODE_DIM + 1;
        assert!(
            decode(&png(oversized, 1), (64, 64), true).is_err(),
            "PNG de {oversized}px debe rechazarse por image::Limits"
        );
        assert!(
            decode(&gif_sized(oversized, 1, 1), (64, 64), true).is_err(),
            "GIF de {oversized}px debe rechazarse por image::Limits"
        );
        let webp_err = decode(&webp(oversized, 1), (64, 64), true)
            .err()
            .expect("WebP por encima de MAX_DECODE_DIM debe rechazarse antes de decodificarse");
        assert!(
            webp_err.to_string().contains("WebP"),
            "el rechazo de WebP debe informar del límite explícito: {webp_err}"
        );
    }

    #[test]
    fn caps_animated_gif_at_max_anim_frames() {
        let bytes = gif_sized(2, 2, MAX_ANIM_FRAMES + 10);
        let d = decode(&bytes, (64, 64), true).expect("gif largo");
        assert_eq!(d.frames.len(), MAX_ANIM_FRAMES);
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode(b"no soy una imagen", (10, 10), true).is_err());
    }
}
