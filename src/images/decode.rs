//! Decodificación segura y reescalado de imágenes (PNG, JPEG, GIF y WebP animados).

use std::io::Cursor;

use anyhow::Context;
use image::{AnimationDecoder, ImageDecoder, ImageFormat, ImageReader, RgbaImage};

use super::{BYTES_PER_RGBA_PIXEL, Decoded, Frame};

/// Dimensión máxima (ancho o alto, en píxeles) permitida al decodificar una imagen (2048 px).
/// Lo más grande que se muestra en la interfaz es 384×216 y los emotes 4x de 7TV miden 128 px
/// de alto, así que 2048 px sobra y frena bombas de dimensiones.
const MAX_DECODE_DIM: u32 = 2048;

/// Número de lienzos RGBA presupuestados en `MAX_DECODE_ALLOC` (2 lienzos a tamaño máximo).
const DECODE_BUFFERS: u64 = 2;

/// Memoria máxima que el decodificador puede reservar por imagen (32 MiB): presupuesta
/// `DECODE_BUFFERS` lienzos RGBA a `MAX_DECODE_DIM`. GIF y WebP animados pueden llegar a
/// reservar ~3 búferes intermedios, así que este tope frena imágenes desproporcionadas
/// mientras las miniaturas (384×216) y emotes reales caben holgadamente.
const MAX_DECODE_ALLOC: u64 = (MAX_DECODE_DIM as u64)
    * (MAX_DECODE_DIM as u64)
    * (BYTES_PER_RGBA_PIXEL as u64)
    * DECODE_BUFFERS;

/// Límite de fotogramas conservados por animación tras submuestreo para acotar RAM y GPU.
const MAX_ANIM_FRAMES: usize = 90;

/// Tope máximo de fotogramas leídos de una animación antes de submuestrear (protección frente
/// a archivos patológicos con miles de fotogramas).
const MAX_RAW_ANIM_FRAMES: usize = 2048;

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

trait StreamFrame {
    fn delay_ms(&self) -> u32;
    fn add_delay(&mut self, extra_ms: u32);
}

impl StreamFrame for Frame {
    fn delay_ms(&self) -> u32 {
        self.delay_ms
    }

    fn add_delay(&mut self, extra_ms: u32) {
        self.delay_ms = self.delay_ms.saturating_add(extra_ms);
    }
}

/// Reduce una secuencia de fotogramas a como máximo `max_frames`, repartidos uniformemente y
/// sumando al fotograma conservado el retardo de los fotogramas saltados para mantener intacta
/// la duración total de la animación.
fn subsample_frames<T: StreamFrame>(frames: Vec<T>, max_frames: usize) -> Vec<T> {
    let total = frames.len();
    if total <= max_frames {
        return frames;
    }
    if max_frames == 0 {
        return Vec::new();
    }
    let mut iter = frames.into_iter();
    let mut out = Vec::with_capacity(max_frames);
    let mut prev_end = 0usize;
    for bucket in 0..max_frames {
        let start = prev_end;
        let end = (bucket + 1) * total / max_frames;
        prev_end = end;
        let Some(mut kept) = iter.next() else {
            break;
        };
        for _ in (start + 1)..end {
            if let Some(skipped) = iter.next() {
                kept.add_delay(skipped.delay_ms());
            }
        }
        out.push(kept);
    }
    out
}

/// Fusiona en su sitio pares contiguos `(0, 1), (2, 3), ...` sumando el retardo del segundo
/// sobre el primero y liberando de inmediato los fotogramas descartados.
fn compact_pairs<T: StreamFrame>(buf: &mut Vec<T>) {
    let pairs = buf.len() / 2;
    for i in 0..pairs {
        let second_delay = buf[2 * i + 1].delay_ms();
        buf.swap(i, 2 * i);
        buf[i].add_delay(second_delay);
    }
    if buf.len() % 2 == 1 {
        let last = buf.len() - 1;
        buf.swap(pairs, last);
    }
    buf.truncate(buf.len().div_ceil(2));
}

/// Lee un iterador de fotogramas manteniendo en memoria como máximo `2 * max_frames` elementos
/// mediante compactación progresiva por pares (doblando el paso) y una pasada final a `<= max_frames`.
fn stream_subsample_frames<Raw, Out, E>(
    mut iter: impl Iterator<Item = Result<Raw, E>>,
    max_frames: usize,
    max_raw_frames: usize,
    raw_delay: impl Fn(&Raw) -> u32,
    mut into_out: impl FnMut(Raw) -> Out,
) -> Result<Vec<Out>, E>
where
    Out: StreamFrame,
{
    if max_frames == 0 || max_raw_frames == 0 {
        return Ok(Vec::new());
    }
    let cap = max_frames.saturating_mul(2);
    let mut buf: Vec<Out> = Vec::new();
    let mut step = 1usize;
    let mut skip = 0usize;

    for _ in 0..max_raw_frames {
        if buf.len() == cap {
            compact_pairs(&mut buf);
            step = step.saturating_mul(2);
        }
        let Some(raw) = iter.next() else {
            break;
        };
        let raw = raw?;
        if skip > 0 {
            if let Some(last) = buf.last_mut() {
                last.add_delay(raw_delay(&raw));
            }
            skip -= 1;
        } else {
            buf.push(into_out(raw));
            skip = step - 1;
        }
    }

    Ok(subsample_frames(buf, max_frames))
}

fn normalized_delay_ms(f: &image::Frame) -> u32 {
    let (num, den) = f.delay().numer_denom_ms();
    let ms = num.checked_div(den).unwrap_or(DEFAULT_FRAME_DELAY_MS);
    if ms <= MIN_HEADER_DELAY_MS {
        DEFAULT_FRAME_DELAY_MS
    } else {
        ms
    }
}

fn decode_anim_frames(
    frames: image::Frames<'_>,
    max: (u32, u32),
    animated: bool,
) -> anyhow::Result<Vec<Frame>> {
    let (max_frames, max_raw) = if animated {
        (MAX_ANIM_FRAMES, MAX_RAW_ANIM_FRAMES)
    } else {
        (1, 1)
    };
    Ok(stream_subsample_frames(
        frames,
        max_frames,
        max_raw,
        normalized_delay_ms,
        |f| {
            let delay_ms = normalized_delay_ms(&f);
            // Reducimos cada fotograma al vuelo antes de guardarlo para no retener
            // fotogramas a resolución completa ni más de 2 * MAX_ANIM_FRAMES en memoria.
            Frame {
                image: fit(f.into_buffer(), max),
                delay_ms,
            }
        },
    )?)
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

    fn make_frames(delays: &[u32]) -> Vec<Frame> {
        delays
            .iter()
            .enumerate()
            .map(|(i, &delay_ms)| Frame {
                image: RgbaImage::from_pixel(2, 2, image::Rgba([(i % 256) as u8, 0, 0, 255])),
                delay_ms,
            })
            .collect()
    }

    #[test]
    fn subsample_frames_leaves_sequences_within_limit_untouched() {
        for count in [0usize, 1, 45, 90] {
            let delays: Vec<u32> = (0..count).map(|i| 20 + (i as u32 % 5) * 10).collect();
            let out = subsample_frames(make_frames(&delays), 90);
            assert_eq!(out.len(), count);
            let out_delays: Vec<u32> = out.iter().map(|f| f.delay_ms).collect();
            assert_eq!(out_delays, delays);
        }
    }

    #[test]
    fn subsample_frames_caps_above_limit_and_preserves_total_delay() {
        for count in [91usize, 180, 240, 350] {
            // Retardos uniformes de 50 ms.
            let uniform_delays = vec![50u32; count];
            let expected_uniform = 50u32 * count as u32;
            let out_uniform = subsample_frames(make_frames(&uniform_delays), 90);
            assert_eq!(out_uniform.len(), 90);
            assert_eq!(
                out_uniform.iter().map(|f| f.delay_ms).sum::<u32>(),
                expected_uniform
            );
            assert_eq!(out_uniform[0].image.get_pixel(0, 0)[0], 0);

            // Retardos variables.
            let var_delays: Vec<u32> = (0..count)
                .map(|i| match i % 4 {
                    0 => 20,
                    1 => 30,
                    2 => 100,
                    _ => 40,
                })
                .collect();
            let expected_var: u32 = var_delays.iter().sum();
            let out_var = subsample_frames(make_frames(&var_delays), 90);
            assert!(out_var.len() <= 90 && out_var.len() == 90);
            assert_eq!(
                out_var.iter().map(|f| f.delay_ms).sum::<u32>(),
                expected_var
            );
        }
    }

    #[test]
    fn decode_subsamples_long_animated_gif_preserving_total_duration() {
        for (count, expected_ms) in [(120usize, 6000u32), (240usize, 12000u32)] {
            let bytes = gif_sized(2, 2, count);
            let d = decode(&bytes, (64, 64), true).expect("gif largo");
            assert!(
                d.frames.len() <= 90,
                "esperados <= 90 fotogramas para {count}, obtuvo {}",
                d.frames.len()
            );
            let total_ms: u32 = d.frames.iter().map(|f| f.delay_ms).sum();
            assert_eq!(
                total_ms, expected_ms,
                "duración total alterada para {count} fotogramas"
            );
        }
    }

    #[derive(Clone)]
    struct LiveTracker {
        live: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        peak: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl LiveTracker {
        fn new() -> Self {
            Self {
                live: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                peak: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }

        fn spawn(&self, delay_ms: u32) -> TrackedFrame {
            use std::sync::atomic::Ordering;
            let now = self.live.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            TrackedFrame {
                delay_ms,
                live: std::sync::Arc::clone(&self.live),
            }
        }

        fn peak(&self) -> usize {
            self.peak.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn live(&self) -> usize {
            self.live.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    struct TrackedFrame {
        delay_ms: u32,
        live: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Drop for TrackedFrame {
        fn drop(&mut self) {
            self.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl StreamFrame for TrackedFrame {
        fn delay_ms(&self) -> u32 {
            self.delay_ms
        }

        fn add_delay(&mut self, extra_ms: u32) {
            self.delay_ms = self.delay_ms.saturating_add(extra_ms);
        }
    }

    #[test]
    fn stream_subsample_never_retains_more_than_2x_max_frames() {
        for count in [181usize, 500, 2048] {
            let tracker = LiveTracker::new();
            let iter = (0..count).map(|i| Ok::<_, ()>(tracker.spawn(20 + (i as u32 % 7) * 10)));
            let out = stream_subsample_frames(
                iter,
                MAX_ANIM_FRAMES,
                MAX_RAW_ANIM_FRAMES,
                |f| f.delay_ms,
                |f| f,
            )
            .expect("sin error");
            assert!(
                tracker.peak() <= 2 * MAX_ANIM_FRAMES,
                "pico de fotogramas retenidos ({}) supera {} para {count} entradas",
                tracker.peak(),
                2 * MAX_ANIM_FRAMES
            );
            assert!(out.len() <= MAX_ANIM_FRAMES);
            drop(out);
            assert_eq!(tracker.live(), 0);
        }
    }

    #[test]
    fn stream_subsample_preserves_total_delay_across_counts_and_variable_delays() {
        for count in [1usize, 45, 90, 91, 180, 181, 500, 2048] {
            let delays: Vec<u32> = (0..count)
                .map(|i| match i % 5 {
                    0 => 20,
                    1 => 30,
                    2 => 100,
                    3 => 40,
                    _ => 70,
                })
                .collect();
            let expected_total: u32 = delays.iter().sum();
            let tracker = LiveTracker::new();
            let iter = delays.iter().map(|&d| Ok::<_, ()>(tracker.spawn(d)));
            let out = stream_subsample_frames(
                iter,
                MAX_ANIM_FRAMES,
                MAX_RAW_ANIM_FRAMES,
                |f| f.delay_ms,
                |f| f,
            )
            .expect("sin error");
            if count <= MAX_ANIM_FRAMES {
                let got_delays: Vec<u32> = out.iter().map(|f| f.delay_ms).collect();
                assert_eq!(got_delays, delays);
            } else {
                assert!(out.len() <= MAX_ANIM_FRAMES);
            }
            let got_total: u32 = out.iter().map(|f| f.delay_ms).sum();
            assert_eq!(
                got_total, expected_total,
                "duración total alterada para {count} fotogramas"
            );
        }
    }

    #[test]
    fn stream_subsample_stops_reading_at_max_raw_frames() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tracker = LiveTracker::new();
        let tracker_ref = tracker.clone();
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let reads_ref = std::sync::Arc::clone(&reads);
        let iter = (0..2500usize).map(move |i| {
            reads_ref.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ()>(tracker_ref.spawn(20 + (i as u32 % 4) * 15))
        });
        let expected_total: u32 = (0..MAX_RAW_ANIM_FRAMES)
            .map(|i| 20 + (i as u32 % 4) * 15)
            .sum();

        let out = stream_subsample_frames(
            iter,
            MAX_ANIM_FRAMES,
            MAX_RAW_ANIM_FRAMES,
            |f| f.delay_ms,
            |f| f,
        )
        .expect("sin error");

        assert_eq!(
            reads.load(Ordering::SeqCst),
            MAX_RAW_ANIM_FRAMES,
            "debe dejar de leer al llegar a MAX_RAW_ANIM_FRAMES"
        );
        assert!(out.len() <= MAX_ANIM_FRAMES);
        assert!(tracker.peak() <= 2 * MAX_ANIM_FRAMES);
        assert_eq!(out.iter().map(|f| f.delay_ms).sum::<u32>(), expected_total);
    }
}
