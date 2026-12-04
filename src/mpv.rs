//! Control de mpv: se lanza incrustado en una ventana hija (`--wid`) y se maneja por su IPC
//! JSON a través de una tubería con nombre de Windows.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::sync::{mpsc, oneshot};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

use crate::streamlink::CREATE_NO_WINDOW;

/// Propiedades que se observan siempre para mantener la interfaz al día.
pub const OBSERVED: &[&str] = &[
    "pause",
    "volume",
    "mute",
    "time-pos",
    "duration",
    "demuxer-cache-state",
    "paused-for-cache",
    "video-params",
    "core-idle",
    "eof-reached",
    "vid",
];

/// Atajos dentro de la ventana del vídeo: se reenvían a la app como `client-message`.
pub const INPUT_CONF: &str = "\
MBTN_LEFT script-message purpura click
MBTN_LEFT_DBL script-message purpura dblclick
MBTN_RIGHT script-message purpura rclick
WHEEL_UP script-message purpura wheel_up
WHEEL_DOWN script-message purpura wheel_down
SPACE script-message purpura key space
m script-message purpura key m
f script-message purpura key f
ESC script-message purpura key esc
LEFT script-message purpura key left
RIGHT script-message purpura key right
UP script-message purpura key up
DOWN script-message purpura key down
c script-message purpura key c
l script-message purpura key l
p script-message purpura key p
t script-message purpura key t
h script-message purpura key h
a script-message purpura key a
i script-message purpura key i
";

/// Escribe el input.conf en la carpeta de datos y devuelve su ruta.
pub fn write_input_conf() -> anyhow::Result<PathBuf> {
    let dir = crate::paths::data_dir().join("mpv");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("input.conf");
    std::fs::write(&path, INPUT_CONF).context("escribir input.conf")?;
    Ok(path)
}

/// Reserva de caché en disco por minuto de retroceso en el reproductor principal (~1 MiB/s a 1080p60).
const PRIMARY_BACK_MIB_PER_MIN: u32 = 64;
/// Tope de caché de retroceso en disco para el reproductor principal (4 GiB).
const MAX_PRIMARY_BACK_MIB: u32 = 4096;
/// Búfer de retroceso en RAM para reproductores secundarios del mosaico sin caché en disco.
const SECONDARY_DEMUXER_BACK_MIB: u32 = 16;

/// Configuración de caché de mpv derivada del papel del reproductor (principal o secundario).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheConfig {
    pub disk_cache: bool,
    pub max_back_mib: u32,
}

/// Decide los parámetros de caché de mpv según si el reproductor usa caché en disco
/// (principal) o sólo un búfer reducido en RAM (secundario del mosaico).
pub fn cache_config_for_role(disk_cache: bool, rewind_minutes: u32) -> CacheConfig {
    if disk_cache {
        let max_back_mib =
            (rewind_minutes.max(1) * PRIMARY_BACK_MIB_PER_MIN).min(MAX_PRIMARY_BACK_MIB);
        CacheConfig {
            disk_cache: true,
            max_back_mib,
        }
    } else {
        CacheConfig {
            disk_cache: false,
            max_back_mib: SECONDARY_DEMUXER_BACK_MIB,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MpvOptions {
    pub exe: PathBuf,
    /// Ventana donde dibujar. `None` = sin vídeo (pruebas).
    pub wid: Option<isize>,
    pub volume: f64,
    pub muted: bool,
    pub hwdec: bool,
    pub rewind_minutes: u32,
    /// Usar caché de retroceso en disco (`true` en principal; `false` en secundarios del mosaico).
    pub disk_cache: bool,
    pub input_conf: PathBuf,
    pub log_file: Option<PathBuf>,
    /// Apagar la sesión propia de mpv en el panel de medios de Windows (la app pone la suya).
    pub no_media_controls: bool,
}

#[derive(Debug, Clone)]
pub enum MpvEvent {
    /// Cambio en una propiedad observada.
    Prop(String, Value),
    /// Evento de mpv (`file-loaded`, `end-file`, …) con su JSON completo.
    Event(String, Value),
    /// Mensaje de nuestro input.conf: "click", "key space", …
    Input(Vec<String>),
    /// Se perdió la conexión IPC (mpv se cerró).
    Closed,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// Canal para enviar órdenes a mpv; se puede clonar y usar desde cualquier tarea.
#[derive(Clone)]
pub struct MpvHandle {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
}

/// Proceso de mpv con su canal IPC. Al soltarlo se cierra mpv.
pub struct Mpv {
    child: Option<Child>,
    handle: MpvHandle,
}

impl std::ops::Deref for Mpv {
    type Target = MpvHandle;
    fn deref(&self) -> &MpvHandle {
        &self.handle
    }
}

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

fn random_bytes(buf: &mut [u8]) -> anyhow::Result<()> {
    // SAFETY: `buf` es un slice mutable válido durante toda la llamada y `None` junto con
    // `BCRYPT_USE_SYSTEM_PREFERRED_RNG` delega en el CSPRNG preferido del sistema sin
    // requerir un handle de algoritmo abierto.
    let status = unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    status
        .ok()
        .context("no se pudo generar entropía para la tubería IPC de mpv")
}

fn next_pipe_name_with(
    fill_random: impl FnOnce(&mut [u8]) -> anyhow::Result<()>,
) -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes)?;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(format!(
        r"\\.\pipe\purpura-{}-{}-{hex}",
        std::process::id(),
        PIPE_SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

fn next_pipe_name() -> anyhow::Result<String> {
    next_pipe_name_with(random_bytes)
}

impl Mpv {
    /// Lanza mpv. `on_event` se llama desde una tarea de tokio por cada evento.
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        opts: &MpvOptions,
        on_event: impl Fn(MpvEvent) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let pipe_name = next_pipe_name()?;
        let args = build_args(opts, &pipe_name);
        let child = Command::new(&opts.exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .with_context(|| format!("no se pudo lanzar mpv ({})", opts.exe.display()))?;

        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::default();
        let mpv = Self {
            child: Some(child),
            handle: MpvHandle {
                tx,
                pending: pending.clone(),
                next_id: Arc::new(AtomicU64::new(1000)),
            },
        };
        for (i, prop) in OBSERVED.iter().enumerate() {
            mpv.send(json!({ "command": ["observe_property", i + 1, prop] }));
        }
        rt.spawn(run_ipc(pipe_name, rx, pending, Arc::new(on_event)));
        Ok(mpv)
    }

    pub fn handle(&self) -> MpvHandle {
        self.handle.clone()
    }

    pub fn is_running(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }
}

impl MpvHandle {
    fn send(&self, msg: Value) {
        let _ = self.tx.send(msg.to_string());
    }

    /// Ejecuta un comando sin esperar respuesta: `["seek", -10, "relative"]`.
    pub fn command(&self, args: Value) {
        self.send(json!({ "command": args }));
    }

    pub fn set(&self, prop: &str, value: impl Into<Value>) {
        self.command(json!(["set_property", prop, value.into()]));
    }

    /// Ejecuta un comando y espera su respuesta.
    pub async fn request(&self, args: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id, tx);
        }
        self.send(json!({ "command": args, "request_id": id }));
        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => bail!("mpv: {e}"),
            Ok(Err(_)) => bail!("mpv cerró la conexión"),
            Err(_) => bail!("mpv no respondió"),
        }
    }

    /// Aplica las propiedades de caché del papel actual justo antes de cargar un flujo.
    pub fn apply_cache_config(&self, config: &CacheConfig, cache_dir: &std::path::Path) {
        self.set("demuxer-cache-dir", cache_dir.display().to_string());
        self.set(
            "cache-on-disk",
            if config.disk_cache { "yes" } else { "no" },
        );
        self.set(
            "demuxer-max-back-bytes",
            format!("{}MiB", config.max_back_mib),
        );
    }

    /// Carga una URL. `options` son opciones por archivo (p. ej. `start=120`).
    pub fn load(&self, url: &str, options: &[(&str, String)]) {
        let opts: serde_json::Map<String, Value> = options
            .iter()
            .map(|(k, v)| ((*k).to_string(), Value::String(v.clone())))
            .collect();
        self.send(json!({
            "command": { "name": "loadfile", "url": url, "flags": "replace", "options": opts }
        }));
    }

    pub fn stop(&self) {
        self.command(json!(["stop"]));
    }

    pub fn show_text(&self, text: &str) {
        self.command(json!(["show-text", text, 1800]));
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        self.command(json!(["quit"]));
        if let Some(mut child) = self.child.take() {
            // Damos un momento a mpv para cerrar limpio (borra su caché en disco) y luego forzamos.
            std::thread::spawn(move || {
                for _ in 0..20 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

fn push_cache_args(args: &mut Vec<String>, opts: &MpvOptions) {
    let cache = cache_config_for_role(opts.disk_cache, opts.rewind_minutes);
    let cache_dir = crate::paths::video_cache_dir();
    args.push(format!(
        "--demuxer-max-back-bytes={}MiB",
        cache.max_back_mib
    ));
    args.push(format!(
        "--cache-on-disk={}",
        if cache.disk_cache { "yes" } else { "no" }
    ));
    // Siempre apuntamos a `mpv-cache` incluso en secundarios: si se promocionan después
    // activando `cache-on-disk` por IPC, mpv escribirá en nuestra carpeta y nunca en `~~cache`.
    args.push(format!("--demuxer-cache-dir={}", cache_dir.display()));
}

fn build_args(opts: &MpvOptions, pipe: &str) -> Vec<String> {
    let mut args = vec![
        "--no-config".to_string(),
        format!("--input-ipc-server={pipe}"),
        format!("--input-conf={}", opts.input_conf.display()),
        "--input-default-bindings=no".into(),
        "--input-vo-keyboard=yes".into(),
        "--idle=yes".into(),
        "--keep-open=yes".into(),
        "--keep-open-pause=no".into(),
        "--osc=no".into(),
        "--load-scripts=no".into(),
        "--ytdl=no".into(),
        "--terminal=no".into(),
        "--title=Purpura".into(),
        "--audio-display=no".into(),
        "--cursor-autohide=1500".into(),
        "--osd-font-size=28".into(),
        "--osd-duration=1500".into(),
        "--network-timeout=20".into(),
        "--cache=yes".into(),
        "--demuxer-seekable-cache=yes".into(),
        "--demuxer-max-bytes=48MiB".into(),
        "--volume-max=130".into(),
        format!("--volume={:.0}", opts.volume.clamp(0.0, 130.0)),
        format!("--mute={}", if opts.muted { "yes" } else { "no" }),
        format!("--hwdec={}", if opts.hwdec { "auto-safe" } else { "no" }),
    ];
    push_cache_args(&mut args, opts);
    match opts.wid {
        Some(wid) => {
            args.push(format!("--wid={wid}"));
            args.push("--force-window=yes".into());
        }
        None => {
            args.push("--vo=null".into());
            args.push("--force-window=no".into());
        }
    }
    if opts.no_media_controls {
        args.push("--media-controls=no".into());
    }
    if let Some(log) = &opts.log_file {
        args.push("--msg-level=all=warn".into());
        args.push(format!("--log-file={}", log.display()));
    }
    args
}

/// Decide si se incluye `--media-controls=no` según el resultado de la detección en segundo plano.
/// Sólo se pasa cuando se confirmó soporte (`Some(true)`) para no romper versiones antiguas de mpv.
pub fn use_no_media_controls(supported: Option<bool>) -> bool {
    matches!(supported, Some(true))
}

/// ¿Admite este mpv `--media-controls`? (desde 0.40; con un mpv más antiguo pasar la opción
/// impediría que arrancase). Se consulta en segundo plano con `--list-options`.
pub fn supports_media_controls(exe: &std::path::Path) -> bool {
    list_options(exe).is_some_and(|out| lists_option(&out, "--media-controls"))
}

fn list_options(exe: &std::path::Path) -> Option<String> {
    // mpv.exe es una app de ventana; su compañero mpv.com escribe en la consola.
    let console = exe.with_extension("com");
    let program = if console.is_file() {
        console
    } else {
        exe.to_path_buf()
    };
    let out = Command::new(program)
        .arg("--list-options")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn lists_option(listing: &str, name: &str) -> bool {
    listing
        .lines()
        .any(|l| l.split_whitespace().next() == Some(name))
}

async fn connect(pipe: &str) -> anyhow::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    let mut last_err = None;
    for _ in 0..100 {
        match ClientOptions::new().open(pipe) {
            Ok(client) => return Ok(client),
            Err(err) => last_err = Some(err),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(anyhow!(
        "no se pudo conectar con mpv ({})",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

async fn run_ipc(
    pipe: String,
    mut rx: mpsc::UnboundedReceiver<String>,
    pending: Pending,
    on_event: Arc<dyn Fn(MpvEvent) + Send + Sync>,
) {
    let client = match connect(&pipe).await {
        Ok(c) => c,
        Err(err) => {
            log::warn!("{err:#}");
            on_event(MpvEvent::Closed);
            return;
        }
    };
    let (reader, mut writer) = tokio::io::split(client);

    let writer_task = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err()
                || writer.write_all(b"\n").await.is_err()
            {
                break;
            }
        }
    });

    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(ev) = parse_message(&msg, &pending) {
            on_event(ev);
        }
    }
    writer_task.abort();
    on_event(MpvEvent::Closed);
}

/// Traduce un mensaje JSON de mpv a un evento (o resuelve una petición pendiente).
fn parse_message(msg: &Value, pending: &Pending) -> Option<MpvEvent> {
    if let Some(id) = msg.get("request_id").and_then(Value::as_u64) {
        let waiter = pending.lock().ok().and_then(|mut m| m.remove(&id));
        if let Some(waiter) = waiter {
            let error = msg
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("success");
            let result = if error == "success" {
                Ok(msg.get("data").cloned().unwrap_or(Value::Null))
            } else {
                Err(error.to_string())
            };
            let _ = waiter.send(result);
        }
        return None;
    }
    let event = msg.get("event")?.as_str()?;
    match event {
        "property-change" => {
            let name = msg.get("name")?.as_str()?.to_string();
            let data = msg.get("data").cloned().unwrap_or(Value::Null);
            Some(MpvEvent::Prop(name, data))
        }
        "client-message" => {
            let args: Vec<String> = msg
                .get("args")?
                .as_array()?
                .iter()
                .filter_map(|a| a.as_str().map(str::to_string))
                .collect();
            (args.first().map(String::as_str) == Some("purpura"))
                .then(|| MpvEvent::Input(args[1..].to_vec()))
        }
        other => Some(MpvEvent::Event(other.to_string(), msg.clone())),
    }
}

/// Rango que se puede recorrer en la caché: (inicio, fin) en segundos de reproducción.
pub fn seekable_range(cache_state: &Value) -> Option<(f64, f64)> {
    let ranges = cache_state.get("seekable-ranges")?.as_array()?;
    let start = ranges
        .iter()
        .filter_map(|r| r.get("start").and_then(Value::as_f64))
        .fold(f64::INFINITY, f64::min);
    let end = ranges
        .iter()
        .filter_map(|r| r.get("end").and_then(Value::as_f64))
        .fold(f64::NEG_INFINITY, f64::max);
    (start.is_finite() && end.is_finite() && end > start).then_some((start, end))
}

/// Borra restos de la caché de vídeo de ejecuciones anteriores (los archivos en uso se ignoran).
pub fn clean_video_cache() {
    let dir = crate::paths::video_cache_dir();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_property_change() {
        let pending: Pending = Arc::default();
        let msg = json!({"event":"property-change","id":1,"name":"pause","data":true});
        match parse_message(&msg, &pending) {
            Some(MpvEvent::Prop(name, v)) => {
                assert_eq!(name, "pause");
                assert_eq!(v, json!(true));
            }
            other => panic!("evento inesperado: {other:?}"),
        }
    }

    #[test]
    fn parses_our_client_messages_only() {
        let pending: Pending = Arc::default();
        let ours = json!({"event":"client-message","args":["purpura","key","space"]});
        match parse_message(&ours, &pending) {
            Some(MpvEvent::Input(args)) => assert_eq!(args, vec!["key", "space"]),
            other => panic!("evento inesperado: {other:?}"),
        }
        let foreign = json!({"event":"client-message","args":["otro","x"]});
        assert!(parse_message(&foreign, &pending).is_none());
    }

    #[test]
    fn resolves_pending_requests() {
        let pending: Pending = Arc::default();
        let (tx, mut rx) = oneshot::channel();
        pending.lock().expect("lock").insert(7, tx);
        let reply = json!({"request_id":7,"error":"success","data":"0.42"});
        assert!(parse_message(&reply, &pending).is_none());
        assert_eq!(rx.try_recv().expect("respuesta"), Ok(json!("0.42")));
    }

    #[test]
    fn option_listing_is_matched_by_whole_name() {
        let listing =
            " --input-media-keys   Flag (default: yes)\n --media-controls   Flag (default: yes)\n";
        assert!(lists_option(listing, "--media-controls"));
        assert!(!lists_option(listing, "--media"));
        assert!(!lists_option(
            " --input-media-keys  Flag\n",
            "--media-controls"
        ));
    }

    #[test]
    fn seekable_range_merges() {
        let state =
            json!({"seekable-ranges":[{"start":10.0,"end":20.0},{"start":25.0,"end":40.5}]});
        assert_eq!(seekable_range(&state), Some((10.0, 40.5)));
        assert_eq!(seekable_range(&json!({"seekable-ranges":[]})), None);
    }

    #[test]
    fn args_include_embedding_and_cache() {
        let opts = MpvOptions {
            exe: PathBuf::from("mpv.exe"),
            wid: Some(1234),
            volume: 50.0,
            muted: false,
            hwdec: true,
            rewind_minutes: 5,
            disk_cache: true,
            input_conf: PathBuf::from("input.conf"),
            log_file: None,
            no_media_controls: true,
        };
        let args = build_args(&opts, r"\\.\pipe\x");
        assert!(args.contains(&"--wid=1234".to_string()));
        assert!(args.contains(&"--demuxer-max-back-bytes=320MiB".to_string()));
        assert!(args.contains(&"--cache-on-disk=yes".to_string()));
        assert!(args.iter().any(|a| a.starts_with("--demuxer-cache-dir=")));
        assert!(args.contains(&"--media-controls=no".to_string()));
        assert!(args.contains(&"--input-ipc-server=\\\\.\\pipe\\x".to_string()));
    }

    #[test]
    fn secondary_tile_disables_disk_cache_and_uses_small_back_buffer() {
        /// Identificador ficticio de ventana hija para la prueba de argumentos.
        const TEST_WID: isize = 5678;
        /// Volumen intermedio de prueba.
        const TEST_VOLUME: f64 = 50.0;
        /// Minutos de retroceso configurados que deben ignorarse en secundarios sin caché en disco.
        const TEST_REWIND_MINUTES: u32 = 10;

        let opts = MpvOptions {
            exe: PathBuf::from("mpv.exe"),
            wid: Some(TEST_WID),
            volume: TEST_VOLUME,
            muted: true,
            hwdec: true,
            rewind_minutes: TEST_REWIND_MINUTES,
            disk_cache: false,
            input_conf: PathBuf::from("input.conf"),
            log_file: None,
            no_media_controls: false,
        };
        let args = build_args(&opts, r"\\.\pipe\sec");
        assert!(args.contains(&"--cache-on-disk=no".to_string()));
        assert!(!args.contains(&"--cache-on-disk=yes".to_string()));
        assert!(
            args.iter().any(|a| a.starts_with("--demuxer-cache-dir=")),
            "los secundarios también deben apuntar a mpv-cache para futuras promociones"
        );
        assert!(args.contains(&format!(
            "--demuxer-max-back-bytes={SECONDARY_DEMUXER_BACK_MIB}MiB"
        )));
    }

    #[test]
    fn cache_config_for_role_computes_primary_and_secondary_limits() {
        /// Minutos de retroceso habituales para el reproductor principal.
        const REWIND_FIVE_MIN: u32 = 5;
        /// Minutos exagerados para verificar el tope superior en disco.
        const REWIND_EXCESSIVE_MIN: u32 = 1000;
        /// Cero minutos debe acotarse a un mínimo de un minuto en el principal.
        const REWIND_ZERO_MIN: u32 = 0;

        let primary = cache_config_for_role(true, REWIND_FIVE_MIN);
        assert_eq!(
            primary,
            CacheConfig {
                disk_cache: true,
                max_back_mib: REWIND_FIVE_MIN * PRIMARY_BACK_MIB_PER_MIN,
            }
        );

        let min_primary = cache_config_for_role(true, REWIND_ZERO_MIN);
        assert_eq!(min_primary.max_back_mib, PRIMARY_BACK_MIB_PER_MIN);

        let capped = cache_config_for_role(true, REWIND_EXCESSIVE_MIN);
        assert_eq!(capped.max_back_mib, MAX_PRIMARY_BACK_MIB);

        let secondary = cache_config_for_role(false, REWIND_FIVE_MIN);
        assert_eq!(
            secondary,
            CacheConfig {
                disk_cache: false,
                max_back_mib: SECONDARY_DEMUXER_BACK_MIB,
            }
        );
    }

    #[test]
    fn pipe_names_are_unique_and_follow_random_pattern() {
        let prefix = format!(r"\\.\pipe\purpura-{}-", std::process::id());
        let first = next_pipe_name().expect("primer nombre de tubería");
        let second = next_pipe_name().expect("segundo nombre de tubería");
        assert_ne!(first, second);

        let parse = |name: &str| -> (u64, String) {
            let rest = name
                .strip_prefix(&prefix)
                .unwrap_or_else(|| panic!("prefijo inesperado: {name}"));
            let (seq, hex) = rest
                .split_once('-')
                .unwrap_or_else(|| panic!("falta sufijo aleatorio: {name}"));
            let seq: u64 = seq
                .parse()
                .unwrap_or_else(|_| panic!("secuencia no numérica: {name}"));
            assert_eq!(hex.len(), 32, "se esperaban 32 dígitos hex en {name}");
            assert!(
                hex.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "sufijo no es hex minúscula: {name}"
            );
            (seq, hex.to_string())
        };

        let (seq1, hex1) = parse(&first);
        let (seq2, hex2) = parse(&second);
        assert!(seq2 > seq1, "secuencia debe crecer: {seq1} -> {seq2}");
        assert_ne!(hex1, hex2, "sufijos aleatorios no deberían coincidir");
    }

    #[test]
    fn pipe_name_propagates_rng_error_without_fallback() {
        let err = next_pipe_name_with(|_| bail!("fallo simulado de CSPRNG"))
            .expect_err("debe fallar si BCryptGenRandom falla");
        assert!(err.to_string().contains("fallo simulado"));
    }

    #[test]
    fn media_controls_option_only_enabled_when_confirmed_supported() {
        assert!(use_no_media_controls(Some(true)));
        assert!(!use_no_media_controls(Some(false)));
        assert!(!use_no_media_controls(None));
    }
}
