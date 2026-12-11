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

use anyhow::{Context, bail};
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
/// `CLOSE_WIN quit` hace que mpv salga limpio al destruir su ventana anfitriona (`--wid`).
pub const INPUT_CONF: &str = "\
CLOSE_WIN quit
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
/// Búfer de retroceso en RAM con el retroceso apagado: basta para el último grupo de
/// fotogramas, que hace falta al saltar hacia delante para volver al directo.
const NO_REWIND_BACK_MIB: u32 = 4;
/// Búfer hacia delante de mpv. Lleno, deja de leer del directo.
const FORWARD_BUFFER_MIB: u32 = 48;
/// A partir de aquí (95 %) el búfer hacia delante se da por lleno.
pub const FORWARD_FULL_BYTES: u64 = FORWARD_BUFFER_MIB as u64 * 1024 * 1024 / 20 * 19;

/// Configuración de caché de mpv derivada del papel del reproductor (principal o secundario).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheConfig {
    pub disk_cache: bool,
    pub max_back_mib: u32,
    /// `demuxer-donate-buffer`: con él, mpv presta al búfer de atrás lo que no use el de delante.
    pub donate_buffer: bool,
}

/// Decide la caché de mpv de cualquier reproductor en todos los momentos (al arrancar, antes
/// de cargar y en caliente por IPC). `disk_cache` es el papel: principal (caché en disco) o
/// secundario del mosaico (búfer reducido en RAM). Con `rewind_minutes` en `None` (retroceso
/// apagado) ninguno usa disco ni guarda apenas nada hacia atrás.
pub fn cache_config_for_role(disk_cache: bool, rewind_minutes: Option<u32>) -> CacheConfig {
    let Some(minutes) = rewind_minutes else {
        return CacheConfig {
            disk_cache: false,
            max_back_mib: NO_REWIND_BACK_MIB,
            donate_buffer: false,
        };
    };
    let max_back_mib = if disk_cache {
        (minutes.max(1) * PRIMARY_BACK_MIB_PER_MIN).min(MAX_PRIMARY_BACK_MIB)
    } else {
        SECONDARY_DEMUXER_BACK_MIB
    };
    CacheConfig {
        disk_cache,
        max_back_mib,
        donate_buffer: true,
    }
}

fn yes_no(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

#[derive(Debug, Clone)]
pub struct MpvOptions {
    pub exe: PathBuf,
    /// Ventana donde dibujar. `None` = sin vídeo (pruebas).
    pub wid: Option<isize>,
    pub volume: f64,
    pub muted: bool,
    pub hwdec: bool,
    /// Minutos de retroceso, o `None` si el retroceso del directo está apagado.
    pub rewind_minutes: Option<u32>,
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
    /// `mpv` terminó al arrancar antes de abrir su canal IPC, con código de salida si existe.
    StartupExited(Option<i32>),
}

/// Espera máxima de una petición IPC (10 s): da margen a `dump-cache` en disco sin colgarse.
const IPC_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Espera máxima al activar o desactivar `cache-on-disk` en caliente por IPC al cambiar el foco (2 s).
const HOT_DISK_CACHE_TIMEOUT: Duration = Duration::from_secs(2);
/// Intentos de conexión IPC (100 × 100 ms = 10 s): cubre arranques lentos de mpv en frío.
const IPC_CONNECT_ATTEMPTS: usize = 100;
/// Pausa entre intentos IPC (100 ms × 100 = 10 s): responde pronto sin quemar CPU.
const IPC_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(100);
/// Sondeos de salida limpia al soltar mpv (20 × 100 ms = 2 s): tiempo para borrar `mpv-cache`.
const MPV_EXIT_POLL_ATTEMPTS: usize = 20;
/// Pausa entre sondeos de salida limpia de mpv (100 ms × 20 = 2 s) antes de forzar `kill`.
const MPV_EXIT_POLL_DELAY: Duration = Duration::from_millis(100);

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type SharedChild = Arc<Mutex<Option<Child>>>;

/// Canal para enviar órdenes a mpv; se puede clonar y usar desde cualquier tarea.
#[derive(Clone)]
pub struct MpvHandle {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
}

/// Proceso de mpv con su canal IPC. Al soltarlo se cierra mpv.
pub struct Mpv {
    child: SharedChild,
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
    /// Lanza mpv con vídeo activo. `on_event` se llama desde una tarea de tokio por cada evento.
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        opts: &MpvOptions,
        on_event: impl Fn(MpvEvent) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        Self::spawn_with_video(rt, opts, true, on_event)
    }

    /// Lanza mpv permitiendo arrancarlo ya sin vídeo (`--vid=no`) cuando aplica ahorro.
    pub fn spawn_with_video(
        rt: &tokio::runtime::Handle,
        opts: &MpvOptions,
        video_enabled: bool,
        on_event: impl Fn(MpvEvent) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let pipe_name = next_pipe_name()?;
        let args = build_args_with_video(opts, &pipe_name, video_enabled);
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
        let shared_child: SharedChild = Arc::new(Mutex::new(Some(child)));
        let mpv = Self {
            child: Arc::clone(&shared_child),
            handle: MpvHandle {
                tx,
                pending: pending.clone(),
                next_id: Arc::new(AtomicU64::new(1000)),
            },
        };
        for (i, prop) in OBSERVED.iter().enumerate() {
            mpv.send(json!({ "command": ["observe_property", i + 1, prop] }));
        }
        rt.spawn(run_ipc(
            pipe_name,
            rx,
            pending,
            shared_child,
            Arc::new(on_event),
        ));
        Ok(mpv)
    }

    pub fn handle(&self) -> MpvHandle {
        self.handle.clone()
    }

    pub fn is_running(&mut self) -> bool {
        let Ok(mut guard) = self.child.lock() else {
            return false;
        };
        match guard.as_mut() {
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

    fn remove_pending(&self, id: u64) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(&id);
        }
    }

    /// Ejecuta un comando y espera su respuesta.
    pub async fn request(&self, args: Value) -> anyhow::Result<Value> {
        self.request_with_timeout(args, IPC_REQUEST_TIMEOUT).await
    }

    async fn request_with_timeout(&self, args: Value, timeout: Duration) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id, tx);
        }
        let msg = json!({ "command": args, "request_id": id });
        if self.tx.send(msg.to_string()).is_err() {
            self.remove_pending(id);
            bail!("mpv cerró la conexión");
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => bail!("mpv: {e}"),
            Ok(Err(_)) => {
                self.remove_pending(id);
                bail!("mpv cerró la conexión")
            }
            Err(_) => {
                self.remove_pending(id);
                bail!("mpv no respondió")
            }
        }
    }

    /// Activa o desactiva en caliente la caché en disco con confirmación IPC real.
    pub async fn set_disk_cache(&self, config: CacheConfig) -> anyhow::Result<()> {
        self.set_disk_cache_with_timeout(config, HOT_DISK_CACHE_TIMEOUT)
            .await
    }

    async fn set_disk_cache_with_timeout(
        &self,
        config: CacheConfig,
        timeout: Duration,
    ) -> anyhow::Result<()> {
        let max_back = json!([
            "set_property",
            "demuxer-max-back-bytes",
            format!("{}MiB", config.max_back_mib)
        ]);
        let disk_flag = json!(["set_property", "cache-on-disk", yes_no(config.disk_cache)]);
        if config.disk_cache {
            self.request_with_timeout(max_back, timeout)
                .await
                .context("ajustar demuxer-max-back-bytes")?;
            self.request_with_timeout(disk_flag, timeout)
                .await
                .context("activar cache-on-disk")?;
        } else {
            self.request_with_timeout(disk_flag, timeout)
                .await
                .context("desactivar cache-on-disk")?;
            self.request_with_timeout(max_back, timeout)
                .await
                .context("ajustar demuxer-max-back-bytes")?;
        }
        let donate = json!([
            "set_property",
            "demuxer-donate-buffer",
            yes_no(config.donate_buffer)
        ]);
        self.request_with_timeout(donate, timeout)
            .await
            .context("ajustar demuxer-donate-buffer")?;
        Ok(())
    }

    /// Aplica las propiedades de caché del papel actual justo antes de cargar un flujo.
    pub fn apply_cache_config(&self, config: &CacheConfig, cache_dir: &std::path::Path) {
        self.set("demuxer-cache-dir", cache_dir.display().to_string());
        self.set("cache-on-disk", yes_no(config.disk_cache));
        self.set(
            "demuxer-max-back-bytes",
            format!("{}MiB", config.max_back_mib),
        );
        self.set("demuxer-donate-buffer", yes_no(config.donate_buffer));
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

    /// Pone en el OSD el overlay `id`: `(texto ASS, ancho y alto de su lienzo)`; `None` lo quita.
    pub fn osd_overlay(&self, id: u32, ass: Option<(&str, u32, u32)>) {
        let (format, data, res_x, res_y) = match ass {
            Some((data, res_x, res_y)) => ("ass-events", data, res_x, res_y),
            None => ("none", "", 0, 720),
        };
        self.command(json!({
            "name": "osd-overlay", "id": id, "format": format, "data": data,
            "res_x": res_x, "res_y": res_y,
        }));
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        self.command(json!(["quit"]));
        let child = self.child.lock().ok().and_then(|mut guard| guard.take());
        if let Some(mut child) = child {
            // Damos un momento a mpv para cerrar limpio (borra su caché en disco) y luego forzamos.
            std::thread::spawn(move || {
                for _ in 0..MPV_EXIT_POLL_ATTEMPTS {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(MPV_EXIT_POLL_DELAY);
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
    args.push(format!("--cache-on-disk={}", yes_no(cache.disk_cache)));
    args.push(format!(
        "--demuxer-donate-buffer={}",
        yes_no(cache.donate_buffer)
    ));
    // Siempre apuntamos a `mpv-cache` incluso en secundarios: si se promocionan después
    // activando `cache-on-disk` por IPC, mpv escribirá en nuestra carpeta y nunca en `~~cache`.
    args.push(format!("--demuxer-cache-dir={}", cache_dir.display()));
}

fn push_window_and_extra_args(args: &mut Vec<String>, opts: &MpvOptions, video_enabled: bool) {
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
    if !video_enabled {
        args.push("--vid=no".into());
    }
    if opts.no_media_controls {
        args.push("--media-controls=no".into());
    }
    if let Some(log) = &opts.log_file {
        args.push("--msg-level=all=warn".into());
        args.push(format!("--log-file={}", log.display()));
    }
}

fn build_args_with_video(opts: &MpvOptions, pipe: &str, video_enabled: bool) -> Vec<String> {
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
        format!("--demuxer-max-bytes={FORWARD_BUFFER_MIB}MiB"),
        "--volume-max=130".into(),
        format!("--volume={:.0}", opts.volume.clamp(0.0, 130.0)),
        format!("--mute={}", if opts.muted { "yes" } else { "no" }),
        format!("--hwdec={}", if opts.hwdec { "auto-safe" } else { "no" }),
    ];
    push_cache_args(&mut args, opts);
    push_window_and_extra_args(&mut args, opts, video_enabled);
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

/// Vacía las peticiones pendientes al soltar el guardia para despertar a quien espera.
struct ClearPendingOnDrop(Pending);

impl Drop for ClearPendingOnDrop {
    fn drop(&mut self) {
        if let Ok(mut map) = self.0.lock() {
            map.clear();
        }
    }
}

/// Estado del proceso hijo de mpv consultado entre reintentos de conexión IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildExit {
    Running,
    Exited(Option<i32>),
    Stopped,
}

fn check_child_exit(child: &SharedChild) -> ChildExit {
    let Ok(mut guard) = child.lock() else {
        return ChildExit::Running;
    };
    let Some(proc) = guard.as_mut() else {
        return ChildExit::Stopped;
    };
    match proc.try_wait() {
        Ok(Some(status)) => ChildExit::Exited(status.code()),
        Ok(None) | Err(_) => ChildExit::Running,
    }
}

/// Motivo por el que falló la conexión inicial con la tubería IPC de mpv.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectError {
    /// El reproductor se cerró voluntariamente mientras aún conectaba.
    Stopped,
    /// El proceso hijo salió antes de abrir el canal IPC.
    Exited(Option<i32>),
    /// Se agotaron los reintentos de conexión.
    Timeout(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Stopped => write!(f, "mpv se cerró durante la conexión IPC"),
            ConnectError::Exited(Some(c)) => {
                write!(f, "mpv terminó antes de abrir el canal IPC (código {c})")
            }
            ConnectError::Exited(None) => write!(f, "mpv terminó antes de abrir el canal IPC"),
            ConnectError::Timeout(err) => write!(f, "no se pudo conectar con mpv ({err})"),
        }
    }
}

async fn connect_with<T, E>(
    attempts: usize,
    delay: Duration,
    mut try_open: impl FnMut() -> Result<T, E>,
    mut check_exit: impl FnMut() -> ChildExit,
) -> Result<T, ConnectError>
where
    E: std::fmt::Display,
{
    let mut last_err = None;
    for attempt in 0..attempts {
        match try_open() {
            Ok(client) => return Ok(client),
            Err(err) => last_err = Some(err.to_string()),
        }
        match check_exit() {
            ChildExit::Exited(code) => return Err(ConnectError::Exited(code)),
            ChildExit::Stopped => return Err(ConnectError::Stopped),
            ChildExit::Running => {}
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(delay).await;
        }
    }
    Err(ConnectError::Timeout(last_err.unwrap_or_default()))
}

async fn connect(
    pipe: &str,
    child: &SharedChild,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, ConnectError> {
    connect_with(
        IPC_CONNECT_ATTEMPTS,
        IPC_CONNECT_RETRY_DELAY,
        || ClientOptions::new().open(pipe),
        || check_child_exit(child),
    )
    .await
}

async fn drive_ipc<R, W>(
    reader: R,
    mut writer: W,
    mut rx: mpsc::UnboundedReceiver<String>,
    pending: Pending,
    on_event: Arc<dyn Fn(MpvEvent) + Send + Sync>,
) where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let clear = ClearPendingOnDrop(Arc::clone(&pending));
    let writer_task = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err()
                || writer.write_all(b"\n").await.is_err()
                || writer.flush().await.is_err()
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
    let _ = writer_task.await;
    drop(clear);
    on_event(MpvEvent::Closed);
}

async fn run_ipc(
    pipe: String,
    rx: mpsc::UnboundedReceiver<String>,
    pending: Pending,
    child: SharedChild,
    on_event: Arc<dyn Fn(MpvEvent) + Send + Sync>,
) {
    let clear = ClearPendingOnDrop(Arc::clone(&pending));
    let client = match connect(&pipe, &child).await {
        Ok(c) => c,
        Err(ConnectError::Stopped) => {
            log::debug!("mpv se cerró voluntariamente durante la conexión IPC");
            drop(clear);
            on_event(MpvEvent::Closed);
            return;
        }
        Err(err @ ConnectError::Exited(code)) => {
            log::warn!("{err}");
            drop(clear);
            on_event(MpvEvent::StartupExited(code));
            return;
        }
        Err(err @ ConnectError::Timeout(_)) => {
            log::warn!("{err}");
            drop(clear);
            on_event(MpvEvent::Closed);
            return;
        }
    };
    let (reader, writer) = tokio::io::split(client);
    drive_ipc(reader, writer, rx, pending, on_event).await;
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

/// Bytes ya leídos por delante de la posición actual (`fw-bytes` de `demuxer-cache-state`).
pub fn forward_bytes(cache_state: &Value) -> u64 {
    cache_state
        .get("fw-bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0)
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
            rewind_minutes: Some(5),
            disk_cache: true,
            input_conf: PathBuf::from("input.conf"),
            log_file: None,
            no_media_controls: true,
        };
        let args = build_args_with_video(&opts, r"\\.\pipe\x", true);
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
            rewind_minutes: Some(TEST_REWIND_MINUTES),
            disk_cache: false,
            input_conf: PathBuf::from("input.conf"),
            log_file: None,
            no_media_controls: false,
        };
        let args = build_args_with_video(&opts, r"\\.\pipe\sec", true);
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

        let primary = cache_config_for_role(true, Some(REWIND_FIVE_MIN));
        assert_eq!(
            primary,
            CacheConfig {
                disk_cache: true,
                max_back_mib: REWIND_FIVE_MIN * PRIMARY_BACK_MIB_PER_MIN,
                donate_buffer: true,
            }
        );

        let min_primary = cache_config_for_role(true, Some(REWIND_ZERO_MIN));
        assert_eq!(min_primary.max_back_mib, PRIMARY_BACK_MIB_PER_MIN);

        let capped = cache_config_for_role(true, Some(REWIND_EXCESSIVE_MIN));
        assert_eq!(capped.max_back_mib, MAX_PRIMARY_BACK_MIB);

        let secondary = cache_config_for_role(false, Some(REWIND_FIVE_MIN));
        assert_eq!(
            secondary,
            CacheConfig {
                disk_cache: false,
                max_back_mib: SECONDARY_DEMUXER_BACK_MIB,
                donate_buffer: true,
            }
        );
    }

    #[test]
    fn rewind_off_uses_no_disk_and_minimal_back_buffer_for_every_role() {
        let off = CacheConfig {
            disk_cache: false,
            max_back_mib: NO_REWIND_BACK_MIB,
            donate_buffer: false,
        };
        // Principal y secundarios del mosaico reciben lo mismo.
        assert_eq!(cache_config_for_role(true, None), off);
        assert_eq!(cache_config_for_role(false, None), off);
        let secondary_on = cache_config_for_role(false, Some(5));
        assert!(
            off.max_back_mib <= secondary_on.max_back_mib,
            "apagado nunca retiene más que un secundario"
        );

        let opts = MpvOptions {
            exe: PathBuf::from("mpv.exe"),
            wid: Some(1),
            volume: 50.0,
            muted: false,
            hwdec: true,
            rewind_minutes: None,
            disk_cache: true,
            input_conf: PathBuf::from("input.conf"),
            log_file: None,
            no_media_controls: false,
        };
        let args = build_args_with_video(&opts, r"\\.\pipe\off", true);
        for expected in [
            "--cache-on-disk=no",
            "--demuxer-max-back-bytes=4MiB",
            "--demuxer-donate-buffer=no",
            "--demuxer-max-bytes=48MiB",
        ] {
            assert!(args.contains(&expected.to_string()), "falta {expected}");
        }
        assert!(!args.contains(&"--cache-on-disk=yes".to_string()));
    }

    #[test]
    fn forward_bytes_reads_the_demuxer_cache_state() {
        assert_eq!(forward_bytes(&json!({"fw-bytes": 1234})), 1234);
        assert_eq!(forward_bytes(&json!({"seekable-ranges": []})), 0);
        assert!(FORWARD_FULL_BYTES < u64::from(FORWARD_BUFFER_MIB) * 1024 * 1024);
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

    #[tokio::test]
    async fn request_timeout_clears_pending_entry() {
        /// Espera corta para provocar timeout rápido en el test sin bloquear.
        const SHORT_TIMEOUT: Duration = Duration::from_millis(20);
        let (tx, _rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let handle = MpvHandle {
            tx,
            pending: Arc::clone(&pending),
            next_id: Arc::new(AtomicU64::new(1)),
        };

        let err = handle
            .request_with_timeout(json!(["get_property", "pause"]), SHORT_TIMEOUT)
            .await
            .expect_err("la petición sin respuesta debe agotar la espera");
        assert!(err.to_string().contains("no respondió"), "{err}");
        assert!(
            pending.lock().expect("bloqueo de pending").is_empty(),
            "al expirar la espera debe limpiarse la clave en pending"
        );
    }

    #[tokio::test]
    async fn request_send_failure_clears_pending_immediately() {
        /// Límite holgado para confirmar que falla al instante sin esperar 10 s.
        const FAST_LIMIT: Duration = Duration::from_millis(250);
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        let pending: Pending = Arc::default();
        let handle = MpvHandle {
            tx,
            pending: Arc::clone(&pending),
            next_id: Arc::new(AtomicU64::new(1)),
        };

        let res =
            tokio::time::timeout(FAST_LIMIT, handle.request(json!(["get_property", "pause"])))
                .await
                .expect("no debe agotar la espera si el canal de envío está cerrado");
        assert!(res.is_err(), "debe devolver error al fallar el envío");
        assert!(
            pending.lock().expect("bloqueo de pending").is_empty(),
            "al fallar el envío debe limpiarse la clave en pending"
        );
    }

    #[tokio::test]
    async fn closing_ipc_wakes_pending_requests_immediately() {
        /// Capacidad mínima del par dúplex simulado en memoria.
        const DUPLEX_BUF: usize = 256;
        /// Límite holgado para comprobar que despierta enseguida y no espera 10 s.
        const WAKE_LIMIT: Duration = Duration::from_millis(400);

        let (client, server) = tokio::io::duplex(DUPLEX_BUF);
        let (reader, writer) = tokio::io::split(client);
        let (tx, rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let handle = MpvHandle {
            tx,
            pending: Arc::clone(&pending),
            next_id: Arc::new(AtomicU64::new(1)),
        };
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_flag = Arc::clone(&closed);
        let ipc_task = tokio::spawn(drive_ipc(
            reader,
            writer,
            rx,
            Arc::clone(&pending),
            Arc::new(move |ev| {
                if matches!(ev, MpvEvent::Closed) {
                    closed_flag.store(true, Ordering::SeqCst);
                }
            }),
        ));

        let req_task =
            tokio::spawn(
                async move { handle.request(json!(["get_property", "mpv-version"])).await },
            );
        tokio::task::yield_now().await;
        drop(server);

        let result = tokio::time::timeout(WAKE_LIMIT, req_task)
            .await
            .expect("el cierre de IPC debe despertar la petición al instante")
            .expect("la tarea de petición no debe entrar en pánico");
        assert!(result.is_err(), "la petición debe fallar al cerrarse IPC");
        ipc_task.await.expect("la tarea IPC debe terminar");
        assert!(pending.lock().expect("bloqueo de pending").is_empty());
        assert!(closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn connect_stops_immediately_when_child_already_exited() {
        /// Código de salida simulado de un proceso mpv que falla al arrancar.
        const EXIT_CODE: i32 = 42;
        /// Espera máxima holgada para verificar que no agota los 10 s de reintentos.
        const FAST_FAIL_LIMIT: Duration = Duration::from_millis(400);
        /// Número de intentos esperado antes de abortar al detectar la salida.
        const EXPECTED_ATTEMPTS: usize = 1;

        let mut tries = 0usize;
        let err = tokio::time::timeout(
            FAST_FAIL_LIMIT,
            connect_with(
                IPC_CONNECT_ATTEMPTS,
                IPC_CONNECT_RETRY_DELAY,
                || -> Result<(), &'static str> {
                    tries += 1;
                    Err("tubería inexistente")
                },
                || ChildExit::Exited(Some(EXIT_CODE)),
            ),
        )
        .await
        .expect("connect no debe agotar los reintentos si mpv ya salió")
        .expect_err("connect debe devolver error cuando mpv termina");
        assert_eq!(tries, EXPECTED_ATTEMPTS);
        assert!(
            err.to_string().contains(&EXIT_CODE.to_string()),
            "el error debe incluir el código de salida: {err}"
        );
    }

    #[test]
    fn args_disable_video_when_starting_with_video_off() {
        /// Identificador ficticio de ventana hija para la prueba de argumentos.
        const TEST_WID: isize = 4321;
        /// Volumen de prueba para la configuración de mpv.
        const TEST_VOLUME: f64 = 60.0;
        /// Minutos de retroceso configurados para la prueba.
        const TEST_REWIND_MIN: u32 = 2;

        let opts = MpvOptions {
            exe: PathBuf::from("mpv.exe"),
            wid: Some(TEST_WID),
            volume: TEST_VOLUME,
            muted: false,
            hwdec: true,
            rewind_minutes: Some(TEST_REWIND_MIN),
            disk_cache: true,
            input_conf: PathBuf::from("input.conf"),
            log_file: None,
            no_media_controls: false,
        };
        let off = build_args_with_video(&opts, r"\\.\pipe\off", false);
        assert!(
            off.contains(&"--vid=no".to_string()),
            "arrancar sin vídeo debe incluir --vid=no"
        );
        let on = build_args_with_video(&opts, r"\\.\pipe\on", true);
        assert!(
            !on.contains(&"--vid=no".to_string()),
            "arrancar con vídeo activo no debe incluir --vid=no"
        );
    }

    #[test]
    fn input_conf_includes_close_win_quit() {
        assert!(
            INPUT_CONF.lines().any(|l| l.trim() == "CLOSE_WIN quit"),
            "INPUT_CONF debe incluir CLOSE_WIN quit para cerrar limpio al destruir --wid"
        );
    }

    #[tokio::test]
    async fn connect_reports_stopped_when_tile_closes_voluntarily() {
        /// Límite holgado para confirmar salida inmediata al soltar el reproductor.
        const FAST_LIMIT: Duration = Duration::from_millis(250);

        let err = tokio::time::timeout(
            FAST_LIMIT,
            connect_with(
                IPC_CONNECT_ATTEMPTS,
                IPC_CONNECT_RETRY_DELAY,
                || -> Result<(), &'static str> { Err("tubería aún no creada") },
                || ChildExit::Stopped,
            ),
        )
        .await
        .expect("debe detenerse al instante si el reproductor se cerró")
        .expect_err("debe devolver ConnectError::Stopped");
        assert_eq!(err, ConnectError::Stopped);
    }

    #[tokio::test]
    async fn set_disk_cache_confirms_enable_and_disable_properties_via_ipc() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client, server) = tokio::io::duplex(2048);
        let (reader, writer) = tokio::io::split(client);
        let (tx, rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let handle = MpvHandle {
            tx,
            pending: Arc::clone(&pending),
            next_id: Arc::new(AtomicU64::new(1)),
        };
        let ipc_task = tokio::spawn(drive_ipc(
            reader,
            writer,
            rx,
            Arc::clone(&pending),
            Arc::new(|_| {}),
        ));

        let server_task = tokio::spawn(async move {
            let (s_read, mut s_write) = tokio::io::split(server);
            let mut lines = BufReader::new(s_read).lines();
            let mut commands = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let msg: Value = serde_json::from_str(&line).expect("json válido");
                let id = msg["request_id"].as_u64().expect("request_id");
                commands.push(msg["command"].clone());
                let reply = json!({"request_id": id, "error": "success", "data": null});
                s_write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("escribir respuesta");
                if commands.len() == 6 {
                    break;
                }
            }
            commands
        });

        handle
            .set_disk_cache_with_timeout(
                cache_config_for_role(true, Some(5)),
                Duration::from_secs(1),
            )
            .await
            .expect("debe confirmar los set_property al activar");
        handle
            .set_disk_cache_with_timeout(
                cache_config_for_role(false, Some(5)),
                Duration::from_secs(1),
            )
            .await
            .expect("debe confirmar los set_property al desactivar");

        let commands = server_task.await.expect("tarea servidor");
        assert_eq!(
            commands,
            vec![
                json!(["set_property", "demuxer-max-back-bytes", "320MiB"]),
                json!(["set_property", "cache-on-disk", "yes"]),
                json!(["set_property", "demuxer-donate-buffer", "yes"]),
                json!(["set_property", "cache-on-disk", "no"]),
                json!(["set_property", "demuxer-max-back-bytes", "16MiB"]),
                json!(["set_property", "demuxer-donate-buffer", "yes"]),
            ]
        );
        drop(handle);
        let _ = ipc_task.await;
    }

    #[tokio::test]
    async fn set_disk_cache_returns_error_on_mpv_rejection_or_timeout() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        // 1. Timeout si mpv no responde.
        let (tx, _rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let timeout_handle = MpvHandle {
            tx,
            pending: Arc::clone(&pending),
            next_id: Arc::new(AtomicU64::new(1)),
        };
        let err = timeout_handle
            .set_disk_cache_with_timeout(
                cache_config_for_role(true, Some(5)),
                Duration::from_millis(20),
            )
            .await
            .expect_err("sin respuesta debe agotar espera");
        assert!(format!("{err:#}").contains("no respondió"), "{err:#}");
        assert!(pending.lock().expect("lock").is_empty());

        // 2. Error devuelto por mpv en `cache-on-disk` al activar y en `demuxer-max-back-bytes` al desactivar.
        let (client, server) = tokio::io::duplex(2048);
        let (reader, writer) = tokio::io::split(client);
        let (tx, rx) = mpsc::unbounded_channel();
        let pending2: Pending = Arc::default();
        let err_handle = MpvHandle {
            tx,
            pending: Arc::clone(&pending2),
            next_id: Arc::new(AtomicU64::new(1)),
        };
        let ipc_task = tokio::spawn(drive_ipc(
            reader,
            writer,
            rx,
            Arc::clone(&pending2),
            Arc::new(|_| {}),
        ));
        let server_task = tokio::spawn(async move {
            let (s_read, mut s_write) = tokio::io::split(server);
            let mut lines = BufReader::new(s_read).lines();
            for step in 0..4 {
                let line = lines.next_line().await.expect("leer").expect("línea");
                let msg: Value = serde_json::from_str(&line).expect("json");
                let id = msg["request_id"].as_u64().expect("request_id");
                let error = if step == 0 || step == 2 {
                    "success"
                } else {
                    "property unavailable"
                };
                let reply = json!({"request_id": id, "error": error});
                s_write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("escribir");
            }
        });
        let err = err_handle
            .set_disk_cache_with_timeout(
                cache_config_for_role(true, Some(5)),
                Duration::from_secs(1),
            )
            .await
            .expect_err("debe propagar el rechazo de mpv al activar");
        let full = format!("{err:#}");
        assert!(
            full.contains("cache-on-disk") && full.contains("property unavailable"),
            "{full}"
        );
        let err_off = err_handle
            .set_disk_cache_with_timeout(
                cache_config_for_role(false, Some(5)),
                Duration::from_secs(1),
            )
            .await
            .expect_err("debe propagar el rechazo de mpv al desactivar");
        let full_off = format!("{err_off:#}");
        assert!(
            full_off.contains("demuxer-max-back-bytes")
                && full_off.contains("property unavailable"),
            "{full_off}"
        );
        let _ = server_task.await;
        drop(err_handle);
        let _ = ipc_task.await;
    }
}
