//! Integración con Streamlink, que resuelve los streams de Twitch (mantenido por la comunidad).
//! Así la app no depende de APIs internas de Twitch: si cambian, basta con actualizar Streamlink.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// Evita que se abra una consola al lanzar procesos.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

/// Consulta calidades y metadatos (título, categoría) de un directo, vídeo o clip.
pub async fn probe(exe: &Path, url: &str, opts: &StreamOpts) -> Result<Probe, ProbeError> {
    let args = probe_args(url, opts).map_err(|e| ProbeError::Failed(e.to_string()))?;
    let fut = base_command(exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    let out = tokio::time::timeout(Duration::from_secs(30), fut)
        .await
        .map_err(|_| ProbeError::Failed("streamlink tardó demasiado en responder".into()))?
        .map_err(|e| ProbeError::Failed(format!("no se pudo ejecutar streamlink: {e}")))?;
    parse_probe(&String::from_utf8_lossy(&out.stdout))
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
    let out = tokio::time::timeout(Duration::from_secs(30), fut)
        .await
        .context("streamlink tardó demasiado")?
        .context("no se pudo ejecutar streamlink")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().map(str::trim).find(|l| l.starts_with("http"));
    match line {
        Some(u) => Ok(u.to_string()),
        None => bail!("{}", text.trim()),
    }
}

/// Servidor HTTP local de Streamlink para un directo. Al soltarlo se mata el proceso.
pub struct LiveServer {
    pub child: Child,
    pub url: String,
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
    // Se siguen leyendo ambas salidas durante toda la vida del proceso; si no, el búfer de la
    // tubería se llenaría y streamlink se bloquearía.
    for reader in [
        Box::new(stdout) as Box<dyn tokio::io::AsyncRead + Send + Unpin>,
        Box::new(stderr),
    ] {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.contains("[error]") || line.contains("error:") {
                    log::warn!("streamlink: {line}");
                }
                let _ = tx.send(line);
            }
        });
    }
    drop(tx);

    let wait = async {
        let mut last = String::new();
        while let Some(line) = rx.recv().await {
            if let Some(found) = extract_local_url(&line) {
                return Ok(found);
            }
            if line.contains("error") {
                last = line.clone();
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
    };
    let found = match tokio::time::timeout(Duration::from_secs(25), wait).await {
        Ok(result) => result?,
        Err(_) => bail!("streamlink no respondió a tiempo"),
    };
    // Mantiene vivo el canal de líneas para que las tareas lectoras sigan drenando la salida.
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    Ok(LiveServer { child, url: found })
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
}
