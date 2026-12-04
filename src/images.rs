//! Caché de imágenes (emotes, insignias, avatares, miniaturas) con soporte de GIF/WebP
//! animados, descarga limitada en paralelo y caché en disco para las que no cambian.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::Context;
use eframe::egui;
use image::{AnimationDecoder, ImageDecoder, ImageFormat, ImageReader, RgbaImage};

/// Intervalo mínimo entre fotogramas de un emote animado (~30 fps). El fotograma se elige por
/// el tiempo transcurrido, así que limitarlo no cambia la velocidad, sólo salta fotogramas.
const MIN_FRAME_MS: u32 = 33;

/// Tamaño máximo aceptado al descargar una imagen remota (8 MB). Suficiente para emotes
/// animados grandes y miniaturas en alta calidad, evitando respuestas abusivas o infinitas.
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// Dimensión máxima (ancho o alto, en píxeles) permitida al decodificar una imagen. Cubre
/// sobradamente miniaturas 1080p/4K, avatares y emotes, y bloquea bombas de dimensiones.
const MAX_DECODE_DIM: u32 = 4096;

/// Memoria máxima que el decodificador puede reservar por imagen (64 MiB), equivalente a un
/// fotograma RGBA de 4096×4096, para frenar bombas de descompresión.
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Límite de fotogramas decodificados por animación (~8 s a 30 fps) para acotar RAM y GPU.
const MAX_ANIM_FRAMES: usize = 240;

/// Duración por defecto (en ms) cuando un fotograma GIF/WebP omite o declara un retardo inválido.
const DEFAULT_FRAME_DELAY_MS: u32 = 100;

/// Retardo mínimo (en ms) considerado válido en la cabecera de un fotograma animado; valores
/// iguales o menores se normalizan a `DEFAULT_FRAME_DELAY_MS` como hacen los navegadores.
const MIN_HEADER_DELAY_MS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImgKind {
    Emote,
    Badge,
    Avatar,
    Thumbnail,
    BoxArt,
}

impl ImgKind {
    fn max_size(self) -> (u32, u32) {
        match self {
            ImgKind::Emote => (128, 64),
            ImgKind::Badge => (36, 36),
            ImgKind::Avatar => (96, 96),
            ImgKind::Thumbnail => (440, 248),
            ImgKind::BoxArt => (188, 250),
        }
    }

    /// Las miniaturas de directos cambian: no se guardan en disco ni se conservan mucho.
    fn persistent(self) -> bool {
        !matches!(self, ImgKind::Thumbnail)
    }
}

pub struct Frame {
    pub image: RgbaImage,
    pub delay_ms: u32,
}

pub struct Decoded {
    pub frames: Vec<Frame>,
}

fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// Decodifica PNG/JPEG/GIF/WebP (animados incluidos) y reduce el tamaño si hace falta.
pub fn decode(bytes: &[u8], max: (u32, u32), animated: bool) -> anyhow::Result<Decoded> {
    let format = image::guess_format(bytes).context("formato de imagen desconocido")?;
    let limits = decode_limits();
    let mut frames: Vec<Frame> = Vec::new();
    let anim_frames = |frames: image::Frames| -> anyhow::Result<Vec<Frame>> {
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
    };
    match format {
        ImageFormat::Gif => {
            let mut dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
            dec.set_limits(limits)?;
            frames = anim_frames(dec.into_frames())?;
        }
        ImageFormat::WebP => {
            let mut dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))?;
            dec.set_limits(limits)?;
            if dec.has_animation() {
                // Como los navegadores: se ignora el color de fondo del archivo (a menudo negro
                // opaco) y se compone sobre transparente.
                dec.set_background_color(image::Rgba([0, 0, 0, 0]))?;
                frames = anim_frames(dec.into_frames())?;
            } else {
                let img = image::DynamicImage::from_decoder(dec)?;
                frames.push(Frame {
                    image: fit(img.to_rgba8(), max),
                    delay_ms: 0,
                });
            }
        }
        _ => {
            let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
            reader.limits(limits);
            let img = reader.decode()?;
            frames.push(Frame {
                image: fit(img.to_rgba8(), max),
                delay_ms: 0,
            });
        }
    }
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

enum Entry {
    Loading,
    Failed,
    Ready(Loaded),
}

struct Loaded {
    frames: Vec<(egui::TextureHandle, u32)>,
    total_ms: u32,
    size: egui::Vec2,
    last_used: Instant,
    persistent: bool,
}

type Msg = (String, ImgKind, Result<Decoded, String>);

pub struct ImageCache {
    http: reqwest::Client,
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    entries: HashMap<String, Entry>,
    limit: Arc<tokio::sync::Semaphore>,
    pub animate: bool,
    /// Dibujar el primer fotograma sin pedir repintados (imágenes fuera de la vista). No
    /// cambia cómo se decodifican, a diferencia de `animate`.
    pub still: bool,
    started: Instant,
    last_evict: Instant,
}

/// Archivo de la caché en disco donde se guarda (o guardará) la imagen de `url`.
pub fn disk_path(url: &str) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    crate::paths::cache_dir().join(format!("{:016x}.img", h.finish()))
}

async fn fetch(http: &reqwest::Client, url: &str, kind: ImgKind) -> anyhow::Result<Vec<u8>> {
    let path = disk_path(url);
    fetch_to(http, url, kind, &path, MAX_IMAGE_BYTES).await
}

async fn fetch_to(
    http: &reqwest::Client,
    url: &str,
    kind: ImgKind,
    path: &std::path::Path,
    max_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    if kind.persistent()
        && let Ok(bytes) = tokio::fs::read(path).await
    {
        return Ok(bytes);
    }
    let mut resp = http.get(url).send().await?.error_for_status()?;
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        anyhow::bail!("imagen demasiado grande según Content-Length (> {max_bytes} B)");
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        anyhow::ensure!(
            buf.len().saturating_add(chunk.len()) <= max_bytes,
            "descarga de imagen supera el límite de {max_bytes} B"
        );
        buf.extend_from_slice(&chunk);
    }
    if kind.persistent() {
        let _ = tokio::fs::write(path, &buf).await;
    }
    Ok(buf)
}

impl ImageCache {
    pub fn new(http: reqwest::Client, rt: tokio::runtime::Handle, ctx: egui::Context) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            http,
            rt,
            ctx,
            tx,
            rx,
            entries: HashMap::new(),
            limit: Arc::new(tokio::sync::Semaphore::new(12)),
            animate: true,
            still: false,
            started: Instant::now(),
            last_evict: Instant::now(),
        }
    }

    /// Sube a la GPU las imágenes que terminaron de descargarse. Llamar una vez por fotograma.
    pub fn poll(&mut self) {
        while let Ok((url, kind, result)) = self.rx.try_recv() {
            let entry = match result {
                Ok(decoded) => {
                    let mut frames = Vec::with_capacity(decoded.frames.len());
                    let mut size = egui::Vec2::ZERO;
                    for (i, f) in decoded.frames.into_iter().enumerate() {
                        let (w, h) = f.image.dimensions();
                        size = egui::vec2(w as f32, h as f32);
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [w as usize, h as usize],
                            f.image.as_raw(),
                        );
                        let tex = self.ctx.load_texture(
                            format!("{url}#{i}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        );
                        frames.push((tex, f.delay_ms));
                    }
                    let total_ms = frames.iter().map(|(_, d)| *d).sum();
                    Entry::Ready(Loaded {
                        frames,
                        total_ms,
                        size,
                        last_used: Instant::now(),
                        persistent: kind.persistent(),
                    })
                }
                Err(err) => {
                    log::debug!("imagen {url}: {err}");
                    Entry::Failed
                }
            };
            self.entries.insert(url, entry);
        }
        if self.last_evict.elapsed() > Duration::from_secs(30) {
            self.evict();
        }
    }

    /// Libera miniaturas que no se han usado en un rato (y cualquier imagen tras 10 min).
    fn evict(&mut self) {
        self.last_evict = Instant::now();
        self.entries.retain(|_, e| match e {
            Entry::Ready(l) => {
                let idle = l.last_used.elapsed();
                if l.persistent {
                    idle < Duration::from_secs(600)
                } else {
                    idle < Duration::from_secs(60)
                }
            }
            _ => true,
        });
    }

    /// Devuelve la textura (fotograma actual si es animada) y su tamaño en píxeles,
    /// o `None` mientras se descarga.
    pub fn get(&mut self, url: &str, kind: ImgKind) -> Option<(egui::TextureId, egui::Vec2)> {
        if url.is_empty() {
            return None;
        }
        match self.entries.get_mut(url) {
            Some(Entry::Ready(l)) => {
                l.last_used = Instant::now();
                if l.frames.len() > 1 && self.animate && !self.still && l.total_ms > 0 {
                    let elapsed = self.started.elapsed().as_millis() as u64;
                    let mut t = (elapsed % l.total_ms as u64) as u32;
                    for (tex, delay) in &l.frames {
                        if t < *delay {
                            self.ctx.request_repaint_after(Duration::from_millis(
                                (*delay - t).max(MIN_FRAME_MS) as u64,
                            ));
                            return Some((tex.id(), l.size));
                        }
                        t -= delay;
                    }
                }
                l.frames.first().map(|(tex, _)| (tex.id(), l.size))
            }
            Some(Entry::Loading) | Some(Entry::Failed) => None,
            None => {
                self.entries.insert(url.to_string(), Entry::Loading);
                let (http, tx, ctx, limit) = (
                    self.http.clone(),
                    self.tx.clone(),
                    self.ctx.clone(),
                    self.limit.clone(),
                );
                let url = url.to_string();
                let animated = self.animate;
                self.rt.spawn(async move {
                    let _permit = limit.acquire_owned().await;
                    let result = match fetch(&http, &url, kind).await {
                        Ok(bytes) => tokio::task::spawn_blocking(move || {
                            decode(&bytes, kind.max_size(), animated).map_err(|e| e.to_string())
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string())),
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx.send((url, kind, result));
                    ctx.request_repaint();
                });
                None
            }
        }
    }

    pub fn loaded_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| matches!(e, Entry::Ready(_)))
            .count()
    }
}

/// Borra imágenes de la caché en disco con más de 30 días.
pub fn prune_disk_cache() {
    let Ok(entries) = std::fs::read_dir(crate::paths::cache_dir()) else {
        return;
    };
    let limit = Duration::from_secs(30 * 24 * 3600);
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > limit);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, image::Rgba([200, 10, 10, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .expect("codificar png");
        out
    }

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
        assert!(
            decode(&webp(oversized, 1), (64, 64), true).is_err(),
            "WebP de {oversized}px debe rechazarse por image::Limits"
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

    async fn spawn_raw_http_server(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind tcp");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req).await;
                let _ = sock.write_all(&response).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/img")
    }

    fn temp_cache_file(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("purpura-img-test-{}-{tag}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("item.img");
        let _ = std::fs::remove_file(&p);
        p
    }

    #[tokio::test]
    async fn fetch_rejects_oversized_content_length_without_writing_disk() {
        let body = vec![b'a'; 2048];
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        resp.extend_from_slice(&body);
        let url = spawn_raw_http_server(resp).await;
        let path = temp_cache_file("cl-over");
        let http = reqwest::Client::new();

        let err = fetch_to(&http, &url, ImgKind::Emote, &path, 1024).await;
        assert!(err.is_err(), "debe rechazar Content-Length > límite");
        assert!(!path.exists(), "no debe escribir en disco al rechazarse");
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[tokio::test]
    async fn fetch_rejects_oversized_chunked_stream_without_writing_disk() {
        let chunk = vec![b'b'; 512];
        let mut resp =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for _ in 0..3 {
            resp.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            resp.extend_from_slice(&chunk);
            resp.extend_from_slice(b"\r\n");
        }
        resp.extend_from_slice(b"0\r\n\r\n");
        let url = spawn_raw_http_server(resp).await;
        let path = temp_cache_file("chunk-over");
        let http = reqwest::Client::new();

        let err = fetch_to(&http, &url, ImgKind::Emote, &path, 1024).await;
        assert!(err.is_err(), "debe cortar descarga en streaming > límite");
        assert!(!path.exists(), "no debe escribir en disco al cortarse");
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[tokio::test]
    async fn fetch_accepts_response_at_exact_limit_and_writes_disk() {
        let body = vec![b'c'; 1024];
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        resp.extend_from_slice(&body);
        let url = spawn_raw_http_server(resp).await;
        let path = temp_cache_file("exact-ok");
        let http = reqwest::Client::new();

        let got = fetch_to(&http, &url, ImgKind::Emote, &path, 1024)
            .await
            .expect("exact limit must succeed");
        assert_eq!(got, body);
        assert_eq!(std::fs::read(&path).expect("written to disk"), body);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }
}
