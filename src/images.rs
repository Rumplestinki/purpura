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

/// Tamaño máximo aceptado al descargar una imagen remota (8 MiB). Suficiente para emotes
/// animados grandes y miniaturas en alta calidad, evitando respuestas abusivas o infinitas.
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// Bytes por píxel en las texturas RGBA8 sin premultiplicar que sube egui.
const BYTES_PER_RGBA_PIXEL: usize = 4;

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

/// Espera inicial (60 s) antes de reintentar una URL cuya descarga o decodificación falló;
/// evita martillear recursos caídos y permite recuperación automática tras cortes breves.
const FAILED_RETRY: Duration = Duration::from_secs(60);

/// Espera máxima (30 min) para el retroceso exponencial de URLs fallidas; evita reintentar
/// indefinidamente cada 60 s emotes 404, corruptos o mayores de 8 MiB y sirve también como
/// margen adicional de inactividad tras vencer la espera antes de purgar la entrada.
const FAILED_RETRY_MAX: Duration = Duration::from_secs(30 * 60);

/// Desplazamiento máximo del factor exponencial de reintentos (`2^5 = 32`): con `FAILED_RETRY`
/// de 60 s, `60 s * 32 = 1920 s` ya supera el tope `FAILED_RETRY_MAX` (1800 s) y evita
/// desbordamientos en `checked_shl`.
const MAX_BACKOFF_SHIFT: u32 = 5;

/// Presupuesto máximo de memoria RGBA estimada en texturas cargadas (96 MiB =
/// `ancho * alto * 4 * fotogramas`). Acota la RAM/VRAM en sesiones largas expulsando las
/// entradas menos recientes sin tocar nunca las usadas en el pintado actual.
const MAX_TEXTURE_BYTES: usize = 96 * 1024 * 1024;

/// Porcentaje objetivo del presupuesto al que baja la expulsión LRU (85 %) tras superar
/// `MAX_TEXTURE_BYTES`; evita ordenar y expulsar de una en una en cada fotograma al operar
/// pegado al límite.
const LRU_TARGET_PERCENT: usize = 85;

/// Máximo de texturas subidas a la GPU por fotograma (16) para evitar tirones de interfaz
/// cuando llegan muchos emotes o fotogramas animados simultáneamente. La primera imagen
/// pendiente de cada fotograma se sube siempre entera aunque tenga más de
/// `MAX_UPLOADS_PER_FRAME` fotogramas, para evitar que una animación grande se quede atascada.
const MAX_UPLOADS_PER_FRAME: usize = 16;

/// Intervalo entre barridos periódicos de entradas caducadas por inactividad (30 s): lo bastante
/// frecuente para limpiar miniaturas efímeras de 60 s sin recorrer el mapa en cada fotograma.
const EVICT_INTERVAL: Duration = Duration::from_secs(30);

/// Tiempo de inactividad tras el cual se liberan de RAM imágenes persistentes (10 min):
/// mantiene emotes y avatares del directo actual sin retener indefinidamente los de canales
/// ya cerrados.
const PERSISTENT_IDLE_TTL: Duration = Duration::from_secs(600);

/// Tiempo de inactividad tras el cual se liberan miniaturas efímeras de directos (60 s):
/// cambian con frecuencia, así que conviene soltarlas pronto al salir de pantalla.
const EPHEMERAL_IDLE_TTL: Duration = Duration::from_secs(60);

/// Límite de descargas de imágenes en vuelo simultáneas (12): permite rellenar rápido una
/// pantalla con emotes y miniaturas sin saturar conexiones ni ancho de banda con los CDN.
const MAX_CONCURRENT_FETCHES: usize = 12;

/// Valor inicial (offset basis) estándar de FNV-1a de 64 bits; produce nombres de caché en
/// disco deterministas entre versiones del compilador Rust (a diferencia de `DefaultHasher`).
const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;

/// Primo estándar del algoritmo FNV-1a de 64 bits.
const FNV_PRIME: u64 = 0x100000001b3;

/// Antigüedad máxima (30 días) de los archivos en la caché en disco antes de ser purgados:
/// conserva emotes y avatares habituales entre sesiones y limpia automáticamente archivos
/// viejos o huérfanos sin que la carpeta crezca sin límite.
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

    /// Tiempo máximo sin uso antes de liberar la textura de RAM según su tipo.
    fn idle_ttl(self) -> Duration {
        if self.persistent() {
            PERSISTENT_IDLE_TTL
        } else {
            EPHEMERAL_IDLE_TTL
        }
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

enum Entry {
    Loading { prev_attempts: u32 },
    Failed { at: Instant, attempts: u32 },
    Ready(Loaded),
}

impl Entry {
    /// Espera exponencial tras un fallo: `FAILED_RETRY * 2^(attempts - 1)` con tope en
    /// `FAILED_RETRY_MAX` (60 s, 120 s, 240 s, 480 s, 960 s, 1800 s…).
    fn retry_delay(attempts: u32) -> Duration {
        let exp = attempts.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
        let factor = 1u32.checked_shl(exp).unwrap_or(u32::MAX);
        FAILED_RETRY.saturating_mul(factor).min(FAILED_RETRY_MAX)
    }

    /// Indica si una entrada fallida ya cumplió su tiempo de espera para reintentarse.
    fn can_retry(&self, now: Instant) -> bool {
        match self {
            Entry::Failed { at, attempts } => {
                now.saturating_duration_since(*at) >= Self::retry_delay(*attempts)
            }
            Entry::Loading { .. } | Entry::Ready(_) => false,
        }
    }

    /// Indica si una entrada fallida lleva `FAILED_RETRY_MAX` de inactividad adicional después de
    /// haber vencido su espera exponencial y puede purgarse sin reiniciar el retroceso activo.
    fn is_stale_failure(&self, now: Instant) -> bool {
        match self {
            Entry::Failed { at, attempts } => {
                let stale_after = Self::retry_delay(*attempts).saturating_add(FAILED_RETRY_MAX);
                now.saturating_duration_since(*at) >= stale_after
            }
            Entry::Loading { .. } | Entry::Ready(_) => false,
        }
    }
}

struct Loaded {
    frames: Vec<(egui::TextureHandle, u32)>,
    total_ms: u32,
    size: egui::Vec2,
    bytes: usize,
    last_used: Instant,
    last_paint_seq: u64,
    kind: ImgKind,
}

struct ImageItem<T> {
    url: String,
    kind: ImgKind,
    payload: T,
}

type FetchedImage = ImageItem<Result<Decoded, String>>;
type PendingUpload = ImageItem<Decoded>;

struct EvictCandidate {
    last_used: Instant,
    last_paint_seq: u64,
    key: String,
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

pub struct ImageCache {
    http: reqwest::Client,
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    tx: Sender<FetchedImage>,
    rx: Receiver<FetchedImage>,
    pending: VecDeque<PendingUpload>,
    entries: HashMap<String, Entry>,
    texture_bytes: usize,
    limit: Arc<tokio::sync::Semaphore>,
    pub animate: bool,
    /// Dibujar el primer fotograma sin pedir repintados (imágenes fuera de la vista). No
    /// cambia cómo se decodifican, a diferencia de `animate`.
    pub still: bool,
    started: Instant,
    last_evict: Instant,
    paint_seq: u64,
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

fn ensure_https(url: &reqwest::Url) -> anyhow::Result<()> {
    anyhow::ensure!(
        url.scheme() == "https",
        "se rechazó respuesta sin HTTPS tras posibles redirecciones: {url}"
    );
    Ok(())
}

async fn download_bounded(
    http: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    download_bounded_inner(http, url, max_bytes, true).await
}

async fn download_bounded_inner(
    http: &reqwest::Client,
    url: &str,
    max_bytes: usize,
    require_https: bool,
) -> anyhow::Result<Vec<u8>> {
    let mut resp = http.get(url).send().await?.error_for_status()?;
    if require_https {
        ensure_https(resp.url())?;
    }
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

async fn remove_disk_cache_file(path: &Path) {
    if let Err(err) = tokio::fs::remove_file(path).await {
        log::debug!(
            "no se pudo borrar el archivo de caché {}: {err}",
            path.display()
        );
    }
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("cache");
    let tmp = path.with_file_name(format!("{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(err) = tokio::fs::write(&tmp, bytes).await {
        remove_disk_cache_file(&tmp).await;
        return Err(err.into());
    }
    if let Err(err) = tokio::fs::rename(&tmp, path).await {
        remove_disk_cache_file(&tmp).await;
        return Err(err.into());
    }
    Ok(())
}

fn disk_cache_too_big(meta_len: u64, max_bytes: usize) -> bool {
    meta_len > max_bytes as u64
}

/// Lee `path` solo si su tamaño en metadatos no supera `max_bytes`; si lo supera, elimina el
/// archivo sin invocar `read_fn` ni cargarlo en memoria.
async fn read_disk_bytes_if_bounded<F, Fut>(
    path: &Path,
    max_bytes: usize,
    read_fn: F,
) -> Option<Vec<u8>>
where
    F: FnOnce(&Path) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<u8>>>,
{
    let meta = tokio::fs::metadata(path).await.ok()?;
    if disk_cache_too_big(meta.len(), max_bytes) {
        log::debug!(
            "caché en disco supera el límite ({} B > {max_bytes} B) en {}, se elimina sin leer",
            meta.len(),
            path.display()
        );
        remove_disk_cache_file(path).await;
        return None;
    }
    read_fn(path).await.ok()
}

async fn read_disk_cache(
    path: &Path,
    max_size: (u32, u32),
    max_bytes: usize,
    animated: bool,
) -> Option<Decoded> {
    let disk_bytes =
        read_disk_bytes_if_bounded(path, max_bytes, |p| tokio::fs::read(p.to_path_buf())).await?;
    let decoded = tokio::task::spawn_blocking(move || decode(&disk_bytes, max_size, animated))
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!(e)));
    match decoded {
        Ok(img) => Some(img),
        Err(err) => {
            log::debug!(
                "caché en disco corrupta {}, se elimina y reintenta: {err}",
                path.display()
            );
            remove_disk_cache_file(path).await;
            None
        }
    }
}

async fn fetch_and_decode(
    http: &reqwest::Client,
    url: &str,
    kind: ImgKind,
    animated: bool,
) -> anyhow::Result<Decoded> {
    let path = disk_path(url);
    fetch_and_decode_to(http, url, kind, &path, MAX_IMAGE_BYTES, animated, true).await
}

async fn fetch_and_decode_to(
    http: &reqwest::Client,
    url: &str,
    kind: ImgKind,
    path: &Path,
    max_bytes: usize,
    animated: bool,
    require_https: bool,
) -> anyhow::Result<Decoded> {
    let max_size = kind.max_size();
    if kind.persistent()
        && let Some(img) = read_disk_cache(path, max_size, max_bytes, animated).await
    {
        return Ok(img);
    }

    let bytes = if require_https {
        download_bounded(http, url, max_bytes).await?
    } else {
        download_bounded_inner(http, url, max_bytes, false).await?
    };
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
            texture_bytes: 0,
            limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_FETCHES)),
            animate: true,
            still: false,
            started: now,
            last_evict: now,
            paint_seq: 1,
            max_texture_bytes: MAX_TEXTURE_BYTES,
        }
    }

    fn insert_entry(&mut self, url: String, entry: Entry) {
        let added = match &entry {
            Entry::Ready(l) => l.bytes,
            Entry::Loading { .. } | Entry::Failed { .. } => 0,
        };
        if let Some(Entry::Ready(old)) = self.entries.insert(url, entry) {
            debug_assert!(
                self.texture_bytes >= old.bytes,
                "deriva en texture_bytes: {} < {}",
                self.texture_bytes,
                old.bytes
            );
            self.texture_bytes = self.texture_bytes.saturating_sub(old.bytes);
        }
        self.texture_bytes = self.texture_bytes.saturating_add(added);
    }

    fn remove_entry(&mut self, key: &str) {
        if let Some(Entry::Ready(old)) = self.entries.remove(key) {
            debug_assert!(
                self.texture_bytes >= old.bytes,
                "deriva en texture_bytes: {} < {}",
                self.texture_bytes,
                old.bytes
            );
            self.texture_bytes = self.texture_bytes.saturating_sub(old.bytes);
        }
    }

    fn record_failure(&mut self, url: String, now: Instant) {
        let prev = match self.entries.get(&url) {
            Some(Entry::Loading { prev_attempts }) => *prev_attempts,
            Some(Entry::Failed { attempts, .. }) => *attempts,
            _ => 0,
        };
        self.insert_entry(
            url,
            Entry::Failed {
                at: now,
                attempts: prev.saturating_add(1),
            },
        );
    }

    /// Sube a la GPU las imágenes que terminaron de descargarse. Llamar una vez por fotograma.
    pub fn poll(&mut self) {
        let _ = self.poll_at(Instant::now());
    }

    /// Procesa respuestas pendientes acotando las subidas por fotograma y aplicando el
    /// presupuesto LRU. Devuelve `true` si quedan texturas en cola para el siguiente fotograma.
    fn poll_at(&mut self, now: Instant) -> bool {
        while let Ok(FetchedImage { url, kind, payload }) = self.rx.try_recv() {
            match payload {
                Ok(decoded) => self.pending.push_back(PendingUpload {
                    url,
                    kind,
                    payload: decoded,
                }),
                Err(err) => {
                    log::debug!("imagen {url}: {err}");
                    self.record_failure(url, now);
                }
            }
        }

        let mut uploaded_textures = 0usize;
        while uploaded_textures < MAX_UPLOADS_PER_FRAME {
            let Some(front) = self.pending.front() else {
                break;
            };
            let needed = front.payload.frames.len().max(1);
            if uploaded_textures > 0 && uploaded_textures + needed > MAX_UPLOADS_PER_FRAME {
                break;
            }
            let Some(item) = self.pending.pop_front() else {
                break;
            };
            uploaded_textures = uploaded_textures.saturating_add(needed);
            self.upload_decoded(item, now);
        }

        if uploaded_textures > 0 {
            self.enforce_budget();
        }
        if now.saturating_duration_since(self.last_evict) >= EVICT_INTERVAL {
            self.evict_at(now);
        }

        self.paint_seq = self.paint_seq.saturating_add(1);
        let more_pending = !self.pending.is_empty();
        if more_pending {
            self.ctx.request_repaint();
        }
        more_pending
    }

    fn upload_decoded(&mut self, item: PendingUpload, now: Instant) {
        let PendingUpload {
            url,
            kind,
            payload: decoded,
        } = item;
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
        self.insert_entry(
            url,
            Entry::Ready(Loaded {
                frames,
                total_ms,
                size,
                bytes,
                last_used: now,
                last_paint_seq: self.paint_seq,
                kind,
            }),
        );
    }

    #[cfg(test)]
    fn recompute_texture_bytes(&self) -> usize {
        self.entries
            .values()
            .filter_map(|e| match e {
                Entry::Ready(l) => Some(l.bytes),
                Entry::Loading { .. } | Entry::Failed { .. } => None,
            })
            .fold(0usize, usize::saturating_add)
    }

    /// Expulsa las texturas usadas hace más tiempo hasta bajar al `LRU_TARGET_PERCENT` % de
    /// `max_texture_bytes`, sin tocar nunca las entradas usadas en el pintado actual
    /// (`last_paint_seq == paint_seq`).
    fn enforce_budget(&mut self) {
        if self.texture_bytes <= self.max_texture_bytes {
            return;
        }
        let target = self.max_texture_bytes.saturating_mul(LRU_TARGET_PERCENT) / 100;
        let mut candidates: Vec<EvictCandidate> = self
            .entries
            .iter()
            .filter_map(|(k, e)| match e {
                Entry::Ready(l) if l.last_paint_seq != self.paint_seq => Some(EvictCandidate {
                    last_used: l.last_used,
                    last_paint_seq: l.last_paint_seq,
                    key: k.clone(),
                }),
                _ => None,
            })
            .collect();
        candidates.sort_by(|a, b| {
            a.last_used
                .cmp(&b.last_used)
                .then_with(|| a.last_paint_seq.cmp(&b.last_paint_seq))
                .then_with(|| a.key.cmp(&b.key))
        });
        for candidate in candidates {
            if self.texture_bytes <= target {
                break;
            }
            self.remove_entry(&candidate.key);
        }
    }

    /// Libera miniaturas que no se han usado en un rato, imágenes tras 10 min y fallos inactivos.
    fn evict_at(&mut self, now: Instant) {
        self.last_evict = now;
        let current_paint = self.paint_seq;
        let mut removed_bytes = 0usize;
        self.entries.retain(|_, e| {
            let keep = match e {
                Entry::Ready(l) => {
                    l.last_paint_seq == current_paint
                        || now.saturating_duration_since(l.last_used) < l.kind.idle_ttl()
                }
                Entry::Failed { .. } => !e.is_stale_failure(now),
                Entry::Loading { .. } => true,
            };
            if !keep && let Entry::Ready(l) = e {
                removed_bytes = removed_bytes.saturating_add(l.bytes);
            }
            keep
        });
        debug_assert!(
            self.texture_bytes >= removed_bytes,
            "deriva en texture_bytes: {} < {}",
            self.texture_bytes,
            removed_bytes
        );
        self.texture_bytes = self.texture_bytes.saturating_sub(removed_bytes);
    }

    fn lookup_or_mark_loading(&mut self, url: &str, now: Instant) -> Lookup {
        match self.entries.get_mut(url) {
            Some(Entry::Ready(l)) => {
                l.last_used = now;
                l.last_paint_seq = self.paint_seq;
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
            Some(Entry::Loading { .. }) => Lookup::Pending,
            Some(entry @ Entry::Failed { .. }) if !entry.can_retry(now) => Lookup::Pending,
            Some(Entry::Failed { attempts, .. }) => {
                let prev_attempts = *attempts;
                self.insert_entry(url.to_string(), Entry::Loading { prev_attempts });
                Lookup::StartFetch
            }
            None => {
                self.insert_entry(url.to_string(), Entry::Loading { prev_attempts: 0 });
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
                    let _ = tx.send(FetchedImage {
                        url,
                        kind,
                        payload: result,
                    });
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
            .expect("crear runtime tokio");
        let cache = ImageCache::new_at(
            reqwest::Client::new(),
            rt.handle().clone(),
            egui::Context::default(),
            t0,
        );
        (rt, cache)
    }

    fn send_fetched(
        cache: &ImageCache,
        url: impl Into<String>,
        kind: ImgKind,
        payload: Result<Decoded, String>,
    ) {
        cache
            .tx
            .send(FetchedImage {
                url: url.into(),
                kind,
                payload,
            })
            .expect("enviar respuesta al canal");
    }

    #[test]
    fn poll_caps_uploads_per_frame_and_queues_without_refetching() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        for i in 0..20 {
            let url = format!("https://cdn.example/{i}.png");
            cache.insert_entry(url.clone(), Entry::Loading { prev_attempts: 0 });
            send_fetched(&cache, url, ImgKind::Emote, Ok(decoded_solid(4, 4, 1)));
        }
        let more = cache.poll_at(t0);
        assert!(
            more,
            "debe señalar que quedan texturas pendientes para repintar"
        );
        assert_eq!(cache.loaded_count(), MAX_UPLOADS_PER_FRAME);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
        // Las pendientes siguen en Loading: no se relanza descarga mientras esperan.
        assert_eq!(
            cache.lookup_or_mark_loading("https://cdn.example/19.png", t0),
            Lookup::Pending
        );

        let more = cache.poll_at(t0 + Duration::from_millis(16));
        assert!(!more, "tras vaciar la cola no debe pedir repintado extra");
        assert_eq!(cache.loaded_count(), 20);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }

    #[test]
    fn poll_upload_cap_handles_animated_frames_without_deadlock() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        // Dos animaciones de 10 fotogramas: la primera cabe (10 <= 16), la segunda espera (20 > 16).
        for name in ["a", "b"] {
            let url = format!("https://cdn.example/{name}.gif");
            cache.insert_entry(url.clone(), Entry::Loading { prev_attempts: 0 });
            send_fetched(&cache, url, ImgKind::Emote, Ok(decoded_solid(8, 8, 10)));
        }
        // Una animación de 24 fotogramas (> 16) no debe bloquearse jamás cuando es la primera.
        let big = "https://cdn.example/big.gif".to_string();
        cache.insert_entry(big.clone(), Entry::Loading { prev_attempts: 0 });
        send_fetched(&cache, big, ImgKind::Emote, Ok(decoded_solid(8, 8, 24)));

        assert!(cache.poll_at(t0));
        assert_eq!(cache.loaded_count(), 1);
        assert!(cache.poll_at(t0 + Duration::from_millis(16)));
        assert_eq!(cache.loaded_count(), 2);
        assert!(!cache.poll_at(t0 + Duration::from_millis(32)));
        assert_eq!(cache.loaded_count(), 3);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }

    #[test]
    fn lru_budget_evicts_oldest_and_protects_current_frame() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        // Cada textura 64x64x1 RGBA ocupa 16 384 B; 2 fotogramas de 64x64 ocupan 32 768 B.
        let one = 64 * 64 * BYTES_PER_RGBA_PIXEL;

        // Cargamos A (1*one), B (2*one) y C (1*one) en pintados sucesivos: total = 4*one.
        send_fetched(
            &cache,
            "https://cdn.example/a.png",
            ImgKind::Emote,
            Ok(decoded_solid(64, 64, 1)),
        );
        cache.poll_at(t0);
        send_fetched(
            &cache,
            "https://cdn.example/b.png",
            ImgKind::Emote,
            Ok(decoded_solid(64, 64, 2)),
        );
        cache.poll_at(t0 + Duration::from_secs(1));
        send_fetched(
            &cache,
            "https://cdn.example/c.png",
            ImgKind::Emote,
            Ok(decoded_solid(64, 64, 1)),
        );
        cache.poll_at(t0 + Duration::from_secs(2));
        assert_eq!(cache.texture_bytes, 4 * one);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // En el pintado actual tocamos A; B queda como la más antigua fuera del pintado actual.
        assert!(matches!(
            cache.lookup_or_mark_loading("https://cdn.example/a.png", t0 + Duration::from_secs(3)),
            Lookup::Hit(_, _)
        ));
        // Presupuesto 3*one (objetivo 85 % = 2.55*one): al expulsar B (2*one) baja a 2*one <= 2.55*one.
        cache.max_texture_bytes = 3 * one;
        cache.enforce_budget();
        cache.poll_at(t0 + Duration::from_secs(3));
        assert!(cache.entries.contains_key("https://cdn.example/a.png"));
        assert!(!cache.entries.contains_key("https://cdn.example/b.png"));
        assert!(cache.entries.contains_key("https://cdn.example/c.png"));
        assert_eq!(cache.texture_bytes, 2 * one);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // Aunque el presupuesto sea inferior al tamaño de A, si A se usa en el pintado actual
        // NO puede ser expulsada (sí se expulsa C que no se usó en este pintado).
        assert!(matches!(
            cache.lookup_or_mark_loading("https://cdn.example/a.png", t0 + Duration::from_secs(4)),
            Lookup::Hit(_, _)
        ));
        cache.max_texture_bytes = 1;
        cache.enforce_budget();
        cache.poll_at(t0 + Duration::from_secs(4));
        assert!(
            cache.entries.contains_key("https://cdn.example/a.png"),
            "no se debe expulsar una entrada usada en el pintado actual"
        );
        assert!(!cache.entries.contains_key("https://cdn.example/c.png"));
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // En el siguiente pintado sin usar A, ahora sí se expulsa para respetar el presupuesto.
        cache.enforce_budget();
        cache.poll_at(t0 + Duration::from_secs(5));
        assert!(!cache.entries.contains_key("https://cdn.example/a.png"));
        assert_eq!(cache.texture_bytes, 0);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }

    #[test]
    fn lru_hysteresis_evicts_down_to_85_percent_without_touching_current_paint() {
        let mut now = Instant::now();
        let (_rt, mut cache) = test_cache(now);
        let one = 64 * 64 * BYTES_PER_RGBA_PIXEL;
        cache.max_texture_bytes = 10 * one;

        // Cargamos 10 entradas en pintados sucesivos (total = 10 * one, justo en el presupuesto).
        for i in 0..10 {
            send_fetched(
                &cache,
                format!("https://cdn.example/h{i}.png"),
                ImgKind::Emote,
                Ok(decoded_solid(64, 64, 1)),
            );
            cache.poll_at(now);
            assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
            now += Duration::from_secs(1);
        }
        assert_eq!(cache.loaded_count(), 10);

        // Sobrescribir h9 con 2 fotogramas y volver a 1 comprueba que texture_bytes no se desajusta.
        send_fetched(
            &cache,
            "https://cdn.example/h9.png",
            ImgKind::Emote,
            Ok(decoded_solid(64, 64, 2)),
        );
        // Subimos temporalmente el presupuesto para comprobar solo el reemplazo.
        cache.max_texture_bytes = 12 * one;
        cache.poll_at(now);
        assert_eq!(cache.texture_bytes, 11 * one);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
        send_fetched(
            &cache,
            "https://cdn.example/h9.png",
            ImgKind::Emote,
            Ok(decoded_solid(64, 64, 1)),
        );
        cache.poll_at(now + Duration::from_secs(1));
        assert_eq!(cache.texture_bytes, 10 * one);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
        cache.max_texture_bytes = 10 * one;
        now += Duration::from_secs(2);

        // Protegemos h0 (la más antigua) en el pintado actual y añadimos h10 para superar el límite.
        assert!(matches!(
            cache.lookup_or_mark_loading("https://cdn.example/h0.png", now),
            Lookup::Hit(_, _)
        ));
        send_fetched(
            &cache,
            "https://cdn.example/h10.png",
            ImgKind::Emote,
            Ok(decoded_solid(64, 64, 1)),
        );
        cache.poll_at(now);

        // 85 % de 10*one es 8.5*one => deben quedar 8 entradas (salen h1, h2 y h3; h0 sigue viva).
        assert_eq!(
            cache.loaded_count(),
            8,
            "al superar el presupuesto la histéresis debe bajar al 85 % (8 entradas)"
        );
        assert!(
            cache.entries.contains_key("https://cdn.example/h0.png"),
            "h0 usada en el pintado actual no debe expulsarse"
        );
        for evicted in ["h1", "h2", "h3"] {
            assert!(
                !cache
                    .entries
                    .contains_key(&format!("https://cdn.example/{evicted}.png")),
                "{evicted} debía expulsarse por ser de las más antiguas"
            );
        }
        assert_eq!(cache.texture_bytes, 8 * one);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }

    #[test]
    fn failed_entry_blocks_retry_until_failed_retry_and_evicts_when_expired() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        let url_retry = "https://cdn.example/fail-retry.png";
        let url_evict = "https://cdn.example/fail-evict.png";
        send_fetched(&cache, url_retry, ImgKind::Emote, Err("404".into()));
        send_fetched(&cache, url_evict, ImgKind::Emote, Err("500".into()));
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
        assert!(matches!(
            cache.entries.get(url_retry),
            Some(Entry::Loading { prev_attempts: 1 })
        ));

        // A los 60 s evict_at conserva url_evict para no perder attempts si vuelve a pedirse.
        cache.evict_at(after);
        assert!(
            cache.entries.contains_key(url_evict),
            "evict no debe purgar Entry::Failed al vencer FAILED_RETRY"
        );

        // Pasado retry_delay(1) + FAILED_RETRY_MAX de inactividad, evict_at sí lo purga.
        cache.evict_at(t0 + FAILED_RETRY + FAILED_RETRY_MAX - Duration::from_secs(1));
        assert!(
            cache.entries.contains_key(url_evict),
            "evict no debe purgar Entry::Failed antes de retry_delay + FAILED_RETRY_MAX"
        );
        cache.evict_at(t0 + FAILED_RETRY + FAILED_RETRY_MAX);
        assert!(
            !cache.entries.contains_key(url_evict),
            "evict debe limpiar Entry::Failed inactivos tras retry_delay + FAILED_RETRY_MAX"
        );
    }

    #[test]
    fn failed_entry_applies_exponential_backoff_up_to_max() {
        let mut now = Instant::now();
        let (_rt, mut cache) = test_cache(now);
        let url = "https://cdn.example/backoff.png";

        // Secuencia esperada tras cada fallo consecutivo: 60, 120, 240, 480, 960, 1800, 1800 s.
        let expected_secs = [60u64, 120, 240, 480, 960, 1800, 1800];
        assert_eq!(cache.lookup_or_mark_loading(url, now), Lookup::StartFetch);

        for wait_secs in expected_secs {
            send_fetched(&cache, url, ImgKind::Emote, Err("404".into()));
            cache.poll_at(now);

            let wait = Duration::from_secs(wait_secs);
            let just_before = now + wait - Duration::from_secs(1);
            // Pasar por poll_at y evict_at antes de cumplir la espera no debe perder el contador.
            cache.poll_at(just_before);
            cache.evict_at(just_before);
            assert_eq!(
                cache.lookup_or_mark_loading(url, just_before),
                Lookup::Pending,
                "no debe reintentar antes de {wait_secs} s"
            );

            now += wait;
            // Incluso un evict_at justo al vencimiento (incluido el tope de 1800 s) no debe
            // purgar la entrada ni reiniciar attempts antes de get.
            cache.poll_at(now);
            cache.evict_at(now);
            assert!(
                cache.entries.contains_key(url),
                "evict no debe purgar el fallo justo al cumplirse {wait_secs} s"
            );
            assert_eq!(
                cache.lookup_or_mark_loading(url, now),
                Lookup::StartFetch,
                "debe reintentar al cumplirse {wait_secs} s"
            );
        }

        // Tras un fallo adicional en el tope, si nadie vuelve a pedir la URL durante
        // retry_delay + FAILED_RETRY_MAX (1800 s + 1800 s), evict_at sí la purga.
        send_fetched(&cache, url, ImgKind::Emote, Err("404".into()));
        cache.poll_at(now);
        let stale_at = now + FAILED_RETRY_MAX + FAILED_RETRY_MAX;
        cache.evict_at(stale_at - Duration::from_secs(1));
        assert!(
            cache.entries.contains_key(url),
            "no debe purgarse antes de retry_delay + FAILED_RETRY_MAX"
        );
        cache.evict_at(stale_at);
        assert!(
            !cache.entries.contains_key(url),
            "debe purgarse tras retry_delay + FAILED_RETRY_MAX de inactividad"
        );
    }

    #[test]
    fn evict_preserves_ten_minute_persistent_and_sixty_second_ephemeral_ttls() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        send_fetched(
            &cache,
            "https://cdn.example/emote.png",
            ImgKind::Emote,
            Ok(decoded_solid(8, 8, 1)),
        );
        send_fetched(
            &cache,
            "https://cdn.example/thumb.jpg",
            ImgKind::Thumbnail,
            Ok(decoded_solid(8, 8, 1)),
        );
        cache.poll_at(t0);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // A los 59 s siguen ambas.
        cache.evict_at(t0 + Duration::from_secs(59));
        assert!(cache.entries.contains_key("https://cdn.example/emote.png"));
        assert!(cache.entries.contains_key("https://cdn.example/thumb.jpg"));
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // A los 60 s caduca la miniatura efímera pero sigue el emote persistente.
        cache.evict_at(t0 + EPHEMERAL_IDLE_TTL);
        assert!(cache.entries.contains_key("https://cdn.example/emote.png"));
        assert!(!cache.entries.contains_key("https://cdn.example/thumb.jpg"));
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // A los 599 s sigue el emote; a los 600 s (10 min) caduca.
        cache.evict_at(t0 + PERSISTENT_IDLE_TTL - Duration::from_secs(1));
        assert!(cache.entries.contains_key("https://cdn.example/emote.png"));
        cache.evict_at(t0 + PERSISTENT_IDLE_TTL);
        assert!(!cache.entries.contains_key("https://cdn.example/emote.png"));
        assert_eq!(cache.texture_bytes, 0);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode(b"no soy una imagen", (10, 10), true).is_err());
    }

    async fn spawn_raw_http_server(response: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("enlazar socket tcp local");
        let addr = listener.local_addr().expect("obtener dirección local");
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let response = response.clone();
                tokio::spawn(async move {
                    let mut req = [0u8; 1024];
                    let _ = sock.read(&mut req).await;
                    let _ = sock.write_all(&response).await;
                    let _ = sock.shutdown().await;
                });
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

        let err = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, 1024, true, false).await;
        assert!(err.is_err(), "debe rechazar Content-Length > límite");
        assert!(!path.exists(), "no debe escribir en disco al rechazarse");
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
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

        let err = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, 1024, true, false).await;
        assert!(err.is_err(), "debe cortar descarga en streaming > límite");
        assert!(!path.exists(), "no debe escribir en disco al cortarse");
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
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

        let got = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, body.len(), true, false)
            .await
            .expect("el tamaño exactamente en el límite debe aceptarse");
        assert_eq!(got.frames.len(), 1);
        assert_eq!(
            std::fs::read(&path).expect("archivo escrito en disco"),
            body
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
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
        let dir = path.parent().expect("carpeta padre").to_path_buf();

        write_atomic(&path, b"primero")
            .await
            .expect("primera escritura");
        assert_eq!(std::fs::read(&path).expect("primera lectura"), b"primero");

        write_atomic(&path, b"segundo")
            .await
            .expect("reemplazo atómico");
        assert_eq!(std::fs::read(&path).expect("segunda lectura"), b"segundo");

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("listar carpeta temporal")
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
        let decoded = fetch_and_decode_to(
            &http,
            &url,
            ImgKind::Emote,
            &path,
            MAX_IMAGE_BYTES,
            true,
            false,
        )
        .await
        .expect("debe borrar el archivo corrupto y recuperarse por HTTP");
        assert_eq!(decoded.frames.len(), 1);
        assert_eq!(decoded.frames[0].image.dimensions(), (24, 24));
        assert_eq!(std::fs::read(&path).expect("caché reemplazada"), valid_png);
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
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
        let err = fetch_and_decode_to(
            &http,
            &url,
            ImgKind::Emote,
            &path,
            MAX_IMAGE_BYTES,
            true,
            false,
        )
        .await;
        assert!(err.is_err(), "HTTP 500 debe devolver error");
        assert!(
            !path.exists(),
            "el archivo corrupto debe quedar borrado de disco aunque falle el reintento HTTP"
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
    }

    #[test]
    fn ensure_https_accepts_https_and_rejects_http() {
        let https_url =
            reqwest::Url::parse("https://cdn.7tv.app/emote/1/1x.webp").expect("url https válida");
        assert!(ensure_https(&https_url).is_ok());

        let http_url =
            reqwest::Url::parse("http://cdn.7tv.app/emote/1/1x.webp").expect("url http válida");
        let err = ensure_https(&http_url).expect_err("debe rechazar url http");
        assert!(
            err.to_string().contains("sin HTTPS"),
            "el mensaje de error debe mencionar sin HTTPS: {err}"
        );
    }

    #[tokio::test]
    async fn disk_cache_too_big_boundaries_and_skips_reader_when_oversized() {
        use std::sync::atomic::AtomicBool;

        assert!(!disk_cache_too_big(MAX_IMAGE_BYTES as u64, MAX_IMAGE_BYTES));
        assert!(disk_cache_too_big(
            MAX_IMAGE_BYTES as u64 + 1,
            MAX_IMAGE_BYTES
        ));
        assert!(disk_cache_too_big(u64::MAX, MAX_IMAGE_BYTES));

        let path = temp_cache_file("skip-reader");
        std::fs::write(&path, vec![b'Z'; 129]).expect("escribir archivo de prueba");
        let reader_called = AtomicBool::new(false);
        let got = read_disk_bytes_if_bounded(&path, 128, |_| {
            reader_called.store(true, Ordering::SeqCst);
            async { Ok(Vec::new()) }
        })
        .await;
        assert!(got.is_none(), "debe descartar el archivo por metadatos");
        assert!(
            !reader_called.load(Ordering::SeqCst),
            "no debe invocar al lector cuando meta.len() > max_bytes"
        );
        assert!(
            !path.exists(),
            "debe eliminar el archivo sobredimensionado sin leerlo"
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
    }

    #[tokio::test]
    async fn download_bounded_rejects_http_scheme_in_production_mode() {
        let body = png(8, 8);
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        resp.extend_from_slice(&body);
        let target_url = spawn_raw_http_server(resp).await;

        let redirect_resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        let redirect_url = spawn_raw_http_server(redirect_resp).await;

        let http = reqwest::Client::new();
        let err_direct = download_bounded(&http, &target_url, MAX_IMAGE_BYTES)
            .await
            .expect_err("download_bounded debe rechazar respuestas sin HTTPS");
        assert!(
            err_direct.to_string().contains("sin HTTPS"),
            "el error directo debe mencionar sin HTTPS: {err_direct}"
        );
        let err_redirect = download_bounded(&http, &redirect_url, MAX_IMAGE_BYTES)
            .await
            .expect_err("download_bounded debe rechazar redirecciones hacia http");
        assert!(
            err_redirect.to_string().contains("sin HTTPS"),
            "el error de redirección debe venir del chequeo sin HTTPS y no de red: {err_redirect}"
        );
    }

    #[tokio::test]
    async fn oversized_disk_cache_is_deleted_before_reading_and_recovered() {
        let valid_png = png(16, 16);
        let max_bytes = valid_png.len();
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            valid_png.len()
        )
        .into_bytes();
        resp.extend_from_slice(&valid_png);
        let url = spawn_raw_http_server(resp).await;

        let path = temp_cache_file("disk-oversized");
        // Archivo en disco mayor que max_bytes: debe descartarse por metadata sin leerlo.
        std::fs::write(&path, vec![b'X'; max_bytes + 64])
            .expect("escribir archivo sobredimensionado");

        let http = reqwest::Client::new();
        let decoded =
            fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, max_bytes, true, false)
                .await
                .expect("debe eliminar el archivo sobredimensionado y recuperar la imagen válida");
        assert_eq!(decoded.frames.len(), 1);
        assert_eq!(
            std::fs::read(&path).expect("caché sustituida por imagen válida"),
            valid_png
        );
        let _ = std::fs::remove_dir_all(path.parent().expect("carpeta padre"));
    }
}
