//! Notificaciones nativas de Windows con el nombre y el icono de Purpura.
//!
//! Se muestran de una en una desde un único hilo: Windows rechaza a veces dos a la vez
//! (`SQLITE_CONSTRAINT_UNIQUE`), por ejemplo cuando dos canales empiezan en el mismo sondeo.
//! Al pulsar una, se avisa a la app con su acción («live:canal») mientras esté abierta.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use tauri_winrt_notification::{Duration as ToastDuration, IconCrop, Toast};

/// Pausa entre dos avisos seguidos y antes del reintento.
const GAP: Duration = Duration::from_millis(400);
const ACTION_LIVE: &str = "live:";
const ACTION_SETTINGS: &str = "settings";

pub struct Note {
    pub title: String,
    pub body: String,
    /// Qué hacer al pulsarla (ver [`Action`]).
    pub action: Option<String>,
    /// Imagen redonda a la izquierda (el avatar del canal), si está en disco.
    pub image: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenLive(String),
    OpenSettings,
}

impl Action {
    pub fn encode(&self) -> String {
        match self {
            Action::OpenLive(login) => format!("{ACTION_LIVE}{login}"),
            Action::OpenSettings => ACTION_SETTINGS.to_string(),
        }
    }

    pub fn parse(text: &str) -> Option<Action> {
        if text == ACTION_SETTINGS {
            return Some(Action::OpenSettings);
        }
        let login = text.strip_prefix(ACTION_LIVE)?;
        let valid =
            !login.is_empty() && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        valid.then(|| Action::OpenLive(login.to_ascii_lowercase()))
    }
}

type ClickHandler = Box<dyn Fn(Action) + Send + Sync>;

static APP_ID: OnceLock<String> = OnceLock::new();
static ON_CLICK: OnceLock<ClickHandler> = OnceLock::new();
static QUEUE: OnceLock<Sender<Note>> = OnceLock::new();

/// Registra la identidad de la app (nombre e icono) y qué hacer al pulsar un aviso.
/// Si el registro falla, los avisos siguen saliendo, aunque a nombre de PowerShell.
pub fn init(on_click: impl Fn(Action) + Send + Sync + 'static) {
    let icon = crate::paths::data_dir().join("purpura.png");
    let registered =
        crate::icon::write_png(&icon).and_then(|()| crate::desktop::register_app_identity(&icon));
    let id = match registered {
        Ok(()) => crate::desktop::APP_ID.to_string(),
        Err(e) => {
            log::warn!("no se pudo registrar la app para los avisos: {e:#}");
            Toast::POWERSHELL_APP_ID.to_string()
        }
    };
    let _ = APP_ID.set(id);
    let _ = ON_CLICK.set(Box::new(on_click));
}

/// Aviso sencillo, sin acción.
pub fn toast(title: String, body: String) {
    show(Note {
        title,
        body,
        action: None,
        image: None,
    });
}

pub fn show(note: Note) {
    let queue = QUEUE.get_or_init(spawn_worker);
    if queue.send(note).is_err() {
        log::warn!("el hilo de avisos no está disponible");
    }
}

fn spawn_worker() -> Sender<Note> {
    let (tx, rx) = mpsc::channel::<Note>();
    let spawned = std::thread::Builder::new()
        .name("avisos".into())
        .spawn(move || {
            for note in rx {
                deliver(&note);
                std::thread::sleep(GAP);
            }
        });
    if let Err(e) = spawned {
        log::warn!("no se pudo crear el hilo de avisos: {e}");
    }
    tx
}

fn deliver(note: &Note) {
    for attempt in 0..2 {
        match build(note).show() {
            Ok(()) => return,
            Err(e) if attempt == 0 => {
                log::info!("aviso rechazado, se reintenta: {e}");
                std::thread::sleep(GAP);
            }
            Err(e) => log::warn!("no se pudo mostrar la notificación: {e}"),
        }
    }
}

fn build(note: &Note) -> Toast {
    let id = APP_ID
        .get()
        .map_or(Toast::POWERSHELL_APP_ID, String::as_str);
    let mut toast = Toast::new(id)
        .title(&note.title)
        .text1(&note.body)
        .duration(ToastDuration::Short);
    if let Some(png) = note.image.as_deref().and_then(toast_image) {
        toast = toast.icon(&png, IconCrop::Circular, "");
    }
    if let Some(action) = note.action.clone() {
        toast = toast.on_activated(move |_| {
            if let (Some(handler), Some(action)) = (ON_CLICK.get(), Action::parse(&action)) {
                handler(action);
            }
            Ok(())
        });
    }
    toast
}

/// Lado de la imagen de un aviso.
const IMAGE_PX: u32 = 96;

/// Copia en PNG pequeño de una imagen de la caché (que puede ser JPEG, WebP…): Windows sólo
/// muestra en los avisos formatos que reconoce por la extensión.
fn toast_image(cached: &std::path::Path) -> Option<PathBuf> {
    let bytes = std::fs::read(cached).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let png = cached.with_extension("aviso.png");
    img.thumbnail(IMAGE_PX, IMAGE_PX)
        .save_with_format(&png, image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_round_trip_and_reject_garbage() {
        let a = Action::OpenLive("ibai".into());
        assert_eq!(Action::parse(&a.encode()), Some(a));
        assert_eq!(
            Action::parse(&Action::OpenSettings.encode()),
            Some(Action::OpenSettings)
        );
        assert_eq!(
            Action::parse("live:ReventXz"),
            Some(Action::OpenLive("reventxz".into()))
        );
        for bad in ["", "live:", "live:../x", "open:ibai", "live:a b"] {
            assert_eq!(Action::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn toast_image_converts_any_cached_format_to_png() {
        let dir = std::env::temp_dir().join(format!("purpura-aviso-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // La caché guarda los bytes tal cual con extensión «.img».
        let cached = dir.join("abc.img");
        let img = image::RgbImage::from_pixel(300, 300, image::Rgb([200, 30, 30]));
        img.save_with_format(&cached, image::ImageFormat::Jpeg)
            .unwrap();
        let png = toast_image(&cached).expect("png");
        assert_eq!(png.extension().unwrap(), "png");
        let back = image::open(&png).unwrap();
        assert_eq!((back.width(), back.height()), (IMAGE_PX, IMAGE_PX));
        assert_eq!(toast_image(&dir.join("no-existe.img")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
