//! Caché de imágenes (emotes, insignias, avatares, miniaturas) con soporte de GIF/WebP
//! animados, descarga limitada en paralelo y caché en disco para las que no cambian.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// Bytes por píxel en las texturas RGBA8 sin premultiplicar que sube egui.
const BYTES_PER_RGBA_PIXEL: usize = 4;

/// Tiempo mínimo (60 s) antes de reintentar una URL cuya descarga o decodificación falló;
/// evita martillear recursos caídos y permite recuperación automática tras cortes breves.
const FAILED_RETRY: Duration = Duration::from_secs(60);

/// Presupuesto máximo de memoria RGBA estimada en texturas cargadas (96 MiB =
/// `ancho * alto * 4 * fotogramas`). Acota la RAM/VRAM en sesiones largas expulsando las
/// entradas menos recientes sin tocar nunca las usadas en el fotograma actual.
const MAX_TEXTURE_BYTES: usize = 96 * 1024 * 1024;

/// Máximo de texturas subidas a la GPU por fotograma (16) para evitar tirones de interfaz
/// cuando llegan muchos emotes o fotogramas animados simultáneamente.
const MAX_UPLOADS_PER_FRAME: usize = 16;

/// Intervalo entre barridos periódicos de entradas caducadas por inactividad (30 s).
const EVICT_INTERVAL: Duration = Duration::from_secs(30);

/// Tiempo de inactividad tras el cual se liberan de RAM imágenes persistentes (10 min).
const PERSISTENT_IDLE_TTL: Duration = Duration::from_secs(600);

/// Tiempo de inactividad tras el cual se liberan miniaturas efímeras de directos (60 s).
const EPHEMERAL_IDLE_TTL: Duration = Duration::from_secs(60);

/// Límite de descargas de imágenes en vuelo simultáneas (12).
const MAX_CONCURRENT_FETCHES: usize = 12;

/// Valor inicial (offset basis) estándar de FNV-1a de 64 bits; produce nombres de caché en
/// disco deterministas entre versiones del compilador Rust (a diferencia de `DefaultHasher`).
const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;

/// Primo estándar del algoritmo FNV-1a de 64 bits.
const FNV_PRIME: u64 = 0x100000001b3;

/// Antigüedad máxima (30 días) de los archivos en la caché en disco antes de ser purgados.
const DISK_CACHE_TTL: Duration = Duration::from_secs(30 * 24 * 3600);

/// Contador monotónico para nombres de archivo `.tmp` únicos en escrituras atómicas.
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    Failed(Instant),
    Ready(Loaded),
}

struct Loaded {
    frames: Vec<(egui::TextureHandle, u32)>,
    total_ms: u32,
    size: egui::Vec2,
    bytes: usize,
    last_used: Instant,
    last_frame: u64,
    persistent: bool,
}

struct PendingUpload {
    url: String,
    kind: ImgKind,
    decoded: Decoded,
}

#[derive(Debug, PartialEq)]
enum Lookup {
    Hit(egui::TextureId, egui::Vec2),
    Pending,
    StartFetch,
}

fn frame_rgba_bytes(w: u32, h: u32) -> usize {
    (w as usize)
        .saturating_mul(h as usize)
        .saturating_mul(BYTES_PER_RGBA_PIXEL)
}

type Msg = (String, ImgKind, Result<Decoded, String>);

pub struct ImageCache {
    http: reqwest::Client,
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pending: VecDeque<PendingUpload>,
    entries: HashMap<String, Entry>,
    limit: Arc<tokio::sync::Semaphore>,
    pub animate: bool,
    /// Dibujar el primer fotograma sin pedir repintados (imágenes fuera de la vista). No
    /// cambia cómo se decodifican, a diferencia de `animate`.
    pub still: bool,
    started: Instant,
    last_evict: Instant,
    frame_seq: u64,
    max_texture_bytes: usize,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Archivo de la caché en disco donde se guarda (o guardará) la imagen de `url`.
pub fn disk_path(url: &str) -> PathBuf {
    crate::paths::cache_dir().join(format!("{:016x}.img", fnv1a_64(url.as_bytes())))
}

async fn download_bounded(
    http: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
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
    Ok(buf)
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("cache");
    let tmp = path.with_file_name(format!("{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(err) = tokio::fs::write(&tmp, bytes).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(err.into());
    }
    if let Err(err) = tokio::fs::rename(&tmp, path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(err.into());
    }
    Ok(())
}

async fn fetch_and_decode(
    http: &reqwest::Client,
    url: &str,
    kind: ImgKind,
    animated: bool,
) -> anyhow::Result<Decoded> {
    let path = disk_path(url);
    fetch_and_decode_to(http, url, kind, &path, MAX_IMAGE_BYTES, animated).await
}

async fn fetch_and_decode_to(
    http: &reqwest::Client,
    url: &str,
    kind: ImgKind,
    path: &Path,
    max_bytes: usize,
    animated: bool,
) -> anyhow::Result<Decoded> {
    let max_size = kind.max_size();
    if kind.persistent()
        && let Ok(disk_bytes) = tokio::fs::read(path).await
    {
        if disk_bytes.len() <= max_bytes {
            let decoded =
                tokio::task::spawn_blocking(move || decode(&disk_bytes, max_size, animated))
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!(e)));
            match decoded {
                Ok(img) => return Ok(img),
                Err(err) => {
                    log::debug!(
                        "caché en disco corrupta {}, se elimina y reintenta: {err}",
                        path.display()
                    );
                }
            }
        }
        let _ = tokio::fs::remove_file(path).await;
    }

    let bytes = download_bounded(http, url, max_bytes).await?;
    let (bytes, decoded) = tokio::task::spawn_blocking(move || {
        let res = decode(&bytes, max_size, animated);
        (bytes, res)
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))?;
    let decoded = decoded?;
    if kind.persistent()
        && let Err(err) = write_atomic(path, &bytes).await
    {
        log::debug!("no se pudo guardar caché en {}: {err}", path.display());
    }
    Ok(decoded)
}

impl ImageCache {
    pub fn new(http: reqwest::Client, rt: tokio::runtime::Handle, ctx: egui::Context) -> Self {
        Self::new_at(http, rt, ctx, Instant::now())
    }

    fn new_at(
        http: reqwest::Client,
        rt: tokio::runtime::Handle,
        ctx: egui::Context,
        now: Instant,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            http,
            rt,
            ctx,
            tx,
            rx,
            pending: VecDeque::new(),
            entries: HashMap::new(),
            limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_FETCHES)),
            animate: true,
            still: false,
            started: now,
            last_evict: now,
            frame_seq: 1,
            max_texture_bytes: MAX_TEXTURE_BYTES,
        }
    }

    /// Sube a la GPU las imágenes que terminaron de descargarse. Llamar una vez por fotograma.
    pub fn poll(&mut self) {
        let _ = self.poll_at(Instant::now());
    }

    /// Procesa respuestas pendientes acotando las subidas por fotograma y aplicando el
    /// presupuesto LRU. Devuelve `true` si quedan texturas en cola para el siguiente fotograma.
    fn poll_at(&mut self, now: Instant) -> bool {
        while let Ok((url, kind, result)) = self.rx.try_recv() {
            match result {
                Ok(decoded) => {
                    self.pending.push_back(PendingUpload { url, kind, decoded });
                }
                Err(err) => {
                    log::debug!("imagen {url}: {err}");
                    self.entries.insert(url, Entry::Failed(now));
                }
            }
        }

        let mut uploaded_textures = 0usize;
        while uploaded_textures < MAX_UPLOADS_PER_FRAME {
            let Some(front) = self.pending.front() else {
                break;
            };
            let needed = front.decoded.frames.len().max(1);
            if uploaded_textures > 0 && uploaded_textures + needed > MAX_UPLOADS_PER_FRAME {
                break;
            }
            let Some(item) = self.pending.pop_front() else {
                break;
            };
            uploaded_textures = uploaded_textures.saturating_add(needed);
            self.upload_decoded(item, now);
        }

        self.enforce_budget();
        if now.saturating_duration_since(self.last_evict) >= EVICT_INTERVAL {
            self.evict_at(now);
        }

        self.frame_seq = self.frame_seq.saturating_add(1);
        let more_pending = !self.pending.is_empty();
        if more_pending {
            self.ctx.request_repaint();
        }
        more_pending
    }

    fn upload_decoded(&mut self, item: PendingUpload, now: Instant) {
        let PendingUpload { url, kind, decoded } = item;
        let mut frames = Vec::with_capacity(decoded.frames.len());
        let mut size = egui::Vec2::ZERO;
        let mut bytes = 0usize;
        for (i, f) in decoded.frames.into_iter().enumerate() {
            let (w, h) = f.image.dimensions();
            size = egui::vec2(w as f32, h as f32);
            bytes = bytes.saturating_add(frame_rgba_bytes(w, h));
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [w as usize, h as usize],
                f.image.as_raw(),
            );
            let tex =
                self.ctx
                    .load_texture(format!("{url}#{i}"), color, egui::TextureOptions::LINEAR);
            frames.push((tex, f.delay_ms));
        }
        let total_ms = frames.iter().map(|(_, d)| *d).sum();
        self.entries.insert(
            url,
            Entry::Ready(Loaded {
                frames,
                total_ms,
                size,
                bytes,
                last_used: now,
                last_frame: self.frame_seq,
                persistent: kind.persistent(),
            }),
        );
    }

    fn total_texture_bytes(&self) -> usize {
        self.entries
            .values()
            .filter_map(|e| match e {
                Entry::Ready(l) => Some(l.bytes),
                Entry::Loading | Entry::Failed(_) => None,
            })
            .fold(0usize, usize::saturating_add)
    }

    /// Expulsa las texturas usadas hace más tiempo hasta volver al presupuesto `max_texture_bytes`,
    /// sin tocar nunca las entradas usadas en el fotograma actual (`last_frame == frame_seq`).
    fn enforce_budget(&mut self) {
        let mut total = self.total_texture_bytes();
        if total <= self.max_texture_bytes {
            return;
        }
        let mut candidates: Vec<(Instant, u64, String, usize)> = self
            .entries
            .iter()
            .filter_map(|(k, e)| match e {
                Entry::Ready(l) if l.last_frame != self.frame_seq => {
                    Some((l.last_used, l.last_frame, k.clone(), l.bytes))
                }
                _ => None,
            })
            .collect();
        candidates.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (_, _, key, bytes) in candidates {
            if total <= self.max_texture_bytes {
                break;
            }
            if self.entries.remove(&key).is_some() {
                total = total.saturating_sub(bytes);
            }
        }
    }

    /// Libera miniaturas que no se han usado en un rato, imágenes tras 10 min y fallos caducados.
    fn evict_at(&mut self, now: Instant) {
        self.last_evict = now;
        let current_frame = self.frame_seq;
        self.entries.retain(|_, e| match e {
            Entry::Ready(l) => {
                if l.last_frame == current_frame {
                    return true;
                }
                let idle = now.saturating_duration_since(l.last_used);
                if l.persistent {
                    idle < PERSISTENT_IDLE_TTL
                } else {
                    idle < EPHEMERAL_IDLE_TTL
                }
            }
            Entry::Failed(failed_at) => now.saturating_duration_since(*failed_at) < FAILED_RETRY,
            Entry::Loading => true,
        });
    }

    fn lookup_or_mark_loading(&mut self, url: &str, now: Instant) -> Lookup {
        match self.entries.get_mut(url) {
            Some(Entry::Ready(l)) => {
                l.last_used = now;
                l.last_frame = self.frame_seq;
                if l.frames.len() > 1 && self.animate && !self.still && l.total_ms > 0 {
                    let elapsed = now.saturating_duration_since(self.started).as_millis() as u64;
                    let mut t = (elapsed % l.total_ms as u64) as u32;
                    for (tex, delay) in &l.frames {
                        if t < *delay {
                            self.ctx.request_repaint_after(Duration::from_millis(
                                (*delay - t).max(MIN_FRAME_MS) as u64,
                            ));
                            return Lookup::Hit(tex.id(), l.size);
                        }
                        t -= delay;
                    }
                }
                match l.frames.first() {
                    Some((tex, _)) => Lookup::Hit(tex.id(), l.size),
                    None => Lookup::Pending,
                }
            }
            Some(Entry::Loading) => Lookup::Pending,
            Some(Entry::Failed(failed_at))
                if now.saturating_duration_since(*failed_at) < FAILED_RETRY =>
            {
                Lookup::Pending
            }
            Some(Entry::Failed(_)) | None => {
                self.entries.insert(url.to_string(), Entry::Loading);
                Lookup::StartFetch
            }
        }
    }

    /// Devuelve la textura (fotograma actual si es animada) y su tamaño en píxeles,
    /// o `None` mientras se descarga.
    pub fn get(&mut self, url: &str, kind: ImgKind) -> Option<(egui::TextureId, egui::Vec2)> {
        if url.is_empty() {
            return None;
        }
        match self.lookup_or_mark_loading(url, Instant::now()) {
            Lookup::Hit(id, size) => Some((id, size)),
            Lookup::Pending => None,
            Lookup::StartFetch => {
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
                    let result = fetch_and_decode(&http, &url, kind, animated)
                        .await
                        .map_err(|e| e.to_string());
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
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > DISK_CACHE_TTL);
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

    fn decoded_solid(w: u32, h: u32, frames: usize) -> Decoded {
        Decoded {
            frames: (0..frames)
                .map(|_| Frame {
                    image: RgbaImage::from_pixel(w, h, image::Rgba([1, 2, 3, 255])),
                    delay_ms: if frames > 1 { 50 } else { 0 },
                })
                .collect(),
        }
    }

    fn test_cache(t0: Instant) -> (tokio::runtime::Runtime, ImageCache) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        let cache = ImageCache::new_at(
            reqwest::Client::new(),
            rt.handle().clone(),
            egui::Context::default(),
            t0,
        );
        (rt, cache)
    }

    #[test]
    fn poll_caps_uploads_per_frame_and_queues_without_refetching() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        for i in 0..20 {
            let url = format!("https://cdn.example/{i}.png");
            cache.entries.insert(url.clone(), Entry::Loading);
            cache
                .tx
                .send((url, ImgKind::Emote, Ok(decoded_solid(4, 4, 1))))
                .expect("send");
        }
        let more = cache.poll_at(t0);
        assert!(
            more,
            "debe señalar que quedan texturas pendientes para repintar"
        );
        assert_eq!(cache.loaded_count(), MAX_UPLOADS_PER_FRAME);
        // Las pendientes siguen en Loading: no se relanza descarga mientras esperan.
        assert_eq!(
            cache.lookup_or_mark_loading("https://cdn.example/19.png", t0),
            Lookup::Pending
        );

        let more = cache.poll_at(t0 + Duration::from_millis(16));
        assert!(!more, "tras vaciar la cola no debe pedir repintado extra");
        assert_eq!(cache.loaded_count(), 20);
    }

    #[test]
    fn poll_upload_cap_handles_animated_frames_without_deadlock() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        // Dos animaciones de 10 fotogramas: la primera cabe (10 <= 16), la segunda espera (20 > 16).
        for name in ["a", "b"] {
            let url = format!("https://cdn.example/{name}.gif");
            cache.entries.insert(url.clone(), Entry::Loading);
            cache
                .tx
                .send((url, ImgKind::Emote, Ok(decoded_solid(8, 8, 10))))
                .expect("send");
        }
        // Una animación de 24 fotogramas (> 16) no debe bloquearse jamás cuando es la primera.
        let big = "https://cdn.example/big.gif".to_string();
        cache.entries.insert(big.clone(), Entry::Loading);
        cache
            .tx
            .send((big, ImgKind::Emote, Ok(decoded_solid(8, 8, 24))))
            .expect("send");

        assert!(cache.poll_at(t0));
        assert_eq!(cache.loaded_count(), 1);
        assert!(cache.poll_at(t0 + Duration::from_millis(16)));
        assert_eq!(cache.loaded_count(), 2);
        assert!(!cache.poll_at(t0 + Duration::from_millis(32)));
        assert_eq!(cache.loaded_count(), 3);
    }

    #[test]
    fn lru_budget_evicts_oldest_and_protects_current_frame() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        // Cada textura 64x64x1 RGBA ocupa 16 384 B; 2 fotogramas de 64x64 ocupan 32 768 B.
        let one = 64 * 64 * BYTES_PER_RGBA_PIXEL;

        // Fotograma 1: cargamos A, B y C en momentos crecientes.
        cache
            .tx
            .send((
                "https://cdn.example/a.png".into(),
                ImgKind::Emote,
                Ok(decoded_solid(64, 64, 1)),
            ))
            .expect("send a");
        cache.poll_at(t0);
        cache
            .tx
            .send((
                "https://cdn.example/b.png".into(),
                ImgKind::Emote,
                Ok(decoded_solid(64, 64, 1)),
            ))
            .expect("send b");
        cache.poll_at(t0 + Duration::from_secs(1));
        cache
            .tx
            .send((
                "https://cdn.example/c.png".into(),
                ImgKind::Emote,
                Ok(decoded_solid(64, 64, 2)),
            ))
            .expect("send c");
        cache.poll_at(t0 + Duration::from_secs(2));
        assert_eq!(cache.total_texture_bytes(), 4 * one);

        // En el fotograma actual tocamos A; B queda como la más antigua fuera del fotograma actual.
        assert!(matches!(
            cache.lookup_or_mark_loading("https://cdn.example/a.png", t0 + Duration::from_secs(3)),
            Lookup::Hit(_, _)
        ));
        // Presupuesto de 3 * one: hay que liberar al menos `one`, debe salir B y quedar A y C.
        cache.max_texture_bytes = 3 * one;
        cache.poll_at(t0 + Duration::from_secs(3));
        assert!(cache.entries.contains_key("https://cdn.example/a.png"));
        assert!(!cache.entries.contains_key("https://cdn.example/b.png"));
        assert!(cache.entries.contains_key("https://cdn.example/c.png"));
        assert_eq!(cache.total_texture_bytes(), 3 * one);

        // Aunque el presupuesto sea inferior al tamaño de A, si A se usa en el fotograma actual
        // NO puede ser expulsada (sí se expulsa C que no se usó en este fotograma).
        assert!(matches!(
            cache.lookup_or_mark_loading("https://cdn.example/a.png", t0 + Duration::from_secs(4)),
            Lookup::Hit(_, _)
        ));
        cache.max_texture_bytes = 1;
        cache.poll_at(t0 + Duration::from_secs(4));
        assert!(
            cache.entries.contains_key("https://cdn.example/a.png"),
            "no se debe expulsar una entrada usada en el fotograma actual"
        );
        assert!(!cache.entries.contains_key("https://cdn.example/c.png"));

        // En el siguiente fotograma sin usar A, ahora sí se expulsa para respetar el presupuesto.
        cache.poll_at(t0 + Duration::from_secs(5));
        assert!(!cache.entries.contains_key("https://cdn.example/a.png"));
        assert_eq!(cache.total_texture_bytes(), 0);
    }

    #[test]
    fn failed_entry_blocks_retry_until_failed_retry_and_evicts_when_expired() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        let url_retry = "https://cdn.example/fail-retry.png";
        let url_evict = "https://cdn.example/fail-evict.png";
        cache
            .tx
            .send((url_retry.into(), ImgKind::Emote, Err("404".into())))
            .expect("send err 1");
        cache
            .tx
            .send((url_evict.into(), ImgKind::Emote, Err("500".into())))
            .expect("send err 2");
        cache.poll_at(t0);

        let before = t0 + FAILED_RETRY - Duration::from_secs(1);
        assert_eq!(
            cache.lookup_or_mark_loading(url_retry, before),
            Lookup::Pending,
            "no debe reintentar antes de FAILED_RETRY"
        );
        cache.evict_at(before);
        assert!(cache.entries.contains_key(url_evict));

        let after = t0 + FAILED_RETRY;
        assert_eq!(
            cache.lookup_or_mark_loading(url_retry, after),
            Lookup::StartFetch,
            "debe permitir reintentar tras FAILED_RETRY"
        );
        assert!(matches!(cache.entries.get(url_retry), Some(Entry::Loading)));

        cache.evict_at(after);
        assert!(
            !cache.entries.contains_key(url_evict),
            "evict debe limpiar Entry::Failed caducados"
        );
    }

    #[test]
    fn evict_preserves_ten_minute_persistent_and_sixty_second_ephemeral_ttls() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        cache
            .tx
            .send((
                "https://cdn.example/emote.png".into(),
                ImgKind::Emote,
                Ok(decoded_solid(8, 8, 1)),
            ))
            .expect("send emote");
        cache
            .tx
            .send((
                "https://cdn.example/thumb.jpg".into(),
                ImgKind::Thumbnail,
                Ok(decoded_solid(8, 8, 1)),
            ))
            .expect("send thumb");
        cache.poll_at(t0);

        // A los 59 s siguen ambas.
        cache.evict_at(t0 + Duration::from_secs(59));
        assert!(cache.entries.contains_key("https://cdn.example/emote.png"));
        assert!(cache.entries.contains_key("https://cdn.example/thumb.jpg"));

        // A los 60 s caduca la miniatura efímera pero sigue el emote persistente.
        cache.evict_at(t0 + EPHEMERAL_IDLE_TTL);
        assert!(cache.entries.contains_key("https://cdn.example/emote.png"));
        assert!(!cache.entries.contains_key("https://cdn.example/thumb.jpg"));

        // A los 599 s sigue el emote; a los 600 s (10 min) caduca.
        cache.evict_at(t0 + PERSISTENT_IDLE_TTL - Duration::from_secs(1));
        assert!(cache.entries.contains_key("https://cdn.example/emote.png"));
        cache.evict_at(t0 + PERSISTENT_IDLE_TTL);
        assert!(!cache.entries.contains_key("https://cdn.example/emote.png"));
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

        let err = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, 1024, true).await;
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

        let err = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, 1024, true).await;
        assert!(err.is_err(), "debe cortar descarga en streaming > límite");
        assert!(!path.exists(), "no debe escribir en disco al cortarse");
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[tokio::test]
    async fn fetch_accepts_response_at_exact_limit_and_writes_disk() {
        let body = png(16, 16);
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        resp.extend_from_slice(&body);
        let url = spawn_raw_http_server(resp).await;
        let path = temp_cache_file("exact-ok");
        let http = reqwest::Client::new();

        let got = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, body.len(), true)
            .await
            .expect("exact limit must succeed");
        assert_eq!(got.frames.len(), 1);
        assert_eq!(std::fs::read(&path).expect("written to disk"), body);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[test]
    fn disk_path_uses_deterministic_fnv1a_hash() {
        assert_eq!(fnv1a_64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a_64(b"foobar"), 0x85944171f73967e8);
        let p = disk_path("https://cdn.7tv.app/emote/1/1x.webp");
        assert_eq!(
            p.file_name().and_then(|n| n.to_str()),
            Some("dcfcbafc5a0fd56e.img")
        );
    }

    #[tokio::test]
    async fn write_atomic_replaces_target_and_leaves_no_tmp_files() {
        let path = temp_cache_file("atomic-ok");
        let dir = path.parent().expect("parent").to_path_buf();

        write_atomic(&path, b"primero").await.expect("primer write");
        assert_eq!(std::fs::read(&path).expect("read 1"), b"primero");

        write_atomic(&path, b"segundo")
            .await
            .expect("reemplazo atómico");
        assert_eq!(std::fs::read(&path).expect("read 2"), b"segundo");

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no deben quedar archivos .tmp");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn corrupt_disk_cache_is_deleted_and_recovered_from_http() {
        let valid_png = png(24, 24);
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            valid_png.len()
        )
        .into_bytes();
        resp.extend_from_slice(&valid_png);
        let url = spawn_raw_http_server(resp).await;

        let path = temp_cache_file("corrupt-recover");
        std::fs::write(&path, b"bytes corruptos en cache").expect("escribir basura");

        let http = reqwest::Client::new();
        let decoded =
            fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, MAX_IMAGE_BYTES, true)
                .await
                .expect("debe borrar el archivo corrupto y recuperarse por HTTP");
        assert_eq!(decoded.frames.len(), 1);
        assert_eq!(decoded.frames[0].image.dimensions(), (24, 24));
        assert_eq!(std::fs::read(&path).expect("caché reemplazada"), valid_png);
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }

    #[tokio::test]
    async fn corrupt_disk_cache_is_deleted_even_when_http_retry_fails() {
        let resp =
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec();
        let url = spawn_raw_http_server(resp).await;

        let path = temp_cache_file("corrupt-fail");
        std::fs::write(&path, b"basura truncada").expect("escribir basura");

        let http = reqwest::Client::new();
        let err =
            fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, MAX_IMAGE_BYTES, true).await;
        assert!(err.is_err(), "HTTP 500 debe devolver error");
        assert!(
            !path.exists(),
            "el archivo corrupto debe quedar borrado de disco aunque falle el reintento HTTP"
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("parent"));
    }
}
