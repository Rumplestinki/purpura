//! Registro mínimo a archivo (`%LOCALAPPDATA%\Purpura\logs\purpura.log`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Tamaño máximo del archivo de registro antes de rotarlo a `.old` (5 MiB): basta para
/// varias sesiones completas de diagnóstico sin crecer sin límite en disco.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
/// Líneas omitidas entre reintentos de reabrir el log cuando `file` quedó en `None` (100 líneas):
/// permite recuperarse de bloqueos temporales sin martillear `open` en cada mensaje.
const LOG_REOPEN_RETRY_LINES: u64 = 100;

/// Indica si el archivo de registro debe rotarse tras alcanzar `written` bytes.
fn should_rotate(written: u64, limit: u64) -> bool {
    written > limit
}

fn rename_log(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

fn open_log_file(path: &Path) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(path).ok()
}

struct LogSink {
    path: PathBuf,
    file: Option<File>,
    written: u64,
    max_bytes: u64,
    /// Líneas recibidas desde que `file` quedó en `None`, para espaciar reintentos de reapertura.
    missed_lines: u64,
}

impl LogSink {
    fn open(path: PathBuf, max_bytes: u64) -> Self {
        if let Ok(meta) = std::fs::metadata(&path)
            && should_rotate(meta.len(), max_bytes)
        {
            let _ = std::fs::rename(&path, path.with_extension("log.old"));
        }
        let file = open_log_file(&path);
        let written = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self {
            path,
            file,
            written,
            max_bytes,
            missed_lines: 0,
        }
    }

    fn write_line(&mut self, bytes: &[u8]) {
        self.write_line_with(bytes, rename_log, open_log_file);
    }

    fn write_line_with(
        &mut self,
        bytes: &[u8],
        rename_fn: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
        open_fn: impl Fn(&Path) -> Option<File>,
    ) {
        if self.file.is_none() {
            self.missed_lines = self.missed_lines.saturating_add(1);
            if self.missed_lines < LOG_REOPEN_RETRY_LINES {
                return;
            }
            self.missed_lines = 0;
            self.file = open_fn(&self.path);
            if self.file.is_some() {
                self.written = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            }
        }
        if let Some(file) = self.file.as_mut()
            && file.write_all(bytes).is_ok()
        {
            self.written = self.written.saturating_add(bytes.len() as u64);
            if should_rotate(self.written, self.max_bytes) {
                self.rotate_with(rename_fn, open_fn);
            }
        }
    }

    fn rotate_with(
        &mut self,
        rename_fn: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
        open_fn: impl Fn(&Path) -> Option<File>,
    ) {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
        let _ = rename_fn(&self.path, &self.path.with_extension("log.old"));
        // Reiniciamos `written` incluso si falla `rename` para esperar otros `max_bytes`
        // en vez de repetir cierre, renombrado y reapertura en la línea siguiente.
        self.written = 0;
        self.file = open_fn(&self.path);
        self.missed_lines = 0;
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
    }
}

struct FileLogger {
    sink: Mutex<LogSink>,
    echo: bool,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Las dependencias sólo registran avisos y errores; nuestro crate, todo desde Info.
        metadata.level() <= Level::Warn
            || (metadata.target().starts_with("purpura") && metadata.level() <= Level::Info)
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} [{}] {}: {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            record.level(),
            record.target(),
            record.args()
        );
        if self.echo {
            eprint!("{line}");
        }
        if let Ok(mut sink) = self.sink.lock() {
            sink.write_line(line.as_bytes());
        }
    }

    fn flush(&self) {
        if let Ok(mut sink) = self.sink.lock() {
            sink.flush();
        }
    }
}

/// Inicializa el registro. Rota el archivo si supera `MAX_LOG_BYTES`.
pub fn init(echo_to_stderr: bool) {
    let path = crate::paths::logs_dir().join("purpura.log");
    let logger = FileLogger {
        sink: Mutex::new(LogSink::open(path, MAX_LOG_BYTES)),
        echo: echo_to_stderr,
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "purpura-log-test-{tag}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("crear carpeta temporal de registro");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn should_rotate_triggers_only_above_limit() {
        assert!(!should_rotate(0, MAX_LOG_BYTES));
        assert!(!should_rotate(MAX_LOG_BYTES - 1, MAX_LOG_BYTES));
        assert!(!should_rotate(MAX_LOG_BYTES, MAX_LOG_BYTES));
        assert!(should_rotate(MAX_LOG_BYTES + 1, MAX_LOG_BYTES));
    }

    #[test]
    fn hot_rotation_moves_oversized_log_to_old_and_starts_fresh() {
        /// Límite pequeño para provocar rotación en caliente en una carpeta temporal.
        const TEST_LIMIT: u64 = 32;

        let tmp = TempDir::new("rotate");
        let path = tmp.0.join("purpura.log");
        let old = path.with_extension("log.old");
        let mut sink = LogSink::open(path.clone(), TEST_LIMIT);

        sink.write_line(b"primera linea dentro del limite\n");
        assert!(!old.exists(), "aún no debería rotar en el límite exacto");

        sink.write_line(b"segunda linea que supera el limite\n");
        assert!(old.exists(), "al superar el límite debe rotar a .old");
        assert_eq!(sink.written, 0, "tras rotar el contador debe reiniciarse");

        sink.write_line(b"despues de rotar\n");
        sink.flush();

        let old_text = std::fs::read_to_string(&old).expect("leer archivo .old");
        let new_text = std::fs::read_to_string(&path).expect("leer archivo nuevo");
        assert!(old_text.contains("segunda linea"));
        assert_eq!(new_text, "despues de rotar\n");
    }

    #[test]
    fn failed_rotation_keeps_writing_without_panicking() {
        /// Límite pequeño para forzar el intento de rotación.
        const TEST_LIMIT: u64 = 10;

        let tmp = TempDir::new("fail");
        let path = tmp.0.join("purpura.log");
        // Creamos un directorio en el destino `.old` para que `rename` falle en Windows.
        std::fs::create_dir_all(path.with_extension("log.old"))
            .expect("crear obstáculo .old para fallar el renombrado");

        let mut sink = LogSink::open(path.clone(), TEST_LIMIT);
        sink.write_line(b"linea larga que dispara rotacion\n");
        sink.write_line(b"seguimos escribiendo\n");
        sink.flush();

        let text = std::fs::read_to_string(&path).expect("leer archivo tras fallo de rotación");
        assert!(text.contains("seguimos escribiendo"));
    }

    #[test]
    fn failed_rotation_does_not_retry_rename_on_next_line() {
        /// Límite pequeño para provocar un intento de rotación en la primera línea.
        const TEST_LIMIT: u64 = 10;
        /// Sólo debe intentar el renombrado una vez al cruzar el límite.
        const EXPECTED_RENAMES: u64 = 1;

        let tmp = TempDir::new("no-hammer");
        let path = tmp.0.join("purpura.log");
        let mut sink = LogSink::open(path, TEST_LIMIT);
        let rename_calls = AtomicU64::new(0);
        let fail_rename = |_from: &Path, _to: &Path| {
            rename_calls.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "bloqueado en prueba",
            ))
        };

        sink.write_line_with(
            b"linea larga que supera el limite\n",
            fail_rename,
            open_log_file,
        );
        sink.write_line_with(b"corta\n", fail_rename, open_log_file);

        assert_eq!(
            rename_calls.load(Ordering::SeqCst),
            EXPECTED_RENAMES,
            "tras fallar rename no debe volver a intentarlo en la línea siguiente"
        );
    }

    #[test]
    fn missing_file_retries_reopen_after_backoff_and_recovers() {
        /// Límite amplio para que esta prueba no dispare rotación.
        const LARGE_LIMIT: u64 = 4096;

        let tmp = TempDir::new("reopen");
        let path = tmp.0.join("purpura.log");
        let mut sink = LogSink::open(path.clone(), LARGE_LIMIT);
        sink.file = None;

        let open_calls = AtomicU64::new(0);
        let counting_open = |p: &Path| {
            open_calls.fetch_add(1, Ordering::SeqCst);
            open_log_file(p)
        };

        for _ in 1..LOG_REOPEN_RETRY_LINES {
            sink.write_line_with(b"omitida\n", rename_log, counting_open);
        }
        assert_eq!(
            open_calls.load(Ordering::SeqCst),
            0,
            "no debe martillear open antes de alcanzar LOG_REOPEN_RETRY_LINES"
        );

        sink.write_line_with(b"recuperada\n", rename_log, counting_open);
        sink.flush();

        assert_eq!(
            open_calls.load(Ordering::SeqCst),
            1,
            "al alcanzar LOG_REOPEN_RETRY_LINES debe reintentar abrir el archivo"
        );
        let text = std::fs::read_to_string(&path).expect("leer archivo recuperado");
        assert!(text.contains("recuperada"));
    }
}
