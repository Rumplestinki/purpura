//! Descarga acotada de imágenes por HTTPS y caché persistente en disco con escritura atómica.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::decode::decode;
use super::{Decoded, ImgKind};

/// Tamaño máximo aceptado al descargar una imagen remota (8 MiB). Suficiente para emotes
/// animados grandes y miniaturas en alta calidad, evitando respuestas abusivas o infinitas.
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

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

pub(super) async fn fetch_and_decode(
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
    use super::super::decode::png;
    use super::*;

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

    fn temp_cache_file(tag: &str) -> (crate::test_support::TempDir, PathBuf) {
        let tmp = crate::test_support::TempDir::new(&format!("img-{tag}"));
        let p = tmp.path().join("item.img");
        (tmp, p)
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
        let (_tmp, path) = temp_cache_file("cl-over");
        let http = reqwest::Client::new();

        let err = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, 1024, true, false).await;
        assert!(err.is_err(), "debe rechazar Content-Length > límite");
        assert!(!path.exists(), "no debe escribir en disco al rechazarse");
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
        let (_tmp, path) = temp_cache_file("chunk-over");
        let http = reqwest::Client::new();

        let err = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, 1024, true, false).await;
        assert!(err.is_err(), "debe cortar descarga en streaming > límite");
        assert!(!path.exists(), "no debe escribir en disco al cortarse");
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
        let (_tmp, path) = temp_cache_file("exact-ok");
        let http = reqwest::Client::new();

        let got = fetch_and_decode_to(&http, &url, ImgKind::Emote, &path, body.len(), true, false)
            .await
            .expect("el tamaño exactamente en el límite debe aceptarse");
        assert_eq!(got.frames.len(), 1);
        assert_eq!(
            std::fs::read(&path).expect("archivo escrito en disco"),
            body
        );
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
        let (tmp, path) = temp_cache_file("atomic-ok");

        write_atomic(&path, b"primero")
            .await
            .expect("primera escritura");
        assert_eq!(std::fs::read(&path).expect("primera lectura"), b"primero");

        write_atomic(&path, b"segundo")
            .await
            .expect("reemplazo atómico");
        assert_eq!(std::fs::read(&path).expect("segunda lectura"), b"segundo");

        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .expect("listar carpeta temporal")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no deben quedar archivos .tmp");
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

        let (_tmp, path) = temp_cache_file("corrupt-recover");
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
    }

    #[tokio::test]
    async fn corrupt_disk_cache_is_deleted_even_when_http_retry_fails() {
        let resp =
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec();
        let url = spawn_raw_http_server(resp).await;

        let (_tmp, path) = temp_cache_file("corrupt-fail");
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

        let (_tmp, path) = temp_cache_file("skip-reader");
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

        let (_tmp, path) = temp_cache_file("disk-oversized");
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
    }
}
