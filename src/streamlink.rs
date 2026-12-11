//! Integración con Streamlink, que resuelve los streams de Twitch (mantenido por la comunidad).
//! Así la app no depende de APIs internas de Twitch: si cambian, basta con actualizar Streamlink.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use crate::ad_break::{self, AdWatch};

/// Evita que se abra una consola al lanzar procesos.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Tiempo máximo de espera a que Streamlink devuelva el JSON de calidades o URL.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Tiempo máximo de espera a que Streamlink abra el servidor HTTP local.
const LIVE_SERVER_TIMEOUT: Duration = Duration::from_secs(25);
/// Número máximo de líneas finales de `stderr` incluidas al diagnosticar un fallo de Streamlink.
const MAX_STDERR_TAIL_LINES: usize = 3;

fn env_path(var: &str, rest: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(|v| PathBuf::from(v).join(rest))
}

/// Busca un ejecutable en el PATH.
fn which(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

fn first_existing(custom: &str, exe: &str, known: Vec<Option<PathBuf>>) -> Option<PathBuf> {
    let custom = custom.trim();
    if !custom.is_empty() {
        let p = PathBuf::from(custom);
        return p.is_file().then_some(p);
    }
    which(exe).or_else(|| known.into_iter().flatten().find(|p| p.is_file()))
}

pub fn find_streamlink(custom: &str) -> Option<PathBuf> {
    first_existing(
        custom,
        "streamlink.exe",
        vec![
            env_path("LOCALAPPDATA", r"Programs\Streamlink\bin\streamlink.exe"),
            env_path("ProgramFiles", r"Streamlink\bin\streamlink.exe"),
            env_path("ProgramFiles(x86)", r"Streamlink\bin\streamlink.exe"),
            env_path(
                "USERPROFILE",
                r"scoop\apps\streamlink\current\bin\streamlink.exe",
            ),
        ],
    )
}

pub fn find_mpv(custom: &str) -> Option<PathBuf> {
    first_existing(
        custom,
        "mpv.exe",
        vec![
            env_path("ProgramFiles", r"MPV Player\mpv.exe"),
            env_path("ProgramFiles", r"mpv\mpv.exe"),
            env_path("LOCALAPPDATA", r"Programs\mpv\mpv.exe"),
            env_path("USERPROFILE", r"scoop\apps\mpv\current\mpv.exe"),
            Some(PathBuf::from(r"C:\ProgramData\chocolatey\bin\mpv.exe")),
        ],
    )
}

/// Ejecuta `exe --version` y devuelve la primera línea.
pub async fn version(exe: &Path) -> anyhow::Result<String> {
    let out = Command::new(exe)
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("no se pudo ejecutar {}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().next().unwrap_or_default().trim().to_string())
}

/// Opciones de reproducción que se pasan a Streamlink.
#[derive(Debug, Clone)]
pub struct StreamOpts {
    pub low_latency: bool,
    pub codecs: String,
}

impl StreamOpts {
    fn args(&self) -> Vec<String> {
        let mut args = vec![format!("--twitch-supported-codecs={}", self.codecs)];
        if self.low_latency {
            args.push("--twitch-low-latency".into());
        }
        args
    }
}

/// Valida una calidad o lista de calidades separadas por comas.
///
/// Cada segmento admite `[A-Za-z0-9_+]` al principio y `[A-Za-z0-9_+-]` después (p. ej.
/// `best-unfiltered` o `worst-unfiltered`), impidiendo guiones iniciales (`-x`, `--player=calc`).
/// Prohíbe explícitamente `@`: Streamlink expande `@archivo` como argumentos leídos desde un
/// fichero incluso después del separador `--`.
pub fn valid_quality(s: &str) -> bool {
    !s.is_empty()
        && s.split(',').all(|seg| {
            let mut bytes = seg.bytes();
            let Some(first) = bytes.next() else {
                return false;
            };
            let is_head = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'+';
            let is_tail = |b: u8| is_head(b) || b == b'-';
            is_head(first) && bytes.all(is_tail)
        })
}

/// Valida una lista de códecs separada por comas (`[a-z0-9]+`).
pub fn valid_codecs(s: &str) -> bool {
    !s.is_empty()
        && s.split(',').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Valida y normaliza una URL de Twitch (`https://`, dominio `twitch.tv` o `*.twitch.tv`,
/// sin credenciales ni barras invertidas en la autoridad).
fn parse_twitch_url(s: &str) -> Option<reqwest::Url> {
    if s.is_empty() || s.trim() != s || s.chars().any(char::is_control) {
        return None;
    }
    let (scheme, after_scheme) = s.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('\\') || authority.contains('@') {
        return None;
    }
    let url = reqwest::Url::parse(s).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.domain()?;
    if host == "twitch.tv" {
        return Some(url);
    }
    let prefix = host.strip_suffix(".twitch.tv")?;
    (!prefix.is_empty() && prefix.split('.').all(|label| !label.is_empty())).then_some(url)
}

/// Valida que la URL use HTTPS y apunte a `twitch.tv` o a un subdominio válido de `.twitch.tv`.
pub fn valid_twitch_url(s: &str) -> bool {
    parse_twitch_url(s).is_some()
}

fn validate_invocation(
    url: &str,
    quality: Option<&str>,
    opts: &StreamOpts,
) -> anyhow::Result<reqwest::Url> {
    let normalized = parse_twitch_url(url).context("URL de Twitch no válida")?;
    if !valid_codecs(&opts.codecs) {
        bail!("lista de códecs no válida");
    }
    if let Some(q) = quality
        && !valid_quality(q)
    {
        bail!("calidad de vídeo no válida");
    }
    Ok(normalized)
}

fn probe_args(url: &str, opts: &StreamOpts) -> anyhow::Result<Vec<String>> {
    let url = validate_invocation(url, None, opts)?;
    let mut args = vec!["--json".to_string()];
    args.extend(opts.args());
    args.push("--".into());
    args.push(url.as_str().to_string());
    Ok(args)
}

fn probe_direct_args(url: &str, quality: &str, opts: &StreamOpts) -> anyhow::Result<Vec<String>> {
    let url = validate_invocation(url, Some(quality), opts)?;
    let mut args = vec!["--json".to_string()];
    args.extend(opts.args());
    args.push("--".into());
    args.push(url.as_str().to_string());
    Ok(args)
}

fn stream_url_args(url: &str, quality: &str, opts: &StreamOpts) -> anyhow::Result<Vec<String>> {
    let url = validate_invocation(url, Some(quality), opts)?;
    let mut args = vec!["--stream-url".to_string()];
    args.extend(opts.args());
    args.push("--".into());
    args.push(url.as_str().to_string());
    args.push(format!("{quality},best"));
    Ok(args)
}

fn live_server_args(url: &str, quality: &str, opts: &StreamOpts) -> anyhow::Result<Vec<String>> {
    let url = validate_invocation(url, Some(quality), opts)?;
    let quality_arg = if quality.contains(',') || quality == "best" {
        quality.to_string()
    } else {
        format!("{quality},best")
    };
    let mut args = vec![
        "--player-external-http".to_string(),
        "--player-external-http-interface".to_string(),
        "127.0.0.1".to_string(),
        "--loglevel".to_string(),
        "info".to_string(),
    ];
    args.extend(opts.args());
    args.push("--".into());
    args.push(url.as_str().to_string());
    args.push(quality_arg);
    Ok(args)
}

/// Resultado de consultar un canal/vídeo.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// Calidades disponibles, de mejor a peor (sin los alias "best"/"worst").
    pub qualities: Vec<String>,
    pub title: String,
    pub author: String,
    pub category: String,
}

#[derive(Debug)]
pub enum ProbeError {
    Offline,
    Failed(String),
}

impl std::error::Error for ProbeError {}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::Offline => write!(f, "el canal no está en directo"),
            ProbeError::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

#[derive(Deserialize)]
struct ProbeJson {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    metadata: Option<ProbeMeta>,
    #[serde(default)]
    streams: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize, Default)]
struct ProbeMeta {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    category: Option<String>,
}

/// Resultado de un único `streamlink --json`: calidades, metadatos, URL elegida y mapa completo.
#[derive(Debug, Clone)]
pub struct DirectProbe {
    pub probe: Probe,
    pub url: String,
    /// Mapa `calidad → url` devuelto por `streamlink --json` para reutilizarlo en caché.
    pub urls: HashMap<String, String>,
}

/// Vigencia de la caché en memoria de URLs directas del mosaico ligero (~2 min).
pub const DIRECT_CACHE_TTL: Duration = Duration::from_secs(120);
/// Tope acotado de entradas cacheadas en memoria para evitar crecimiento sin límite.
pub const MAX_DIRECT_CACHE_ENTRIES: usize = 32;

/// Clave de caché en memoria para `probe_direct`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DirectCacheKey {
    pub url: String,
    pub codecs: String,
    pub low_latency: bool,
}

#[derive(Debug, Clone)]
struct DirectCacheEntry {
    probe: Probe,
    urls: HashMap<String, String>,
    fetched_at: Instant,
}

/// Caché en memoria acotada con TTL del mapa `calidad → url` devuelto por `streamlink --json`.
#[derive(Debug)]
pub struct DirectUrlCache {
    entries: HashMap<DirectCacheKey, DirectCacheEntry>,
    ttl: Duration,
    max_entries: usize,
}

impl Default for DirectUrlCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectUrlCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            ttl: DIRECT_CACHE_TTL,
            max_entries: MAX_DIRECT_CACHE_ENTRIES,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(ttl: Duration, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            ttl,
            max_entries,
        }
    }

    pub fn purge_expired(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.fetched_at) < self.ttl);
    }

    pub fn get(
        &mut self,
        key: &DirectCacheKey,
        quality: &str,
        now: Instant,
    ) -> Option<DirectProbe> {
        self.purge_expired(now);
        let entry = self.entries.get(key)?;
        let url = select_url_from_map(&entry.urls, quality)?;
        Some(DirectProbe {
            probe: entry.probe.clone(),
            url,
            urls: entry.urls.clone(),
        })
    }

    pub fn insert(
        &mut self,
        key: DirectCacheKey,
        probe: Probe,
        urls: HashMap<String, String>,
        now: Instant,
    ) {
        if urls.is_empty() || self.max_entries == 0 {
            return;
        }
        self.purge_expired(now);
        while !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.fetched_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key,
            DirectCacheEntry {
                probe,
                urls,
                fetched_at: now,
            },
        );
    }

    pub fn invalidate_url(&mut self, url: &str) {
        self.entries.retain(|k, _| k.url != url);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Analiza `stdout` y `stderr` de `streamlink --json`, usando las últimas líneas de `stderr`
/// cuando `stdout` está vacío o no contiene JSON válido.
pub fn parse_direct_output(
    stdout: &str,
    stderr: &str,
    quality: &str,
) -> Result<DirectProbe, ProbeError> {
    if stdout.trim().is_empty() {
        return Err(stderr_probe_error(stderr, "streamlink no devolvió datos"));
    }
    match parse_direct_probe(stdout, quality) {
        Ok(direct) => Ok(direct),
        Err(ProbeError::Failed(msg)) if msg.starts_with("salida de streamlink inesperada:") => {
            Err(stderr_probe_error(stderr, &msg))
        }
        Err(err) => Err(err),
    }
}

fn stderr_probe_error(stderr: &str, fallback: &str) -> ProbeError {
    if stderr.contains("No playable streams") || stderr.contains("offline") {
        return ProbeError::Offline;
    }
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines
        .iter()
        .skip(lines.len().saturating_sub(MAX_STDERR_TAIL_LINES))
        .copied()
        .collect::<Vec<_>>()
        .join(" | ");
    if tail.is_empty() {
        ProbeError::Failed(fallback.to_string())
    } else {
        ProbeError::Failed(format!("streamlink falló: {tail}"))
    }
}

/// Parsea la salida de `streamlink --json` y selecciona la URL directa para `quality`.
pub fn parse_direct_probe(json: &str, quality: &str) -> Result<DirectProbe, ProbeError> {
    let parsed: ProbeJson = serde_json::from_str(json)
        .map_err(|e| ProbeError::Failed(format!("salida de streamlink inesperada: {e}")))?;
    if let Some(err) = parsed.error {
        if err.contains("No playable streams") || err.contains("offline") {
            return Err(ProbeError::Offline);
        }
        return Err(ProbeError::Failed(err));
    }
    let streams = parsed.streams.filter(|s| !s.is_empty()).ok_or_else(|| {
        ProbeError::Failed("la respuesta de Streamlink no contiene flujos disponibles".into())
    })?;
    let urls: HashMap<String, String> = streams
        .iter()
        .filter_map(|(k, v)| stream_entry_url(v).map(|u| (k.clone(), u)))
        .collect();
    let url = select_url_from_map(&urls, quality).ok_or_else(|| {
        ProbeError::Failed(
            "la respuesta de Streamlink no incluye una URL de reproducción válida".into(),
        )
    })?;
    let names: Vec<String> = streams.keys().cloned().collect();
    let meta = parsed.metadata.unwrap_or_default();
    Ok(DirectProbe {
        probe: Probe {
            qualities: sort_qualities(&names),
            title: meta.title.unwrap_or_default(),
            author: meta.author.unwrap_or_default(),
            category: meta.category.unwrap_or_default(),
        },
        url,
        urls,
    })
}

fn stream_entry_url(entry: &serde_json::Value) -> Option<String> {
    let url = entry.get("url")?.as_str()?.trim();
    (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
}

fn select_url_from_map(urls: &HashMap<String, String>, quality: &str) -> Option<String> {
    let candidates = quality
        .split(',')
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .chain(["best", "worst"]);
    for name in candidates {
        if let Some(url) = urls.get(name) {
            return Some(url.clone());
        }
    }
    urls.iter()
        .max_by_key(|(k, _)| quality_rank(k))
        .map(|(_, url)| url.clone())
}

/// Parsea la salida de `streamlink --json`.
pub fn parse_probe(json: &str) -> Result<Probe, ProbeError> {
    let parsed: ProbeJson = serde_json::from_str(json)
        .map_err(|e| ProbeError::Failed(format!("salida de streamlink inesperada: {e}")))?;
    if let Some(err) = parsed.error {
        if err.contains("No playable streams") || err.contains("offline") {
            return Err(ProbeError::Offline);
        }
        return Err(ProbeError::Failed(err));
    }
    let names: Vec<String> = parsed
        .streams
        .map(|s| s.keys().cloned().collect())
        .unwrap_or_default();
    if names.is_empty() {
        return Err(ProbeError::Offline);
    }
    let meta = parsed.metadata.unwrap_or_default();
    Ok(Probe {
        qualities: sort_qualities(&names),
        title: meta.title.unwrap_or_default(),
        author: meta.author.unwrap_or_default(),
        category: meta.category.unwrap_or_default(),
    })
}

/// Clave de orden de una calidad: "1080p60" -> (1080, 60); "audio_only" -> (0, 0).
/// (altura, fps) de un nombre de calidad como «720p60»; (0, 0) si no es de ese tipo.
pub fn quality_rank(name: &str) -> (u32, u32) {
    let Some((res, fps)) = name.split_once('p') else {
        return (0, 0);
    };
    let res: u32 = res.parse().unwrap_or(0);
    let fps: u32 = fps.parse().unwrap_or(30);
    (res, fps)
}

pub fn sort_qualities(names: &[String]) -> Vec<String> {
    let mut list: Vec<String> = names
        .iter()
        .filter(|n| !matches!(n.as_str(), "best" | "worst"))
        .filter(|n| !n.ends_with("_alt"))
        .cloned()
        .collect();
    list.sort_by_key(|n| std::cmp::Reverse(quality_rank(n)));
    list.dedup();
    list
}

const TIERS: [u32; 9] = [1080, 936, 900, 720, 540, 480, 360, 240, 160];

/// Lista de calidades aceptables para Streamlink (de mejor a peor) a partir de la preferida,
/// para poder arrancar el directo sin esperar a conocer las calidades exactas.
pub fn quality_fallbacks(preferred: &str) -> String {
    let pref = preferred.trim();
    if pref.is_empty() || pref == "best" {
        return "best".into();
    }
    if pref == "worst" || pref == "audio_only" {
        return format!("{pref},worst");
    }
    let (res, fps) = quality_rank(pref);
    if res == 0 {
        return format!("{pref},best");
    }
    let explicit_fps = pref.split_once('p').is_some_and(|(_, f)| !f.is_empty());
    let mut list = vec![pref.to_string()];
    for tier in TIERS.into_iter().filter(|t| *t <= res) {
        for f in [60, 30] {
            if tier < res || !explicit_fps || f <= fps {
                list.push(format!("{tier}p{f}"));
            }
        }
        list.push(format!("{tier}p"));
    }
    list.push("worst".into());
    let mut seen = std::collections::HashSet::new();
    list.retain(|q| seen.insert(q.clone()));
    list.join(",")
}

fn base_command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

/// Consulta calidades, metadatos y URL directa en un único `streamlink --json`.
pub async fn probe_direct(
    exe: &Path,
    url: &str,
    quality: &str,
    opts: &StreamOpts,
) -> Result<DirectProbe, ProbeError> {
    let args =
        probe_direct_args(url, quality, opts).map_err(|e| ProbeError::Failed(e.to_string()))?;
    let fut = base_command(exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let out = tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| ProbeError::Failed("streamlink tardó demasiado en responder".into()))?
        .map_err(|e| ProbeError::Failed(format!("no se pudo ejecutar streamlink: {e}")))?;
    parse_direct_output(
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
        quality,
    )
}

/// Consulta calidades y metadatos (título, categoría) de un directo, vídeo o clip.
pub async fn probe(exe: &Path, url: &str, opts: &StreamOpts) -> Result<Probe, ProbeError> {
    let args = probe_args(url, opts).map_err(|e| ProbeError::Failed(e.to_string()))?;
    let fut = base_command(exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let out = tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .map_err(|_| ProbeError::Failed("streamlink tardó demasiado en responder".into()))?
        .map_err(|e| ProbeError::Failed(format!("no se pudo ejecutar streamlink: {e}")))?;
    parse_probe(&String::from_utf8_lossy(&out.stdout))
}

/// Extrae la URL de `streamlink --stream-url`, recurriendo a `stderr` si `stdout` no trae URL ni error.
pub fn parse_stream_url_output(stdout: &str, stderr: &str) -> anyhow::Result<String> {
    if let Some(url) = stdout
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("http://") || l.starts_with("https://"))
    {
        return Ok(url.to_string());
    }
    let trimmed = stdout.trim();
    let stdout_has_error = trimmed.to_lowercase().contains("error")
        || trimmed.contains("No playable streams")
        || trimmed.contains("offline");
    if !trimmed.is_empty() && stdout_has_error {
        bail!("{trimmed}");
    }
    let fallback = if trimmed.is_empty() {
        "streamlink no devolvió ninguna URL de reproducción"
    } else {
        trimmed
    };
    bail!("{}", stderr_probe_error(stderr, fallback))
}

/// Devuelve la URL directa (HLS/MP4) de un vídeo o clip, para que mpv pueda buscar en él.
pub async fn stream_url(
    exe: &Path,
    url: &str,
    quality: &str,
    opts: &StreamOpts,
) -> anyhow::Result<String> {
    let args = stream_url_args(url, quality, opts)?;
    let fut = base_command(exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let out = tokio::time::timeout(PROBE_TIMEOUT, fut)
        .await
        .context("streamlink tardó demasiado")?
        .context("no se pudo ejecutar streamlink")?;
    parse_stream_url_output(
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    )
}

/// Servidor HTTP local de Streamlink para un directo. Al soltarlo se mata el proceso.
pub struct LiveServer {
    pub child: Child,
    pub url: String,
    /// Pausas publicitarias que va registrando mientras vive.
    pub ads: AdWatch,
}

/// Lanza Streamlink como servidor HTTP local (baja latencia y filtrado de anuncios incluidos).
pub async fn start_live_server(
    exe: &Path,
    url: &str,
    quality: &str,
    opts: &StreamOpts,
) -> anyhow::Result<LiveServer> {
    let args = live_server_args(url, quality, opts)?;
    let mut child = base_command(exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("no se pudo lanzar streamlink")?;

    let stdout = child.stdout.take().context("sin stdout de streamlink")?;
    let stderr = child.stderr.take().context("sin stderr de streamlink")?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let listening = Arc::new(AtomicBool::new(true));
    let ads = AdWatch::default();
    // Se siguen leyendo ambas salidas durante toda la vida del proceso; si no, el búfer de la
    // tubería se llenaría y streamlink se bloquearía.
    for reader in [
        Box::new(stdout) as Box<dyn tokio::io::AsyncRead + Send + Unpin>,
        Box::new(stderr),
    ] {
        spawn_output_drain(reader, tx.clone(), Arc::clone(&listening), Arc::clone(&ads));
    }
    drop(tx);

    let found = tokio::time::timeout(LIVE_SERVER_TIMEOUT, wait_for_local_url(&mut rx))
        .await
        .map_err(|_| anyhow::anyhow!("streamlink no respondió a tiempo"));
    listening.store(false, Ordering::Relaxed);
    drop(rx);
    Ok(LiveServer {
        child,
        url: found??,
        ads,
    })
}

fn spawn_output_drain(
    reader: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
    listening: Arc<AtomicBool>,
    ads: AdWatch,
) {
    tokio::spawn(async move {
        let mut tx = Some(tx);
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.contains("[error]") || line.contains("error:") {
                log::warn!("streamlink: {line}");
            }
            if let Some(ad) = ad_break::parse_line(&line) {
                log::info!("streamlink: {line}");
                if let Ok(mut state) = ads.lock() {
                    state.apply(ad, Instant::now());
                }
            }
            if !listening.load(Ordering::Relaxed) {
                tx = None;
                continue;
            }
            if let Some(sender) = tx.as_ref()
                && sender.send(line).is_err()
            {
                tx = None;
            }
        }
        // Sin Streamlink ya no hay pausa que valga.
        if let Ok(mut state) = ads.lock() {
            *state = Default::default();
        }
    });
}

async fn wait_for_local_url(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
) -> anyhow::Result<String> {
    let mut last = String::new();
    while let Some(line) = rx.recv().await {
        if let Some(found) = extract_local_url(&line) {
            return Ok(found);
        }
        if line.contains("error") {
            last = line;
        }
    }
    bail!(
        "streamlink terminó sin iniciar el servidor{}",
        if last.is_empty() {
            String::new()
        } else {
            format!(": {last}")
        }
    )
}

fn extract_local_url(line: &str) -> Option<String> {
    let start = line.find("http://127.0.0.1:")?;
    let url: String = line[start..]
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    Some(url)
}

/// URL de Twitch para un canal.
pub fn channel_url(login: &str) -> String {
    format!("https://www.twitch.tv/{}", login.trim().to_lowercase())
}

pub fn vod_url(video_id: &str) -> String {
    format!("https://www.twitch.tv/videos/{video_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_probe() {
        let json = r#"{"plugin":"twitch","metadata":{"id":"1","author":"Gaules","category":"Counter-Strike","title":"Final"},
            "streams":{"audio_only":{},"160p30":{},"360p30":{},"480p30":{},"720p60":{},"1080p60":{},"worst":{},"best":{}}}"#;
        let p = parse_probe(json).expect("probe válido");
        assert_eq!(
            p.qualities,
            vec![
                "1080p60",
                "720p60",
                "480p30",
                "360p30",
                "160p30",
                "audio_only"
            ]
        );
        assert_eq!(p.author, "Gaules");
        assert_eq!(p.category, "Counter-Strike");
    }

    #[test]
    fn offline_is_detected() {
        let json = r#"{"error":"No playable streams found on this URL: twitch.tv/x"}"#;
        assert!(matches!(parse_probe(json), Err(ProbeError::Offline)));
        assert!(matches!(
            parse_probe(r#"{"streams":{}}"#),
            Err(ProbeError::Offline)
        ));
        assert!(matches!(parse_probe("basura"), Err(ProbeError::Failed(_))));
    }

    #[test]
    fn builds_quality_fallbacks() {
        assert_eq!(quality_fallbacks("best"), "best");
        assert_eq!(quality_fallbacks("audio_only"), "audio_only,worst");
        let q = quality_fallbacks("720p30");
        assert!(q.starts_with("720p30,720p,540p60"), "{q}");
        assert!(!q.contains("720p60"), "{q}");
        assert!(q.ends_with("160p,worst"), "{q}");
        let q = quality_fallbacks("480p");
        assert!(q.starts_with("480p,480p60,480p30"), "{q}");
    }

    #[test]
    fn extracts_local_url() {
        let line = "[cli][info]  http://127.0.0.1:53111/";
        assert_eq!(
            extract_local_url(line).as_deref(),
            Some("http://127.0.0.1:53111/")
        );
        assert_eq!(extract_local_url("nada"), None);
    }

    #[test]
    fn validates_quality_values() {
        for ok in [
            "best",
            "worst",
            "audio_only",
            "1080p60",
            "720p60,best",
            "source",
            "160p",
            "720p60+audio_only",
            "best-unfiltered",
            "worst-unfiltered",
            "720p60,best-unfiltered",
        ] {
            assert!(valid_quality(ok), "debería aceptar calidad válida: {ok:?}");
            assert!(
                valid_quality(&quality_fallbacks(ok)),
                "quality_fallbacks debería producir calidad válida para {ok:?}"
            );
        }
        for bad in [
            "",
            " ",
            "-x",
            "-best",
            "--player=calc",
            "720p,-bad",
            "@archivo",
            "best,@archivo",
            "best@archivo",
            "best,",
            ",best",
            "best,,worst",
            "best, worst",
            " best",
            "best ",
            "720p;calc",
            "best\n",
        ] {
            assert!(
                !valid_quality(bad),
                "debería rechazar calidad inválida: {bad:?}"
            );
        }
    }

    #[test]
    fn validates_codecs_values() {
        for ok in ["h264", "h264,h265", "h264,h265,av1", "av1"] {
            assert!(valid_codecs(ok), "debería aceptar códecs válidos: {ok:?}");
        }
        for bad in [
            "",
            " ",
            "H264",
            "h264,H265",
            "-x",
            "--player=calc",
            "h-264",
            "h264,",
            ",h264",
            "h264,,av1",
            "h264, av1",
            " h264",
            "h264 ",
            "h264_main",
        ] {
            assert!(
                !valid_codecs(bad),
                "debería rechazar códecs inválidos: {bad:?}"
            );
        }
    }

    #[test]
    fn validates_twitch_urls() {
        for ok in [
            "https://www.twitch.tv/ibai",
            "https://twitch.tv/ibai",
            "https://clips.twitch.tv/SomeClip",
            "https://WWW.TWITCH.TV/videos/12345",
            "https://m.twitch.tv/canal/clip/Slug123?filter=clips",
        ] {
            assert!(
                valid_twitch_url(ok),
                "debería aceptar URL de Twitch válida: {ok:?}"
            );
        }
        for bad in [
            "http://twitch.tv/ibai",
            "http://www.twitch.tv/ibai",
            "https://evil-twitch.tv/ibai",
            "https://twitch.tv.evil.com/ibai",
            "https://.twitch.tv/ibai",
            "https://a..twitch.tv/ibai",
            "https://twitch.tv./ibai",
            "https://evil@twitch.tv/ibai",
            r"https://twitch.tv\@evil.com/x.m3u8",
            r"https://www.twitch.tv\ibai",
            "file:///C:/Windows/calc.exe",
            "javascript:alert(1)",
            "",
            "--player=calc",
            "https://www.twitch.tv/ibai\n",
            " https://www.twitch.tv/ibai",
        ] {
            assert!(
                !valid_twitch_url(bad),
                "debería rechazar URL inválida: {bad:?}"
            );
        }
    }

    #[test]
    fn stream_opts_formats_codecs_as_single_arg() {
        let opts = StreamOpts {
            low_latency: true,
            codecs: "h264,h265".into(),
        };
        assert_eq!(
            opts.args(),
            vec![
                "--twitch-supported-codecs=h264,h265".to_string(),
                "--twitch-low-latency".to_string(),
            ]
        );
    }

    #[test]
    fn command_args_place_double_dash_before_positional_args() {
        let opts = StreamOpts {
            low_latency: true,
            codecs: "h264,av1".into(),
        };
        let url = "https://www.twitch.tv/ibai";

        let p = probe_args(url, &opts).expect("probe válido");
        assert_eq!(
            p,
            vec![
                "--json",
                "--twitch-supported-codecs=h264,av1",
                "--twitch-low-latency",
                "--",
                url,
            ]
        );

        let s = stream_url_args(url, "720p60", &opts).expect("stream_url válido");
        assert_eq!(
            s,
            vec![
                "--stream-url",
                "--twitch-supported-codecs=h264,av1",
                "--twitch-low-latency",
                "--",
                url,
                "720p60,best",
            ]
        );

        let l = live_server_args(url, "best", &opts).expect("live_server válido");
        assert_eq!(
            l,
            vec![
                "--player-external-http",
                "--player-external-http-interface",
                "127.0.0.1",
                "--loglevel",
                "info",
                "--twitch-supported-codecs=h264,av1",
                "--twitch-low-latency",
                "--",
                url,
                "best",
            ]
        );

        let l2 = live_server_args(url, "480p", &opts).expect("live_server con fallback");
        assert_eq!(l2.last().map(String::as_str), Some("480p,best"));
        assert_eq!(l2[l2.len() - 3], "--");
        assert_eq!(l2[l2.len() - 2], url);

        // Todas las funciones pasan a Streamlink la URL normalizada, nunca la cruda.
        let unnormalized = "HTTPS://WWW.TWITCH.TV:443/ibai";
        let normalized = "https://www.twitch.tv/ibai";
        let p_norm = probe_args(unnormalized, &opts).expect("probe normalizado");
        assert_eq!(p_norm.last().map(String::as_str), Some(normalized));
        let s_norm = stream_url_args(unnormalized, "best", &opts).expect("stream_url normalizado");
        assert_eq!(s_norm[s_norm.len() - 2], normalized);
        let l_norm =
            live_server_args(unnormalized, "best", &opts).expect("live_server normalizado");
        assert_eq!(l_norm[l_norm.len() - 2], normalized);
    }

    #[tokio::test]
    async fn functions_reject_invalid_inputs_without_spawning() {
        let bogus = Path::new("ruta-inexistente-streamlink.exe");
        let ok_opts = StreamOpts {
            low_latency: false,
            codecs: "h264".into(),
        };
        let bad_opts = StreamOpts {
            low_latency: false,
            codecs: "--player=calc".into(),
        };
        let ok_url = "https://www.twitch.tv/ibai";

        let err = probe(bogus, "http://evil.com/x", &ok_opts)
            .await
            .expect_err("URL inválida en probe");
        assert!(
            matches!(err, ProbeError::Failed(ref msg) if msg.contains("URL de Twitch no válida")),
            "error inesperado: {err:?}"
        );

        let err = probe(bogus, ok_url, &bad_opts)
            .await
            .expect_err("códecs inválidos en probe");
        assert!(
            matches!(err, ProbeError::Failed(ref msg) if msg.contains("lista de códecs no válida")),
            "error inesperado: {err:?}"
        );

        let err = stream_url(bogus, ok_url, "--player=calc", &ok_opts)
            .await
            .expect_err("calidad inválida en stream_url");
        assert!(
            err.to_string().contains("calidad de vídeo no válida"),
            "error inesperado: {err}"
        );

        let err = start_live_server(
            bogus,
            r"https://twitch.tv\@evil.com/x.m3u8",
            "best",
            &ok_opts,
        )
        .await
        .err()
        .expect("URL con barra invertida en start_live_server");
        assert!(
            err.to_string().contains("URL de Twitch no válida"),
            "error inesperado: {err}"
        );

        let err = start_live_server(bogus, ok_url, "best,", &ok_opts)
            .await
            .err()
            .expect("calidad inválida en start_live_server");
        assert!(
            err.to_string().contains("calidad de vídeo no válida"),
            "error inesperado: {err}"
        );

        let err = start_live_server(bogus, ok_url, "best", &bad_opts)
            .await
            .err()
            .expect("códecs inválidos en start_live_server");
        assert!(
            err.to_string().contains("lista de códecs no válida"),
            "error inesperado: {err}"
        );
    }

    #[test]
    fn direct_probe_selects_requested_quality_falls_back_to_best_and_errors_on_empty() {
        let json = r#"{
            "metadata": {"author": "Ibai", "category": "Just Chatting", "title": "Charla"},
            "streams": {
                "480p": {"type": "hls", "url": "https://cdn.example/480p.m3u8"},
                "720p60": {"type": "hls", "url": "https://cdn.example/720p60.m3u8"},
                "best": {"type": "hls", "url": "https://cdn.example/best.m3u8"}
            }
        }"#;
        let exact = parse_direct_probe(json, "720p60").expect("calidad exacta");
        assert_eq!(exact.url, "https://cdn.example/720p60.m3u8");
        assert_eq!(exact.probe.qualities, vec!["720p60", "480p"]);
        assert_eq!(exact.probe.title, "Charla");

        let chain = parse_direct_probe(json, "1080p60,480p,worst").expect("cadena de respaldo");
        assert_eq!(chain.url, "https://cdn.example/480p.m3u8");

        let fallback = parse_direct_probe(json, "1080p60").expect("respaldo a best");
        assert_eq!(fallback.url, "https://cdn.example/best.m3u8");

        let err_missing = parse_direct_probe(r#"{"metadata":{}}"#, "best")
            .expect_err("falta streams debe fallar");
        assert!(
            err_missing.to_string().contains("flujos"),
            "error esperado en español: {err_missing}"
        );

        let err_empty =
            parse_direct_probe(r#"{"streams":{}}"#, "best").expect_err("streams vacío debe fallar");
        assert!(
            err_empty.to_string().contains("flujos"),
            "error esperado en español: {err_empty}"
        );
    }

    #[test]
    fn direct_output_uses_stderr_when_stdout_is_empty_or_invalid_json() {
        let stderr = "linea previa\nerror: No se pudo conectar con Twitch\n";
        let err_empty = parse_direct_output("", stderr, "best")
            .expect_err("stdout vacío debe fallar con detalle de stderr");
        let msg = err_empty.to_string();
        assert!(
            msg.contains("No se pudo conectar con Twitch"),
            "el error debe incluir las últimas líneas de stderr: {msg}"
        );
        assert!(
            !msg.contains("EOF while parsing"),
            "no debe mostrar el error crudo de EOF: {msg}"
        );

        let err_bad = parse_direct_output("no-es-json", "detalle util de stderr\n", "best")
            .expect_err("JSON inválido debe incluir stderr");
        assert!(
            err_bad.to_string().contains("detalle util de stderr"),
            "el error debe incluir stderr ante JSON inválido: {err_bad}"
        );

        let err_offline = parse_direct_output("", "error: No playable streams found\n", "best")
            .expect_err("stderr de canal offline debe detectarse");
        assert!(matches!(err_offline, ProbeError::Offline));
    }

    #[test]
    fn stream_url_output_uses_stderr_when_stdout_lacks_url_or_error() {
        let ok = parse_stream_url_output("https://cdn.example/video.m3u8\n", "")
            .expect("debe extraer la URL válida");
        assert_eq!(ok, "https://cdn.example/video.m3u8");

        let stderr = "uno\ndos\ntres\nerror: fallo de conexión\n";
        let err_empty = parse_stream_url_output("", stderr)
            .expect_err("stdout vacío debe fallar usando las últimas líneas de stderr");
        let msg = err_empty.to_string();
        assert!(
            msg.contains("error: fallo de conexión") && msg.contains("tres"),
            "debe incluir las últimas líneas de stderr: {msg}"
        );
        assert!(
            !msg.contains("uno"),
            "sólo debe incluir las últimas {MAX_STDERR_TAIL_LINES} líneas de stderr: {msg}"
        );

        let err_info = parse_stream_url_output(
            "[cli][info] Found matching plugin twitch\n",
            "error: tiempo agotado\n",
        )
        .expect_err("stdout sin URL ni error debe recurrir a stderr");
        assert!(
            err_info.to_string().contains("tiempo agotado"),
            "debe reportar el detalle de stderr: {err_info}"
        );

        let err_both_empty = parse_stream_url_output("", "")
            .expect_err("stdout y stderr vacíos deben devolver mensaje claro");
        assert!(
            !err_both_empty.to_string().trim().is_empty(),
            "el mensaje de error nunca debe quedar vacío"
        );
    }

    #[test]
    fn direct_probe_args_validate_and_normalize_inputs() {
        let opts = StreamOpts {
            low_latency: true,
            codecs: "h264".into(),
        };
        let args = probe_direct_args("HTTPS://WWW.TWITCH.TV:443/ibai", "720p60,best", &opts)
            .expect("argumentos válidos");
        assert_eq!(
            args,
            vec![
                "--json",
                "--twitch-supported-codecs=h264",
                "--twitch-low-latency",
                "--",
                "https://www.twitch.tv/ibai",
            ]
        );
        assert!(probe_direct_args("https://www.twitch.tv/ibai", "--player=calc", &opts).is_err());
        assert!(probe_direct_args("http://evil.com/x", "best", &opts).is_err());
    }

    #[tokio::test]
    async fn output_drain_keeps_reading_after_receiver_drops() {
        use tokio::io::AsyncWriteExt;

        /// Búfer pequeño en memoria para forzar bloqueo si nadie drena el extremo lector.
        const TEST_PIPE_CAPACITY: usize = 256;
        /// Repeticiones suficientes para superar con holgura la capacidad del búfer de prueba.
        const DRAIN_REPEAT_LINES: usize = 32;
        /// Límite de espera holgado para la escritura drenada en el test.
        const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

        let (mut writer, reader) = tokio::io::duplex(TEST_PIPE_CAPACITY);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let listening = Arc::new(AtomicBool::new(true));
        spawn_output_drain(
            Box::new(reader),
            tx,
            Arc::clone(&listening),
            AdWatch::default(),
        );

        writer
            .write_all(b"[cli][info] http://127.0.0.1:50000/\n")
            .await
            .expect("escribir primera línea");
        let first = rx.recv().await.expect("debe llegar la primera línea");
        assert_eq!(
            extract_local_url(&first).as_deref(),
            Some("http://127.0.0.1:50000/")
        );

        listening.store(false, Ordering::Relaxed);
        drop(rx);

        let payload = "linea de relleno tras encontrar la url\n".repeat(DRAIN_REPEAT_LINES);
        tokio::time::timeout(DRAIN_TIMEOUT, writer.write_all(payload.as_bytes()))
            .await
            .expect("la escritura no debe bloquearse")
            .expect("debe drenarse sin error");
    }

    /// Los anuncios llegan cuando ya nadie espera la URL (también el pre-roll, porque
    /// Streamlink abre el directo al conectarse mpv).
    #[tokio::test]
    async fn output_drain_follows_ad_breaks_after_the_url_until_the_process_ends() {
        use tokio::io::AsyncWriteExt;

        /// Límite de espera holgado para que la tarea procese lo escrito.
        const WAIT_TIMEOUT: Duration = Duration::from_secs(2);

        async fn wait_for(ads: &AdWatch, paused: bool) {
            tokio::time::timeout(WAIT_TIMEOUT, async {
                while ads.lock().unwrap().countdown(Instant::now()).is_some() != paused {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("la pausa debía quedar en {paused}"));
        }

        let (mut writer, reader) = tokio::io::duplex(1024);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        drop(rx);
        let ads = AdWatch::default();
        spawn_output_drain(
            Box::new(reader),
            tx,
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&ads),
        );

        writer
            .write_all(
                b"[plugins.twitch][info] Detected advertisement break of 30 seconds\n\
                  [stream.hls][info] Filtering out segments and pausing stream output\n",
            )
            .await
            .expect("escribir la pausa");
        wait_for(&ads, true).await;

        writer
            .write_all(b"[stream.hls][info] Resuming stream output\n")
            .await
            .expect("escribir la reanudación");
        wait_for(&ads, false).await;

        writer
            .write_all(b"[plugins.twitch][info] Waiting for pre-roll ads to finish, be patient\n")
            .await
            .expect("escribir el pre-roll");
        wait_for(&ads, true).await;
        drop(writer);
        wait_for(&ads, false).await;
    }

    #[test]
    fn direct_url_cache_hits_before_ttl_and_expires_after_120s() {
        let mut cache = DirectUrlCache::new();
        let t0 = Instant::now();
        let key = DirectCacheKey {
            url: "https://www.twitch.tv/gaules".into(),
            codecs: "h264".into(),
            low_latency: true,
        };
        let parsed = parse_direct_probe(
            r#"{
                "metadata": {"author": "Gaules", "category": "CS2", "title": "Directo"},
                "streams": {
                    "480p": {"type": "hls", "url": "https://cdn.example/480p.m3u8"},
                    "720p60": {"type": "hls", "url": "https://cdn.example/720p60.m3u8"},
                    "best": {"type": "hls", "url": "https://cdn.example/best.m3u8"}
                }
            }"#,
            "480p",
        )
        .expect("probe válido");

        cache.insert(key.clone(), parsed.probe, parsed.urls, t0);

        // Acierto dentro de los 120 s reutilizando otra calidad del mismo mapa.
        let hit = cache
            .get(&key, "720p60", t0 + Duration::from_secs(119))
            .expect("debe acertar antes de 120 s");
        assert_eq!(hit.url, "https://cdn.example/720p60.m3u8");
        assert_eq!(hit.probe.qualities, vec!["720p60", "480p"]);

        // Expirado al alcanzar 120 s.
        assert!(
            cache.get(&key, "720p60", t0 + DIRECT_CACHE_TTL).is_none(),
            "la entrada debe expirar a los 120 s"
        );
        assert_eq!(cache.len(), 0, "la entrada expirada debe purgarse");
    }

    #[test]
    fn direct_url_cache_enforces_capacity_and_invalidates_by_url() {
        let mut cache = DirectUrlCache::with_limits(DIRECT_CACHE_TTL, 2);
        let t0 = Instant::now();
        let make_key = |login: &str| DirectCacheKey {
            url: format!("https://www.twitch.tv/{login}"),
            codecs: "h264".into(),
            low_latency: true,
        };
        let urls = HashMap::from([(
            "480p".to_string(),
            "https://cdn.example/480.m3u8".to_string(),
        )]);

        cache.insert(make_key("a"), Probe::default(), urls.clone(), t0);
        cache.insert(
            make_key("b"),
            Probe::default(),
            urls.clone(),
            t0 + Duration::from_secs(1),
        );
        cache.insert(
            make_key("c"),
            Probe::default(),
            urls,
            t0 + Duration::from_secs(2),
        );

        assert_eq!(cache.len(), 2, "debe respetar el tope máximo de entradas");
        assert!(
            cache
                .get(&make_key("a"), "480p", t0 + Duration::from_secs(3))
                .is_none(),
            "debe expulsar la entrada más antigua"
        );
        assert!(
            cache
                .get(&make_key("b"), "480p", t0 + Duration::from_secs(3))
                .is_some()
        );

        cache.invalidate_url("https://www.twitch.tv/b");
        assert!(
            cache
                .get(&make_key("b"), "480p", t0 + Duration::from_secs(3))
                .is_none()
        );
        assert_eq!(cache.len(), 1);
    }
}
