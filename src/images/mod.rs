//! Caché de imágenes (emotes, insignias, avatares, miniaturas) con soporte de GIF/WebP
//! animados, descarga limitada en paralelo y caché en disco para las que no cambian.

mod decode;
mod fetch;

pub use decode::decode;
pub use fetch::{disk_path, prune_disk_cache};

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui;
use fetch::fetch_and_decode;
use image::RgbaImage;

/// Intervalo mínimo entre fotogramas de un emote animado (~30 fps). El fotograma se elige por
/// el tiempo transcurrido, así que limitarlo no cambia la velocidad, sólo salta fotogramas.
const MIN_FRAME_MS: u32 = 33;

/// Bytes por píxel en las texturas RGBA8 sin premultiplicar que sube egui.
pub(super) const BYTES_PER_RGBA_PIXEL: usize = 4;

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

/// Presupuesto máximo de memoria RGBA estimada en texturas cargadas (48 MiB =
/// `ancho * alto * 4 * fotogramas`). Acota la RAM/VRAM en sesiones largas expulsando las
/// entradas menos recientes sin tocar nunca las usadas en el pintado actual.
const MAX_TEXTURE_BYTES: usize = 48 * 1024 * 1024;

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

/// Tiempo de inactividad tras el cual se liberan de RAM imágenes persistentes (3 min):
/// mantiene emotes y avatares del directo actual sin retener indefinidamente los de canales
/// ya cerrados.
const PERSISTENT_IDLE_TTL: Duration = Duration::from_secs(180);

/// Tiempo de inactividad tras el cual se liberan miniaturas efímeras de directos (60 s):
/// cambian con frecuencia, así que conviene soltarlas pronto al salir de pantalla.
const EPHEMERAL_IDLE_TTL: Duration = Duration::from_secs(60);

/// Límite de descargas de imágenes en vuelo simultáneas (12): permite rellenar rápido una
/// pantalla con emotes y miniaturas sin saturar conexiones ni ancho de banda con los CDN.
const MAX_CONCURRENT_FETCHES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImgKind {
    Emote,
    Badge,
    Avatar,
    AvatarLarge,
    Thumbnail,
    BoxArt,
}

impl ImgKind {
    fn max_size(self) -> (u32, u32) {
        match self {
            ImgKind::Emote => (128, 64),
            ImgKind::Badge => (36, 36),
            ImgKind::Avatar => (64, 64),
            ImgKind::AvatarLarge => (96, 96),
            ImgKind::Thumbnail => (384, 216),
            ImgKind::BoxArt => (188, 250),
        }
    }

    /// Las miniaturas de directos y carátulas cambian o sólo se ven al navegar: no se guardan
    /// en disco ni se conservan mucho en RAM.
    fn persistent(self) -> bool {
        !matches!(self, ImgKind::Thumbnail | ImgKind::BoxArt)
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

/// Clave compuesta `(url, kind)` con vista prestada `CacheKeyView` (`Borrow<dyn CacheKeyView>`)
/// para consultar por `(&str, ImgKind)` en cada fotograma sin reservar un `String`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct CacheKey {
    url: String,
    kind: ImgKind,
}

trait CacheKeyView {
    fn parts(&self) -> (&str, ImgKind);
}

impl CacheKeyView for CacheKey {
    fn parts(&self) -> (&str, ImgKind) {
        (&self.url, self.kind)
    }
}

impl CacheKeyView for (&str, ImgKind) {
    fn parts(&self) -> (&str, ImgKind) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn CacheKeyView + 'a> for CacheKey {
    fn borrow(&self) -> &(dyn CacheKeyView + 'a) {
        self
    }
}

impl PartialEq for dyn CacheKeyView + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn CacheKeyView + '_ {}

impl std::hash::Hash for dyn CacheKeyView + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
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
    key: CacheKey,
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
    entries: HashMap<CacheKey, Entry>,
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

    fn insert_entry(&mut self, url: String, kind: ImgKind, entry: Entry) {
        let added = match &entry {
            Entry::Ready(l) => l.bytes,
            Entry::Loading { .. } | Entry::Failed { .. } => 0,
        };
        if let Some(Entry::Ready(old)) = self.entries.insert(CacheKey { url, kind }, entry) {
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

    fn remove_entry(&mut self, key: &CacheKey) {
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

    fn record_failure(&mut self, url: String, kind: ImgKind, now: Instant) {
        let prev = match self.entries.get(&(url.as_str(), kind) as &dyn CacheKeyView) {
            Some(Entry::Loading { prev_attempts }) => *prev_attempts,
            Some(Entry::Failed { attempts, .. }) => *attempts,
            _ => 0,
        };
        self.insert_entry(
            url,
            kind,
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
            if matches!(kind, ImgKind::Thumbnail | ImgKind::BoxArt)
                && !self
                    .entries
                    .contains_key(&(url.as_str(), kind) as &dyn CacheKeyView)
            {
                continue;
            }
            match payload {
                Ok(decoded) => self.pending.push_back(PendingUpload {
                    url,
                    kind,
                    payload: decoded,
                }),
                Err(err) => {
                    log::debug!("imagen {url}: {err}");
                    self.record_failure(url, kind, now);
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
            let tex = self.ctx.load_texture(
                format!("{url}#{kind:?}#{i}"),
                color,
                egui::TextureOptions::LINEAR,
            );
            frames.push((tex, f.delay_ms));
        }
        let total_ms = frames.iter().map(|(_, d)| *d).sum();
        self.insert_entry(
            url,
            kind,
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

    /// Libera miniaturas y carátulas que no se han usado en 60 s, imágenes persistentes
    /// tras 3 min y fallos inactivos.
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

    fn lookup_or_mark_loading(&mut self, url: &str, kind: ImgKind, now: Instant) -> Lookup {
        match self.entries.get_mut(&(url, kind) as &dyn CacheKeyView) {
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
                self.insert_entry(url.to_string(), kind, Entry::Loading { prev_attempts });
                Lookup::StartFetch
            }
            None => {
                self.insert_entry(url.to_string(), kind, Entry::Loading { prev_attempts: 0 });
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
        match self.lookup_or_mark_loading(url, kind, Instant::now()) {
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

    /// Libera de la caché únicamente las miniaturas de directos y carátulas de categorías,
    /// conservando avatares, emotes e insignias.
    pub(crate) fn evict_thumbnails_and_box_art(&mut self) {
        self.pending
            .retain(|item| !matches!(item.kind, ImgKind::Thumbnail | ImgKind::BoxArt));
        let mut removed_bytes = 0usize;
        self.entries.retain(|key, entry| {
            if !matches!(key.kind, ImgKind::Thumbnail | ImgKind::BoxArt) {
                return true;
            }
            match entry {
                Entry::Ready(loaded) => {
                    removed_bytes = removed_bytes.saturating_add(loaded.bytes);
                    false
                }
                Entry::Loading { .. } => false,
                Entry::Failed { .. } => true,
            }
        });
        debug_assert!(
            self.texture_bytes >= removed_bytes,
            "deriva en texture_bytes: {} < {}",
            self.texture_bytes,
            removed_bytes
        );
        self.texture_bytes = self.texture_bytes.saturating_sub(removed_bytes);
    }

    #[cfg(test)]
    pub(crate) fn seed_test_image(&mut self, url: &str, kind: ImgKind, w: u32, h: u32) {
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [w as usize, h as usize],
            &vec![255u8; frame_rgba_bytes(w, h)],
        );
        let tex = self.ctx.load_texture(
            format!("{url}#{kind:?}#test"),
            color,
            egui::TextureOptions::LINEAR,
        );
        let bytes = frame_rgba_bytes(w, h);
        self.insert_entry(
            url.to_string(),
            kind,
            Entry::Ready(Loaded {
                frames: vec![(tex, 0)],
                total_ms: 0,
                size: egui::vec2(w as f32, h as f32),
                bytes,
                last_used: Instant::now(),
                last_paint_seq: self.paint_seq,
                kind,
            }),
        );
    }

    #[cfg(test)]
    pub(crate) fn contains_test_image(&self, url: &str, kind: ImgKind) -> bool {
        matches!(
            self.entries.get(&(url, kind) as &dyn CacheKeyView),
            Some(Entry::Ready(l)) if l.kind == kind
        )
    }

    pub fn loaded_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| matches!(e, Entry::Ready(_)))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn has_entry(cache: &ImageCache, url: &str, kind: ImgKind) -> bool {
        cache
            .entries
            .contains_key(&(url, kind) as &dyn CacheKeyView)
    }

    #[test]
    fn poll_caps_uploads_per_frame_and_queues_without_refetching() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        for i in 0..20 {
            let url = format!("https://cdn.example/{i}.png");
            cache.insert_entry(
                url.clone(),
                ImgKind::Emote,
                Entry::Loading { prev_attempts: 0 },
            );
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
            cache.lookup_or_mark_loading("https://cdn.example/19.png", ImgKind::Emote, t0),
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
            cache.insert_entry(
                url.clone(),
                ImgKind::Emote,
                Entry::Loading { prev_attempts: 0 },
            );
            send_fetched(&cache, url, ImgKind::Emote, Ok(decoded_solid(8, 8, 10)));
        }
        // Una animación de 24 fotogramas (> 16) no debe bloquearse jamás cuando es la primera.
        let big = "https://cdn.example/big.gif".to_string();
        cache.insert_entry(
            big.clone(),
            ImgKind::Emote,
            Entry::Loading { prev_attempts: 0 },
        );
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
            cache.lookup_or_mark_loading(
                "https://cdn.example/a.png",
                ImgKind::Emote,
                t0 + Duration::from_secs(3)
            ),
            Lookup::Hit(_, _)
        ));
        // Presupuesto 3*one (objetivo 85 % = 2.55*one): al expulsar B (2*one) baja a 2*one <= 2.55*one.
        cache.max_texture_bytes = 3 * one;
        cache.enforce_budget();
        cache.poll_at(t0 + Duration::from_secs(3));
        assert!(has_entry(
            &cache,
            "https://cdn.example/a.png",
            ImgKind::Emote
        ));
        assert!(!has_entry(
            &cache,
            "https://cdn.example/b.png",
            ImgKind::Emote
        ));
        assert!(has_entry(
            &cache,
            "https://cdn.example/c.png",
            ImgKind::Emote
        ));
        assert_eq!(cache.texture_bytes, 2 * one);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // Aunque el presupuesto sea inferior al tamaño de A, si A se usa en el pintado actual
        // NO puede ser expulsada (sí se expulsa C que no se usó en este pintado).
        assert!(matches!(
            cache.lookup_or_mark_loading(
                "https://cdn.example/a.png",
                ImgKind::Emote,
                t0 + Duration::from_secs(4)
            ),
            Lookup::Hit(_, _)
        ));
        cache.max_texture_bytes = 1;
        cache.enforce_budget();
        cache.poll_at(t0 + Duration::from_secs(4));
        assert!(
            has_entry(&cache, "https://cdn.example/a.png", ImgKind::Emote),
            "no se debe expulsar una entrada usada en el pintado actual"
        );
        assert!(!has_entry(
            &cache,
            "https://cdn.example/c.png",
            ImgKind::Emote
        ));
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // En el siguiente pintado sin usar A, ahora sí se expulsa para respetar el presupuesto.
        cache.enforce_budget();
        cache.poll_at(t0 + Duration::from_secs(5));
        assert!(!has_entry(
            &cache,
            "https://cdn.example/a.png",
            ImgKind::Emote
        ));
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
            cache.lookup_or_mark_loading("https://cdn.example/h0.png", ImgKind::Emote, now),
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
            has_entry(&cache, "https://cdn.example/h0.png", ImgKind::Emote),
            "h0 usada en el pintado actual no debe expulsarse"
        );
        for evicted in ["h1", "h2", "h3"] {
            assert!(
                !has_entry(
                    &cache,
                    &format!("https://cdn.example/{evicted}.png"),
                    ImgKind::Emote
                ),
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
            cache.lookup_or_mark_loading(url_retry, ImgKind::Emote, before),
            Lookup::Pending,
            "no debe reintentar antes de FAILED_RETRY"
        );
        cache.evict_at(before);
        assert!(has_entry(&cache, url_evict, ImgKind::Emote));

        let after = t0 + FAILED_RETRY;
        assert_eq!(
            cache.lookup_or_mark_loading(url_retry, ImgKind::Emote, after),
            Lookup::StartFetch,
            "debe permitir reintentar tras FAILED_RETRY"
        );
        assert!(matches!(
            cache
                .entries
                .get(&(url_retry, ImgKind::Emote) as &dyn CacheKeyView),
            Some(Entry::Loading { prev_attempts: 1 })
        ));

        // A los 60 s evict_at conserva url_evict para no perder attempts si vuelve a pedirse.
        cache.evict_at(after);
        assert!(
            has_entry(&cache, url_evict, ImgKind::Emote),
            "evict no debe purgar Entry::Failed al vencer FAILED_RETRY"
        );

        // Pasado retry_delay(1) + FAILED_RETRY_MAX de inactividad, evict_at sí lo purga.
        cache.evict_at(t0 + FAILED_RETRY + FAILED_RETRY_MAX - Duration::from_secs(1));
        assert!(
            has_entry(&cache, url_evict, ImgKind::Emote),
            "evict no debe purgar Entry::Failed antes de retry_delay + FAILED_RETRY_MAX"
        );
        cache.evict_at(t0 + FAILED_RETRY + FAILED_RETRY_MAX);
        assert!(
            !has_entry(&cache, url_evict, ImgKind::Emote),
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
        assert_eq!(
            cache.lookup_or_mark_loading(url, ImgKind::Emote, now),
            Lookup::StartFetch
        );

        for wait_secs in expected_secs {
            send_fetched(&cache, url, ImgKind::Emote, Err("404".into()));
            cache.poll_at(now);

            let wait = Duration::from_secs(wait_secs);
            let just_before = now + wait - Duration::from_secs(1);
            // Pasar por poll_at y evict_at antes de cumplir la espera no debe perder el contador.
            cache.poll_at(just_before);
            cache.evict_at(just_before);
            assert_eq!(
                cache.lookup_or_mark_loading(url, ImgKind::Emote, just_before),
                Lookup::Pending,
                "no debe reintentar antes de {wait_secs} s"
            );

            now += wait;
            // Incluso un evict_at justo al vencimiento (incluido el tope de 1800 s) no debe
            // purgar la entrada ni reiniciar attempts antes de get.
            cache.poll_at(now);
            cache.evict_at(now);
            assert!(
                has_entry(&cache, url, ImgKind::Emote),
                "evict no debe purgar el fallo justo al cumplirse {wait_secs} s"
            );
            assert_eq!(
                cache.lookup_or_mark_loading(url, ImgKind::Emote, now),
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
            has_entry(&cache, url, ImgKind::Emote),
            "no debe purgarse antes de retry_delay + FAILED_RETRY_MAX"
        );
        cache.evict_at(stale_at);
        assert!(
            !has_entry(&cache, url, ImgKind::Emote),
            "debe purgarse tras retry_delay + FAILED_RETRY_MAX de inactividad"
        );
    }

    #[test]
    fn evict_preserves_persistent_and_sixty_second_ephemeral_ttls() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        send_fetched(
            &cache,
            "https://cdn.example/emote.png",
            ImgKind::Emote,
            Ok(decoded_solid(8, 8, 1)),
        );
        cache.lookup_or_mark_loading("https://cdn.example/thumb.jpg", ImgKind::Thumbnail, t0);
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
        assert!(has_entry(
            &cache,
            "https://cdn.example/emote.png",
            ImgKind::Emote
        ));
        assert!(has_entry(
            &cache,
            "https://cdn.example/thumb.jpg",
            ImgKind::Thumbnail
        ));
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // A los 60 s caduca la miniatura efímera pero sigue el emote persistente.
        cache.evict_at(t0 + EPHEMERAL_IDLE_TTL);
        assert!(has_entry(
            &cache,
            "https://cdn.example/emote.png",
            ImgKind::Emote
        ));
        assert!(!has_entry(
            &cache,
            "https://cdn.example/thumb.jpg",
            ImgKind::Thumbnail
        ));
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());

        // Hasta antes de PERSISTENT_IDLE_TTL (180 s) sigue el emote; al cumplirlo caduca.
        cache.evict_at(t0 + PERSISTENT_IDLE_TTL - Duration::from_secs(1));
        assert!(has_entry(
            &cache,
            "https://cdn.example/emote.png",
            ImgKind::Emote
        ));
        cache.evict_at(t0 + PERSISTENT_IDLE_TTL);
        assert!(!has_entry(
            &cache,
            "https://cdn.example/emote.png",
            ImgKind::Emote
        ));
        assert_eq!(cache.texture_bytes, 0);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }

    #[test]
    fn evict_thumbnails_and_box_art_frees_only_thumbs_and_box_art_and_keeps_others() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        let items = [
            (
                "https://cdn.example/thumb.jpg",
                ImgKind::Thumbnail,
                384,
                216,
            ),
            ("https://cdn.example/box.jpg", ImgKind::BoxArt, 188, 250),
            ("https://cdn.example/av.png", ImgKind::Avatar, 64, 64),
            ("https://cdn.example/avl.png", ImgKind::AvatarLarge, 96, 96),
            ("https://cdn.example/emote.png", ImgKind::Emote, 32, 32),
            ("https://cdn.example/badge.png", ImgKind::Badge, 18, 18),
        ];
        for (url, kind, w, h) in items {
            cache.lookup_or_mark_loading(url, kind, t0);
            send_fetched(&cache, url, kind, Ok(decoded_solid(w, h, 1)));
        }
        cache.poll_at(t0);
        assert_eq!(cache.loaded_count(), 6);

        let kept_bytes = frame_rgba_bytes(64, 64)
            + frame_rgba_bytes(96, 96)
            + frame_rgba_bytes(32, 32)
            + frame_rgba_bytes(18, 18);

        cache.evict_thumbnails_and_box_art();

        assert_eq!(cache.loaded_count(), 4);
        assert_eq!(cache.texture_bytes, kept_bytes);
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
        assert!(!cache.contains_test_image("https://cdn.example/thumb.jpg", ImgKind::Thumbnail));
        assert!(!cache.contains_test_image("https://cdn.example/box.jpg", ImgKind::BoxArt));
        assert!(cache.contains_test_image("https://cdn.example/av.png", ImgKind::Avatar));
        assert!(cache.contains_test_image("https://cdn.example/avl.png", ImgKind::AvatarLarge));
        assert!(cache.contains_test_image("https://cdn.example/emote.png", ImgKind::Emote));
        assert!(cache.contains_test_image("https://cdn.example/badge.png", ImgKind::Badge));
    }

    #[test]
    fn same_url_avatar_and_avatar_large_do_not_collide_in_cache() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        let url = "https://cdn.example/user.png";

        send_fetched(&cache, url, ImgKind::Avatar, Ok(decoded_solid(64, 64, 1)));
        cache.poll_at(t0);
        let small = cache.get(url, ImgKind::Avatar);
        assert_eq!(small.map(|(_, s)| s), Some(egui::vec2(64.0, 64.0)));

        // Pedir la misma URL como AvatarLarge NO debe devolver la textura de 64x64.
        let large_before = cache.get(url, ImgKind::AvatarLarge);
        assert!(
            large_before.is_none(),
            "AvatarLarge no debe recibir la versión 64x64 de Avatar"
        );

        send_fetched(
            &cache,
            url,
            ImgKind::AvatarLarge,
            Ok(decoded_solid(96, 96, 1)),
        );
        cache.poll_at(t0 + Duration::from_millis(16));

        assert_eq!(
            cache.get(url, ImgKind::Avatar).map(|(_, s)| s),
            Some(egui::vec2(64.0, 64.0))
        );
        assert_eq!(
            cache.get(url, ImgKind::AvatarLarge).map(|(_, s)| s),
            Some(egui::vec2(96.0, 96.0))
        );
    }

    #[test]
    fn box_art_is_ephemeral_and_persistent_ttl_is_180s() {
        assert!(!ImgKind::BoxArt.persistent());
        assert!(!ImgKind::Thumbnail.persistent());
        assert!(ImgKind::Avatar.persistent());
        assert!(ImgKind::AvatarLarge.persistent());
        assert!(ImgKind::Emote.persistent());
        assert!(ImgKind::Badge.persistent());

        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);
        cache.lookup_or_mark_loading("https://cdn.example/box.jpg", ImgKind::BoxArt, t0);
        send_fetched(
            &cache,
            "https://cdn.example/box.jpg",
            ImgKind::BoxArt,
            Ok(decoded_solid(8, 8, 1)),
        );
        send_fetched(
            &cache,
            "https://cdn.example/avl.png",
            ImgKind::AvatarLarge,
            Ok(decoded_solid(8, 8, 1)),
        );
        cache.poll_at(t0);

        cache.evict_at(t0 + Duration::from_secs(60));
        assert!(!cache.contains_test_image("https://cdn.example/box.jpg", ImgKind::BoxArt));
        assert!(cache.contains_test_image("https://cdn.example/avl.png", ImgKind::AvatarLarge));

        cache.evict_at(t0 + Duration::from_secs(179));
        assert!(cache.contains_test_image("https://cdn.example/avl.png", ImgKind::AvatarLarge));

        cache.evict_at(t0 + Duration::from_secs(180));
        assert!(!cache.contains_test_image("https://cdn.example/avl.png", ImgKind::AvatarLarge));
        assert_eq!(cache.texture_bytes, 0);
    }

    #[test]
    fn poll_discards_in_flight_thumbnail_and_box_art_after_eviction() {
        let t0 = Instant::now();
        let (_rt, mut cache) = test_cache(t0);

        let thumb_kept = "https://cdn.example/thumb-kept.jpg";
        let thumb_evicted = "https://cdn.example/thumb-evicted.jpg";
        let box_evicted = "https://cdn.example/box-evicted.jpg";
        let emote_url = "https://cdn.example/emote.png";

        // Flujo normal: entrada Loading sigue presente cuando llega la respuesta.
        assert_eq!(
            cache.lookup_or_mark_loading(thumb_kept, ImgKind::Thumbnail, t0),
            Lookup::StartFetch
        );
        send_fetched(
            &cache,
            thumb_kept,
            ImgKind::Thumbnail,
            Ok(decoded_solid(8, 8, 1)),
        );
        cache.poll_at(t0);
        assert!(cache.contains_test_image(thumb_kept, ImgKind::Thumbnail));

        // Descargas en marcha antes de purgar al entrar a Watch.
        assert_eq!(
            cache.lookup_or_mark_loading(thumb_evicted, ImgKind::Thumbnail, t0),
            Lookup::StartFetch
        );
        assert_eq!(
            cache.lookup_or_mark_loading(box_evicted, ImgKind::BoxArt, t0),
            Lookup::StartFetch
        );
        assert_eq!(
            cache.lookup_or_mark_loading(emote_url, ImgKind::Emote, t0),
            Lookup::StartFetch
        );

        cache.evict_thumbnails_and_box_art();

        // Llegan tarde las respuestas de las descargas que ya estaban en vuelo.
        send_fetched(
            &cache,
            thumb_evicted,
            ImgKind::Thumbnail,
            Ok(decoded_solid(8, 8, 1)),
        );
        send_fetched(
            &cache,
            box_evicted,
            ImgKind::BoxArt,
            Ok(decoded_solid(8, 8, 1)),
        );
        send_fetched(
            &cache,
            emote_url,
            ImgKind::Emote,
            Ok(decoded_solid(8, 8, 1)),
        );
        cache.poll_at(t0 + Duration::from_millis(16));

        assert!(
            !has_entry(&cache, thumb_evicted, ImgKind::Thumbnail),
            "miniatura llegada tras purgar no debe reinsertarse en caché"
        );
        assert!(
            !has_entry(&cache, box_evicted, ImgKind::BoxArt),
            "carátula llegada tras purgar no debe reinsertarse en caché"
        );
        assert!(
            cache.contains_test_image(emote_url, ImgKind::Emote),
            "los emotes sí deben completarse normalmente tras la purga"
        );
        assert_eq!(cache.texture_bytes, cache.recompute_texture_bytes());
    }
}
