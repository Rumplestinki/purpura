//! Registro mínimo a archivo (`%LOCALAPPDATA%\Purpura\logs\purpura.log`).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Tamaño máximo del archivo de registro antes de rotarlo a `.old` (5 MiB).
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Indica si el archivo de registro debe rotarse tras alcanzar `written` bytes.
fn should_rotate(written: u64, limit: u64) -> bool {
    written > limit
}

fn open_log_file(path: &Path) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(path).ok()
}

struct LogSink {
    path: PathBuf,
    file: Option<File>,
    written: u64,
    max_bytes: u64,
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
        }
    }

    fn write_line(&mut self, bytes: &[u8]) {
        if let Some(file) = self.file.as_mut()
            && file.write_all(bytes).is_ok()
        {
            self.written = self.written.saturating_add(bytes.len() as u64);
            if should_rotate(self.written, self.max_bytes) {
                self.rotate();
            }
        }
    }

    fn rotate(&mut self) {
        if let Some(mut file) = self.file.take() {
            let _ = file.flush();
        }
        let rotated = std::fs::rename(&self.path, self.path.with_extension("log.old")).is_ok();
        self.file = open_log_file(&self.path);
        if rotated {
            self.written = 0;
        }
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
}
