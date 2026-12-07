//! Comprobación, descarga verificada y sustitución segura de actualizaciones desde GitHub Releases.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use serde::Deserialize;
use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash,
    BCryptFinishHash, BCryptHashData,
};

use crate::config::UpdatesConfig;

pub const REPO_OWNER: &str = "Rumplestinki";
pub const REPO_NAME: &str = "purpura";
pub const REPO_URL: &str = "https://github.com/Rumplestinki/purpura";
const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/Rumplestinki/purpura/releases/latest";
const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
const USER_AGENT: &str = concat!("Purpura/", env!("CARGO_PKG_VERSION"));
pub(crate) const EXE_FILENAME: &str = "Purpura.exe";
pub(crate) const NEW_EXE_FILENAME: &str = "Purpura.exe.new";
const OLD_EXE_FILENAME: &str = "Purpura.exe.old";
const SUMS_FILENAME: &str = "SHA256SUMS.txt";

pub const MAX_EXE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_API_BYTES: usize = 1024 * 1024;
const MAX_SUMS_BYTES: usize = 64 * 1024;
pub const AUTO_CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;
pub const AUTO_CHECK_DELAY: Duration = Duration::from_secs(10);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const RENAME_RETRIES: usize = 10;
const RENAME_RETRY_DELAY: Duration = Duration::from_millis(200);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub html_url: String,
    pub exe_name: String,
    pub exe_url: String,
    pub exe_size: Option<u64>,
    pub sha256sums_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Available(ReleaseInfo),
    /// La release es más nueva pero aún faltan assets o tienen URLs no válidas.
    IncompleteRelease {
        version: String,
    },
}

/// Hasher SHA-256 en streaming usando Windows CNG (sin dependencias extra).
pub struct Sha256Hasher {
    handle: BCRYPT_HASH_HANDLE,
}

// SAFETY: `BCRYPT_HASH_HANDLE` de CNG es un handle opaco no vinculado al hilo que lo creó;
// `Sha256Hasher` tiene propiedad exclusiva sobre el handle (`&mut self` en `update` y consumo
// único en `finish` / `Drop`), por lo que nunca se comparte ni se accede de forma concurrente.
unsafe impl Send for Sha256Hasher {}

impl Drop for Sha256Hasher {
    fn drop(&mut self) {
        if !self.handle.0.is_null() {
            // SAFETY: `self.handle` fue creado por `BCryptCreateHash` y aún no se ha destruido.
            unsafe {
                let _ = BCryptDestroyHash(self.handle);
            }
            self.handle = BCRYPT_HASH_HANDLE::default();
        }
    }
}

fn check_ntstatus(status: NTSTATUS, op: &str) -> anyhow::Result<()> {
    if status.0 < 0 {
        anyhow::bail!("{op} falló (NTSTATUS 0x{:08x})", status.0 as u32);
    }
    Ok(())
}

impl Sha256Hasher {
    pub fn new() -> anyhow::Result<Self> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        // SAFETY: `BCRYPT_SHA256_ALG_HANDLE` es un pseudo-handle válido en Windows 10/11 y
        // `handle` apunta a memoria de pila válida durante la llamada.
        let status =
            unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, None, None, 0) };
        check_ntstatus(status, "BCryptCreateHash")?;
        if handle.0.is_null() {
            anyhow::bail!("BCryptCreateHash devolvió un handle nulo");
        }
        Ok(Self { handle })
    }

    pub fn update(&mut self, data: &[u8]) -> anyhow::Result<()> {
        for chunk in data.chunks(1024 * 1024) {
            if chunk.is_empty() {
                continue;
            }
            // SAFETY: `self.handle` es un handle CNG vivo y `chunk` es un slice válido.
            let status = unsafe { BCryptHashData(self.handle, chunk, 0) };
            check_ntstatus(status, "BCryptHashData")?;
        }
        Ok(())
    }

    pub fn finish(self) -> anyhow::Result<[u8; 32]> {
        let mut out = [0u8; 32];
        // SAFETY: `self.handle` es válido y `out` tiene exactamente 32 bytes (SHA-256).
        let status = unsafe { BCryptFinishHash(self.handle, &mut out, 0) };
        check_ntstatus(status, "BCryptFinishHash")?;
        Ok(out)
    }
}

pub fn hex_digest(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn parse_version_part(part: &str) -> Option<u32> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u32>().ok()
}

/// Parsea una versión sin prefijo `v` (`X.Y.Z`).
pub fn parse_plain_version(v: &str) -> Option<Version> {
    let mut parts = v.split('.');
    let major = parse_version_part(parts.next()?)?;
    let minor = parse_version_part(parts.next()?)?;
    let patch = parse_version_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(Version {
        major,
        minor,
        patch,
    })
}

/// Parsea un tag con formato estricto `v<n>.<n>.<n>`.
pub fn parse_tag_version(tag: &str) -> Option<Version> {
    let rest = tag.strip_prefix('v')?;
    parse_plain_version(rest)
}

pub fn current_version() -> Version {
    parse_plain_version(env!("CARGO_PKG_VERSION")).unwrap_or(Version {
        major: 0,
        minor: 0,
        patch: 0,
    })
}

fn decode_hex_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        *slot = byte;
    }
    Some(out)
}

/// Parsea `SHA256SUMS.txt` (tolerando BOM UTF-8, CRLF/LF y formato `sha256sum` con espacio o `*`)
/// y devuelve el hash SHA-256 esperado para `target_file`.
pub fn parse_sha256sums(text: &str, target_file: &str) -> anyhow::Result<[u8; 32]> {
    let clean = text.trim_start_matches('\u{feff}');
    let mut entries: HashMap<&str, [u8; 32]> = HashMap::new();
    for (idx, raw_line) in clean.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((hex, rest)) = line.split_once(|c: char| c.is_ascii_whitespace()) else {
            anyhow::bail!("línea {} inválida en {SUMS_FILENAME}", idx + 1);
        };
        let Some(digest) = decode_hex_sha256(hex) else {
            anyhow::bail!(
                "hash SHA-256 inválido en línea {} de {SUMS_FILENAME}",
                idx + 1
            );
        };
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let name = rest.strip_prefix('*').unwrap_or(rest).trim();
        if name.is_empty() {
            anyhow::bail!(
                "falta nombre de archivo en línea {} de {SUMS_FILENAME}",
                idx + 1
            );
        }
        if let Some(prev) = entries.insert(name, digest)
            && prev != digest
        {
            anyhow::bail!("hashes en conflicto para {name} en {SUMS_FILENAME}");
        }
    }
    entries
        .get(target_file)
        .copied()
        .with_context(|| format!("no se encontró {target_file} en {SUMS_FILENAME}"))
}

pub fn debug_updates_base_url() -> Option<String> {
    #[cfg(debug_assertions)]
    {
        std::env::var("PURPURA_URL_ACTUALIZACIONES")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

fn same_origin(url: &reqwest::Url, base: &reqwest::Url) -> bool {
    url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
}

pub fn is_allowed_download_url(url: &reqwest::Url, debug_base: Option<&reqwest::Url>) -> bool {
    if let Some(base) = debug_base
        && same_origin(url, base)
    {
        return matches!(url.scheme(), "http" | "https");
    }
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    ALLOWED_DOWNLOAD_HOSTS
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

/// Construye el cliente HTTP para la API de GitHub (sin redirecciones).
pub fn build_api_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("construir cliente HTTP para comprobar actualizaciones")
}

/// Construye el cliente HTTP para descargas con política estricta de redirecciones.
pub fn build_download_client(debug_base: Option<reqwest::Url>) -> anyhow::Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("demasiadas redirecciones al descargar la actualización");
        }
        if is_allowed_download_url(attempt.url(), debug_base.as_ref()) {
            attempt.follow()
        } else {
            let msg = format!("redirección bloqueada hacia {}", attempt.url());
            attempt.error(msg)
        }
    });
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .redirect(policy)
        .build()
        .context("construir cliente HTTP para descargar actualizaciones")
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

fn valid_release_html_url(raw: &str, tag: &str, debug_base: Option<&str>) -> String {
    if let Some(base) = debug_base {
        let prefix = format!("{}/", base.trim_end_matches('/'));
        if raw.starts_with(&prefix) {
            return raw.to_string();
        }
    }
    if raw.starts_with("https://github.com/Rumplestinki/purpura/releases/") {
        return raw.to_string();
    }
    format!("{REPO_URL}/releases/tag/{tag}")
}

fn asset_url_matches_prefix(
    url: &str,
    tag: &str,
    asset_name: &str,
    debug_base: Option<&str>,
) -> bool {
    let prod_expected =
        format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/releases/download/{tag}/{asset_name}");
    if url == prod_expected {
        return true;
    }
    if let Some(base) = debug_base {
        let base = base.trim_end_matches('/');
        let debug_expected = format!("{base}/download/{tag}/{asset_name}");
        return url == debug_expected;
    }
    false
}

/// Analiza el JSON de `/releases/latest` y valida versión, prefijos exactos de descarga y
/// presencia simultánea del `.exe` y `SHA256SUMS.txt`.
pub fn parse_latest_release(
    json: &str,
    current: Version,
    debug_base: Option<&str>,
) -> anyhow::Result<CheckOutcome> {
    let release: GithubRelease =
        serde_json::from_str(json).context("respuesta JSON inválida de GitHub Releases")?;
    if release.draft || release.prerelease {
        return Ok(CheckOutcome::UpToDate);
    }
    let Some(remote_ver) = parse_tag_version(&release.tag_name) else {
        anyhow::bail!("formato de tag inválido: {}", release.tag_name);
    };
    if remote_ver <= current {
        return Ok(CheckOutcome::UpToDate);
    }
    let version = remote_ver.to_string();
    let exe_name = format!("Purpura-{version}-windows-x64.exe");

    let exe_asset = release.assets.iter().find(|a| a.name == exe_name);
    let sums_asset = release.assets.iter().find(|a| a.name == SUMS_FILENAME);
    let (Some(exe), Some(sums)) = (exe_asset, sums_asset) else {
        return Ok(CheckOutcome::IncompleteRelease { version });
    };
    if !asset_url_matches_prefix(
        &exe.browser_download_url,
        &release.tag_name,
        &exe_name,
        debug_base,
    ) || !asset_url_matches_prefix(
        &sums.browser_download_url,
        &release.tag_name,
        SUMS_FILENAME,
        debug_base,
    ) {
        return Ok(CheckOutcome::IncompleteRelease { version });
    }
    if let Some(sz) = exe.size
        && (sz == 0 || sz > MAX_EXE_BYTES)
    {
        anyhow::bail!("tamaño de ejecutable inválido en la release ({sz} bytes)");
    }

    let html_url = valid_release_html_url(&release.html_url, &release.tag_name, debug_base);
    Ok(CheckOutcome::Available(ReleaseInfo {
        tag: release.tag_name,
        version,
        html_url,
        exe_name,
        exe_url: exe.browser_download_url.clone(),
        exe_size: exe.size.filter(|&s| s > 0),
        sha256sums_url: sums.browser_download_url.clone(),
    }))
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub fn should_auto_check(cfg: &UpdatesConfig, now_unix: i64) -> bool {
    if !cfg.check_on_startup {
        return false;
    }
    match cfg.last_check_unix {
        None => true,
        Some(last) => now_unix.saturating_sub(last) >= AUTO_CHECK_INTERVAL_SECS,
    }
}

/// Carpeta estándar de instalación por usuario: `%LOCALAPPDATA%\Programs\Purpura`.
pub fn expected_install_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|d| d.join("Programs").join("Purpura"))
}

fn dirs_match(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca
            .to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy()),
        _ => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

/// ¿Es `exe_path` el `Purpura.exe` de la carpeta de instalación `expected_dir`? Sólo mira el
/// nombre y la carpeta (sin tocar el disco más allá de resolver las rutas).
pub fn is_installed_copy(exe_path: &Path, expected_dir: &Path) -> bool {
    let Some(parent) = exe_path.parent() else {
        return false;
    };
    let is_purpura_exe = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(EXE_FILENAME));
    is_purpura_exe && dirs_match(parent, expected_dir)
}

pub fn can_install_in_place_at(exe_path: &Path, expected_dir: &Path) -> bool {
    if !is_installed_copy(exe_path, expected_dir) {
        return false;
    }
    let Some(parent) = exe_path.parent() else {
        return false;
    };
    let probe = parent.join(format!(".purpura-permiso-{}.tmp", std::process::id()));
    let writable = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if writable {
        let _ = std::fs::remove_file(&probe);
    }
    writable
}

/// Comprueba si el proceso actual puede actualizarse in-place en `%LOCALAPPDATA%\Programs\Purpura`.
pub fn can_install_in_place() -> bool {
    let Ok(exe_path) = std::env::current_exe() else {
        return false;
    };
    let Some(expected_dir) = expected_install_dir() else {
        return false;
    };
    can_install_in_place_at(&exe_path, &expected_dir)
}

fn rename_with_retries(
    from: &Path,
    to: &Path,
    retries: usize,
    delay: Duration,
    mut rename_fn: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for attempt in 0..retries {
        match rename_fn(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if attempt + 1 < retries => {
                log::debug!(
                    "reintento {}/{} al renombrar {} -> {}: {err}",
                    attempt + 1,
                    retries,
                    from.display(),
                    to.display()
                );
                std::thread::sleep(delay);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("RENAME_RETRIES > 0")
}

fn replace_executable_with<R>(
    dir: &Path,
    new_path: &Path,
    retries: usize,
    delay: Duration,
    mut rename_fn: R,
) -> anyhow::Result<()>
where
    R: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let target = dir.join(EXE_FILENAME);
    let old_path = dir.join(OLD_EXE_FILENAME);
    if old_path.exists() {
        let _ = std::fs::remove_file(&old_path);
    }

    if let Err(err) = rename_with_retries(&target, &old_path, retries, delay, &mut rename_fn) {
        let _ = std::fs::remove_file(new_path);
        return Err(err)
            .with_context(|| format!("mover {} a {}", target.display(), old_path.display()));
    }

    if let Err(err) = rename_with_retries(new_path, &target, retries, delay, &mut rename_fn) {
        log::error!(
            "falló el renombrado final {} -> {}: {err}; deshaciendo",
            new_path.display(),
            target.display()
        );
        if let Err(rb_err) = rename_with_retries(&old_path, &target, retries, delay, &mut rename_fn)
        {
            log::error!(
                "no se pudo deshacer {} -> {}: {rb_err}",
                old_path.display(),
                target.display()
            );
        }
        let _ = std::fs::remove_file(new_path);
        return Err(err)
            .with_context(|| format!("sustituir {} con {}", target.display(), new_path.display()));
    }
    Ok(())
}

/// Sustituye `Purpura.exe` por `new_path` con reintentos (10 × 200 ms) y rollback si falla el
/// segundo paso.
pub fn replace_executable_in_dir(dir: &Path, new_path: &Path) -> anyhow::Result<()> {
    replace_executable_with(dir, new_path, RENAME_RETRIES, RENAME_RETRY_DELAY, |a, b| {
        std::fs::rename(a, b)
    })
}

fn remove_file_if_present(path: &Path, retry: bool) {
    let attempts = if retry { RENAME_RETRIES } else { 1 };
    for attempt in 0..attempts {
        match std::fs::remove_file(path) {
            Ok(()) => {
                log::info!("limpiado archivo residual {}", path.display());
                return;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) if attempt + 1 < attempts => {
                log::debug!(
                    "reintento {}/{} al borrar {}: {err}",
                    attempt + 1,
                    attempts,
                    path.display()
                );
                std::thread::sleep(RENAME_RETRY_DELAY);
            }
            Err(err) => {
                log::warn!("no se pudo limpiar {}: {err}", path.display());
                return;
            }
        }
    }
}

pub fn cleanup_leftovers_in(dir: &Path, retry: bool) {
    remove_file_if_present(&dir.join(NEW_EXE_FILENAME), false);
    remove_file_if_present(&dir.join(OLD_EXE_FILENAME), retry);
}

/// Limpia `Purpura.exe.new` y `Purpura.exe.old` junto al ejecutable actual (tras el mutex).
pub fn cleanup_leftovers(after_update: bool) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    cleanup_leftovers_in(dir, after_update);
}

fn parse_debug_origin(debug_base: Option<&str>) -> anyhow::Result<Option<reqwest::Url>> {
    match debug_base {
        Some(base) => {
            let url = reqwest::Url::parse(base)
                .with_context(|| format!("URL base local inválida: {base}"))?;
            if !matches!(url.scheme(), "http" | "https") {
                anyhow::bail!("esquema no permitido en URL base local");
            }
            Ok(Some(url))
        }
        None => Ok(None),
    }
}

async fn read_bounded_bytes(resp: reqwest::Response, max_bytes: usize) -> anyhow::Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        anyhow::bail!("la respuesta supera el tamaño máximo ({len} bytes)");
    }
    let mut resp = resp;
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("leer respuesta HTTP")? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            anyhow::bail!("la respuesta supera el límite de {max_bytes} bytes");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Consulta la última release publicada en GitHub (o en el servidor local de pruebas en debug).
pub async fn check_for_update_with(
    current: Version,
    debug_base: Option<&str>,
) -> anyhow::Result<CheckOutcome> {
    let client = build_api_client()?;
    let url = match debug_base {
        Some(base) => format!("{}/releases/latest", base.trim_end_matches('/')),
        None => LATEST_RELEASE_API_URL.to_string(),
    };
    let resp = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("conectar con GitHub Releases")?;
    if resp.status().is_redirection() {
        anyhow::bail!(
            "redirección inesperada en la API de actualizaciones ({})",
            resp.status()
        );
    }
    let resp = resp
        .error_for_status()
        .context("error HTTP al comprobar actualizaciones")?;
    let bytes = read_bounded_bytes(resp, MAX_API_BYTES).await?;
    let text = String::from_utf8(bytes).context("respuesta no UTF-8 de GitHub Releases")?;
    parse_latest_release(&text, current, debug_base)
}

pub async fn check_for_update() -> anyhow::Result<CheckOutcome> {
    let debug_base = debug_updates_base_url();
    check_for_update_with(current_version(), debug_base.as_deref()).await
}

struct StagedFileGuard {
    path: PathBuf,
    armed: bool,
}

impl StagedFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagedFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Descarga `SHA256SUMS.txt` y el ejecutable a `Purpura.exe.new`, verifica tamaño y SHA-256 en
/// streaming con CNG y sustituye `Purpura.exe` en `dir`.
pub async fn download_and_install_in_dir(
    info: &ReleaseInfo,
    dir: &Path,
    debug_base: Option<&str>,
    on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<PathBuf> {
    download_and_install_in_dir_with_limit(info, dir, debug_base, MAX_EXE_BYTES, on_progress).await
}

async fn download_and_install_in_dir_with_limit(
    info: &ReleaseInfo,
    dir: &Path,
    debug_base: Option<&str>,
    max_exe_bytes: u64,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<PathBuf> {
    let origin = parse_debug_origin(debug_base)?;
    let client = build_download_client(origin.clone())?;

    let sums_url =
        reqwest::Url::parse(&info.sha256sums_url).context("URL de SHA256SUMS inválida")?;
    anyhow::ensure!(
        is_allowed_download_url(&sums_url, origin.as_ref()),
        "origen no permitido para {SUMS_FILENAME}"
    );
    let sums_resp = client
        .get(sums_url)
        .send()
        .await
        .context("descargar SHA256SUMS.txt")?
        .error_for_status()
        .context("error HTTP al descargar SHA256SUMS.txt")?;
    let sums_bytes = read_bounded_bytes(sums_resp, MAX_SUMS_BYTES).await?;
    let sums_text = String::from_utf8(sums_bytes).context("SHA256SUMS.txt no es UTF-8")?;
    let expected_hash = parse_sha256sums(&sums_text, &info.exe_name)?;

    if let Some(sz) = info.exe_size
        && (sz == 0 || sz > max_exe_bytes)
    {
        anyhow::bail!("tamaño declarado del ejecutable fuera de rango");
    }

    let exe_url = reqwest::Url::parse(&info.exe_url).context("URL del ejecutable inválida")?;
    anyhow::ensure!(
        is_allowed_download_url(&exe_url, origin.as_ref()),
        "origen no permitido para el ejecutable"
    );

    let new_path = dir.join(NEW_EXE_FILENAME);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&new_path)
        .with_context(|| format!("crear {}", new_path.display()))?;
    let mut guard = StagedFileGuard::new(new_path.clone());

    let mut resp = client
        .get(exe_url)
        .send()
        .await
        .context("descargar el nuevo ejecutable")?
        .error_for_status()
        .context("error HTTP al descargar el ejecutable")?;

    let content_len = resp.content_length();
    if let Some(len) = content_len {
        anyhow::ensure!(
            len > 0 && len <= max_exe_bytes,
            "tamaño de descarga fuera de rango ({len} bytes)"
        );
        if let Some(expected_sz) = info.exe_size {
            anyhow::ensure!(
                len == expected_sz,
                "el tamaño descargado ({len}) no coincide con el esperado ({expected_sz})"
            );
        }
    }
    let total = content_len.or(info.exe_size);
    on_progress(0, total);

    let mut hasher = Sha256Hasher::new()?;
    let mut writer = std::io::BufWriter::new(file);
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();

    while let Some(chunk) = resp.chunk().await.context("leer flujo de descarga")? {
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        anyhow::ensure!(
            downloaded <= max_exe_bytes,
            "la descarga supera el límite de 64 MB"
        );
        hasher.update(&chunk)?;
        writer
            .write_all(&chunk)
            .context("escribir en Purpura.exe.new")?;
        if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            last_emit = Instant::now();
            on_progress(downloaded, total);
        }
    }
    writer.flush().context("vaciar búfer de Purpura.exe.new")?;
    drop(writer);
    on_progress(downloaded, total);

    anyhow::ensure!(downloaded > 0, "la descarga llegó vacía");
    if let Some(len) = content_len {
        anyhow::ensure!(
            downloaded == len,
            "descarga incompleta ({downloaded} de {len} bytes)"
        );
    }
    if let Some(expected_sz) = info.exe_size {
        anyhow::ensure!(
            downloaded == expected_sz,
            "el tamaño final ({downloaded}) no coincide con la release ({expected_sz})"
        );
    }
    let disk_len = std::fs::metadata(&new_path)
        .context("leer tamaño en disco de Purpura.exe.new")?
        .len();
    anyhow::ensure!(
        disk_len == downloaded,
        "el archivo en disco ({disk_len}) difiere de lo descargado ({downloaded})"
    );

    let actual_hash = hasher.finish()?;
    if actual_hash != expected_hash {
        log::warn!(
            "SHA-256 no coincide: esperado {}, obtenido {}",
            hex_digest(&expected_hash),
            hex_digest(&actual_hash)
        );
        anyhow::bail!(
            "la verificación SHA-256 falló: el archivo descargado está corrupto o alterado"
        );
    }

    replace_executable_in_dir(dir, &new_path)?;
    guard.disarm();
    Ok(dir.join(EXE_FILENAME))
}

pub async fn download_and_install(
    info: &ReleaseInfo,
    on_progress: impl FnMut(u64, Option<u64>),
) -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe().context("obtener ruta del ejecutable actual")?;
    let dir = exe
        .parent()
        .context("el ejecutable no tiene carpeta padre")?;
    let debug_base = debug_updates_base_url();
    download_and_install_in_dir(info, dir, debug_base.as_deref(), on_progress).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn cng_sha256_matches_standard_vectors_and_multipart() {
        let mut h = Sha256Hasher::new().expect("crear hasher CNG");
        h.update(b"abc").expect("update abc");
        assert_eq!(
            hex_digest(&h.finish().expect("finish abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let empty = Sha256Hasher::new().expect("crear hasher vacío");
        assert_eq!(
            hex_digest(&empty.finish().expect("finish vacío")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut multi = Sha256Hasher::new().expect("crear hasher multiparte");
        multi.update(b"a").expect("parte 1");
        multi.update(b"").expect("parte vacía");
        multi.update(b"b").expect("parte 2");
        multi.update(b"c").expect("parte 3");
        assert_eq!(
            hex_digest(&multi.finish().expect("finish multiparte")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn tag_version_parses_strictly_and_compares_numerically() {
        assert_eq!(
            parse_tag_version("v0.5.0"),
            Some(Version {
                major: 0,
                minor: 5,
                patch: 0
            })
        );
        assert!(parse_tag_version("v0.10.0") > parse_tag_version("v0.9.0"));
        assert!(parse_tag_version("v1.0.0") > parse_tag_version("v0.99.99"));
        for bad in [
            "",
            "0.5.0",
            "V0.5.0",
            "v0.5",
            "v0.5.0.1",
            "v0.5.0-rc1",
            "v01.5.0",
            " v0.5.0",
            "v0.5.0 ",
            "v+1.0.0",
        ] {
            assert_eq!(parse_tag_version(bad), None, "tag inválido: {bad}");
        }
    }

    #[test]
    fn sha256sums_parser_handles_bom_crlf_spaces_and_asterisk() {
        let bom_crlf = "\u{feff}aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  Purpura-0.6.0-windows-x64.zip\r\nBA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD *Purpura-0.6.0-windows-x64.exe\r\n";
        let digest = parse_sha256sums(bom_crlf, "Purpura-0.6.0-windows-x64.exe")
            .expect("debe encontrar el exe");
        assert_eq!(
            hex_digest(&digest),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let lf_single_space = "\n0000000000000000000000000000000000000000000000000000000000000000 Purpura-0.6.0-windows-x64.exe\n";
        assert!(parse_sha256sums(lf_single_space, "Purpura-0.6.0-windows-x64.exe").is_ok());

        assert!(parse_sha256sums(bom_crlf, "NoExiste.exe").is_err());
        assert!(
            parse_sha256sums(
                "corto  Purpura-0.6.0-windows-x64.exe\n",
                "Purpura-0.6.0-windows-x64.exe"
            )
            .is_err()
        );
    }

    #[test]
    fn download_url_validation_allows_only_github_https_or_debug_origin() {
        let u = |s| reqwest::Url::parse(s).unwrap();
        assert!(is_allowed_download_url(
            &u(
                "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/Purpura-0.6.0-windows-x64.exe"
            ),
            None
        ));
        assert!(is_allowed_download_url(
            &u("https://objects.githubusercontent.com/github-production-release-asset-2e65be/x"),
            None
        ));
        assert!(is_allowed_download_url(
            &u("https://release-assets.githubusercontent.com/file"),
            None
        ));
        assert!(!is_allowed_download_url(
            &u("http://github.com/Rumplestinki/purpura"),
            None
        ));
        assert!(!is_allowed_download_url(
            &u("https://github.com.evil.com/x"),
            None
        ));
        assert!(!is_allowed_download_url(&u("https://evil.com/x"), None));

        let dbg = u("http://127.0.0.1:4321");
        assert!(is_allowed_download_url(
            &u("http://127.0.0.1:4321/download/v0.6.0/a.exe"),
            Some(&dbg)
        ));
        assert!(!is_allowed_download_url(
            &u("http://127.0.0.1:9999/a.exe"),
            Some(&dbg)
        ));
    }

    #[test]
    fn half_published_release_and_bad_prefixes_are_rejected() {
        let current = Version {
            major: 0,
            minor: 5,
            patch: 0,
        };
        let missing_sums = r#"{
            "tag_name": "v0.6.0",
            "html_url": "https://github.com/Rumplestinki/purpura/releases/tag/v0.6.0",
            "assets": [
                {
                    "name": "Purpura-0.6.0-windows-x64.exe",
                    "browser_download_url": "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/Purpura-0.6.0-windows-x64.exe",
                    "size": 1024
                }
            ]
        }"#;
        assert_eq!(
            parse_latest_release(missing_sums, current, None).unwrap(),
            CheckOutcome::IncompleteRelease {
                version: "0.6.0".into()
            }
        );

        let evil_prefix = r#"{
            "tag_name": "v0.6.0",
            "html_url": "https://github.com/Rumplestinki/purpura/releases/tag/v0.6.0",
            "assets": [
                {
                    "name": "Purpura-0.6.0-windows-x64.exe",
                    "browser_download_url": "https://evil.com/Purpura-0.6.0-windows-x64.exe",
                    "size": 1024
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/SHA256SUMS.txt",
                    "size": 128
                }
            ]
        }"#;
        assert_eq!(
            parse_latest_release(evil_prefix, current, None).unwrap(),
            CheckOutcome::IncompleteRelease {
                version: "0.6.0".into()
            }
        );

        let complete = r#"{
            "tag_name": "v0.6.0",
            "html_url": "https://github.com/Rumplestinki/purpura/releases/tag/v0.6.0",
            "assets": [
                {
                    "name": "Purpura-0.6.0-windows-x64.exe",
                    "browser_download_url": "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/Purpura-0.6.0-windows-x64.exe",
                    "size": 1024
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/Rumplestinki/purpura/releases/download/v0.6.0/SHA256SUMS.txt",
                    "size": 128
                }
            ]
        }"#;
        assert!(matches!(
            parse_latest_release(complete, current, None).unwrap(),
            CheckOutcome::Available(_)
        ));
    }

    #[test]
    fn auto_check_respects_toggle_and_24h_interval() {
        let now = 1_700_100_000i64;
        let off = UpdatesConfig {
            check_on_startup: false,
            last_check_unix: None,
            skipped_version: None,
        };
        assert!(!should_auto_check(&off, now));

        let never = UpdatesConfig::default();
        assert!(should_auto_check(&never, now));

        let recent = UpdatesConfig {
            check_on_startup: true,
            last_check_unix: Some(now - AUTO_CHECK_INTERVAL_SECS + 60),
            skipped_version: None,
        };
        assert!(!should_auto_check(&recent, now));

        let due = UpdatesConfig {
            check_on_startup: true,
            last_check_unix: Some(now - AUTO_CHECK_INTERVAL_SECS),
            skipped_version: None,
        };
        assert!(should_auto_check(&due, now));
    }

    #[test]
    fn in_place_install_requires_expected_dir_and_purpura_exe() {
        let tmp = TempDir::new("update-install-dir");
        let programs = tmp.path().join("Programs").join("Purpura");
        let other = tmp.path().join("Otro");
        std::fs::create_dir_all(&programs).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let valid_exe = programs.join("Purpura.exe");
        std::fs::write(&valid_exe, b"old").unwrap();
        assert!(can_install_in_place_at(&valid_exe, &programs));
        assert!(!can_install_in_place_at(
            &other.join("Purpura.exe"),
            &programs
        ));
        assert!(!can_install_in_place_at(
            &programs.join("Otra.exe"),
            &programs
        ));
    }

    #[test]
    fn replace_and_cleanup_handle_success_and_leftovers() {
        let tmp = TempDir::new("update-replace");
        let exe = tmp.path().join("Purpura.exe");
        let new_exe = tmp.path().join("Purpura.exe.new");
        let old_exe = tmp.path().join("Purpura.exe.old");
        std::fs::write(&exe, b"vieja").unwrap();
        std::fs::write(&new_exe, b"nueva").unwrap();

        replace_executable_in_dir(tmp.path(), &new_exe).expect("sustituir exe");
        assert_eq!(std::fs::read(&exe).unwrap(), b"nueva");
        assert_eq!(std::fs::read(&old_exe).unwrap(), b"vieja");
        assert!(!new_exe.exists());

        std::fs::write(&new_exe, b"sobra").unwrap();
        cleanup_leftovers_in(tmp.path(), true);
        assert!(!old_exe.exists());
        assert!(!new_exe.exists());
        assert!(exe.exists());
    }

    #[test]
    fn replace_retries_transient_lock_and_rolls_back_on_second_rename_failure() {
        let tmp = TempDir::new("update-rollback");
        let exe = tmp.path().join("Purpura.exe");
        let new_exe = tmp.path().join("Purpura.exe.new");
        std::fs::write(&exe, b"original").unwrap();
        std::fs::write(&new_exe, b"actualizada").unwrap();

        // 1. Reintentos transitorios en el primer renombrado, luego éxito.
        let mut step1_attempts = 0usize;
        replace_executable_with(tmp.path(), &new_exe, 4, Duration::from_millis(1), |a, b| {
            if a == exe {
                step1_attempts += 1;
                if step1_attempts < 3 {
                    return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                }
            }
            std::fs::rename(a, b)
        })
        .expect("debe recuperarse tras reintentos");
        assert_eq!(step1_attempts, 3);
        assert_eq!(std::fs::read(&exe).unwrap(), b"actualizada");

        // 2. Fallo permanente en el segundo renombrado (.new -> Purpura.exe): debe deshacer (.old -> Purpura.exe) y borrar .new.
        std::fs::write(&exe, b"original-v2").unwrap();
        std::fs::write(&new_exe, b"rota").unwrap();
        let err =
            replace_executable_with(tmp.path(), &new_exe, 3, Duration::from_millis(1), |a, b| {
                if a == new_exe {
                    return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
                }
                std::fs::rename(a, b)
            })
            .expect_err("el fallo en el segundo renombrado debe reportar error");
        assert!(err.to_string().contains("sustituir"));
        assert_eq!(
            std::fs::read(&exe).unwrap(),
            b"original-v2",
            "el rollback debe restaurar el ejecutable original"
        );
        assert!(!new_exe.exists(), ".new debe borrarse tras el fallo");
        assert!(!tmp.path().join("Purpura.exe.old").exists());
    }

    type MockRoutes = HashMap<String, (u16, Vec<(String, String)>, Vec<u8>)>;

    async fn spawn_mock_server(routes: MockRoutes) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, headers, body) = routes.get(path).cloned().unwrap_or((
                        404,
                        Vec::new(),
                        b"not found".to_vec(),
                    ));
                    let mut head = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn download_and_install_verifies_sha256_and_deletes_new_on_mismatch_or_bad_redirect() {
        let tmp = TempDir::new("update-e2e-unit");
        let exe = tmp.path().join("Purpura.exe");
        std::fs::write(&exe, b"old-binary").unwrap();

        let payload = b"new-binary-abc".to_vec();
        let mut h = Sha256Hasher::new().unwrap();
        h.update(&payload).unwrap();
        let good_hex = hex_digest(&h.finish().unwrap());
        let bad_hex = "0".repeat(64);

        let mut routes = HashMap::new();
        routes.insert(
            "/download/v0.6.0/Purpura-0.6.0-windows-x64.exe".into(),
            (200, vec![], payload.clone()),
        );
        routes.insert(
            "/download/v0.6.0/SHA256SUMS.txt".into(),
            (
                200,
                vec![],
                format!("{good_hex}  Purpura-0.6.0-windows-x64.exe\n").into_bytes(),
            ),
        );
        routes.insert(
            "/download/v0.6.0/SHA256SUMS-bad.txt".into(),
            (
                200,
                vec![],
                format!("{bad_hex}  Purpura-0.6.0-windows-x64.exe\n").into_bytes(),
            ),
        );
        routes.insert(
            "/download/v0.6.0/redir-evil".into(),
            (
                302,
                vec![("Location".into(), "https://evil.com/bad.exe".into())],
                vec![],
            ),
        );
        let base = spawn_mock_server(routes).await;

        // 1. Hash incorrecto: borra .new y conserva el exe original.
        let bad_info = ReleaseInfo {
            tag: "v0.6.0".into(),
            version: "0.6.0".into(),
            html_url: format!("{base}/releases/tag/v0.6.0"),
            exe_name: "Purpura-0.6.0-windows-x64.exe".into(),
            exe_url: format!("{base}/download/v0.6.0/Purpura-0.6.0-windows-x64.exe"),
            exe_size: Some(payload.len() as u64),
            sha256sums_url: format!("{base}/download/v0.6.0/SHA256SUMS-bad.txt"),
        };
        assert!(
            download_and_install_in_dir(&bad_info, tmp.path(), Some(&base), |_, _| {})
                .await
                .is_err()
        );
        assert!(!tmp.path().join("Purpura.exe.new").exists());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old-binary");

        // 2. Redirección fuera del origen permitido: bloqueada.
        let redir_info = ReleaseInfo {
            exe_url: format!("{base}/download/v0.6.0/redir-evil"),
            sha256sums_url: format!("{base}/download/v0.6.0/SHA256SUMS.txt"),
            ..bad_info.clone()
        };
        assert!(
            download_and_install_in_dir(&redir_info, tmp.path(), Some(&base), |_, _| {})
                .await
                .is_err()
        );
        assert!(!tmp.path().join("Purpura.exe.new").exists());

        // 3. Flujo válido: reemplaza Purpura.exe y deja Purpura.exe.old.
        let good_info = ReleaseInfo {
            sha256sums_url: format!("{base}/download/v0.6.0/SHA256SUMS.txt"),
            ..bad_info
        };
        let mut saw_progress = false;
        download_and_install_in_dir(&good_info, tmp.path(), Some(&base), |dl, tot| {
            if dl > 0 && tot == Some(payload.len() as u64) {
                saw_progress = true;
            }
        })
        .await
        .expect("descarga e instalación válida");
        assert!(saw_progress);
        assert_eq!(std::fs::read(&exe).unwrap(), payload);
        assert_eq!(
            std::fs::read(tmp.path().join("Purpura.exe.old")).unwrap(),
            b"old-binary"
        );

        // 4. Límite de tamaño excedido (streaming): rechaza y borra .new.
        let oversized_info = ReleaseInfo {
            exe_size: None,
            ..good_info
        };
        assert!(
            download_and_install_in_dir_with_limit(
                &oversized_info,
                tmp.path(),
                Some(&base),
                payload.len() as u64 - 1,
                |_, _| {},
            )
            .await
            .is_err()
        );
        assert!(!tmp.path().join("Purpura.exe.new").exists());
    }

    #[tokio::test]
    async fn api_check_rejects_redirects_and_reads_valid_release() {
        let mut routes = HashMap::new();
        routes.insert(
            "/releases/latest".into(),
            (
                200,
                vec![],
                br#"{
                    "tag_name": "v0.6.0",
                    "html_url": "https://github.com/Rumplestinki/purpura/releases/tag/v0.6.0",
                    "assets": []
                }"#
                .to_vec(),
            ),
        );
        let base = spawn_mock_server(routes).await;
        let out = check_for_update_with(
            Version {
                major: 0,
                minor: 5,
                patch: 0,
            },
            Some(&base),
        )
        .await
        .unwrap();
        assert_eq!(
            out,
            CheckOutcome::IncompleteRelease {
                version: "0.6.0".into()
            }
        );

        let mut redir_routes = HashMap::new();
        redir_routes.insert(
            "/releases/latest".into(),
            (
                302,
                vec![("Location".into(), "https://evil.com/api".into())],
                vec![],
            ),
        );
        let redir_base = spawn_mock_server(redir_routes).await;
        assert!(
            check_for_update_with(
                Version {
                    major: 0,
                    minor: 5,
                    patch: 0,
                },
                Some(&redir_base),
            )
            .await
            .is_err()
        );
    }
}
