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
        let mut args = vec!["--twitch-supported-codecs".to_string(), self.codecs.clone()];
        if self.low_latency {
            args.push("--twitch-low-latency".into());
        }
        args
    }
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
    let fut = base_command(exe)
        .arg("--json")
        .args(opts.args())
        .arg(url)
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
    let fut = base_command(exe)
        .arg("--stream-url")
        .args(opts.args())
        .arg(url)
        .arg(format!("{quality},best"))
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
    let quality_arg = if quality.contains(',') || quality == "best" {
        quality.to_string()
    } else {
        format!("{quality},best")
    };
    let mut child = base_command(exe)
        .args([
            "--player-external-http",
            "--player-external-http-interface",
            "127.0.0.1",
            "--loglevel",
            "info",
        ])
        .args(opts.args())
        .arg(url)
        .arg(&quality_arg)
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
}
