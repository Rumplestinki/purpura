//! Configuración persistente en `%APPDATA%\Purpura\config.json`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::alerts::AlertRule;
use crate::history::VodEntry;
use crate::reminders::Reminder;

/// Bots habituales que se pueden ocultar del chat.
pub const DEFAULT_BOTS: &[&str] = &[
    "nightbot",
    "streamelements",
    "moobot",
    "fossabot",
    "streamlabs",
    "sery_bot",
    "wizebot",
    "botisimo",
    "soundalerts",
    "pokemoncommunitygame",
    "kofistreambot",
    "commanderroot",
];

/// Límites del ancho del mini reproductor flotante.
pub const MINI_MIN_W: f32 = 220.0;
pub const MINI_MAX_W: f32 = 960.0;
/// Tope de volúmenes guardados por canal en `config.json` (mismo límite que `vod_positions`).
pub const MAX_CHANNEL_VOLUMES: usize = 200;
/// Tope de canales favoritos guardados en `config.json`.
pub const MAX_FAVORITE_CHANNELS: usize = 50;
/// Ayuda de los controles que necesitan el retroceso del directo cuando está apagado.
pub const REWIND_OFF_HINT: &str = "Activa el retroceso en Ajustes";

/// Idiomas permitidos para filtrar directos en Explorar y categorías: `(código ISO, nombre)`.
pub const EXPLORE_LANGUAGES: &[(&str, &str)] = &[
    ("es", "Español"),
    ("en", "English"),
    ("pt", "Português"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("ru", "Русский"),
];

/// Nombre legible del idioma seleccionado en Explorar (`"Todos"` si no hay filtro o es desconocido).
pub fn explore_language_label(code: Option<&str>) -> &'static str {
    code.and_then(|c| {
        EXPLORE_LANGUAGES
            .iter()
            .find(|(k, _)| *k == c)
            .map(|(_, label)| *label)
    })
    .unwrap_or("Todos")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Client ID de una aplicación registrada por el usuario en dev.twitch.tv (tipo público).
    pub client_id: String,
    /// Usar un Client ID propio en lugar del incluido en la compilación.
    #[serde(default)]
    pub use_custom_client_id: bool,
    /// Activar herramientas y permisos de moderación (`None` = sin decidir aún, hereda de la sesión).
    #[serde(default)]
    pub moderation_tools: Option<bool>,
    /// Rutas a los ejecutables. Vacío = detección automática.
    pub streamlink_path: String,
    pub mpv_path: String,

    // --- Reproducción ---
    pub preferred_quality: String,
    pub secondary_quality: String,
    /// Mosaico con el principal grande arriba y los demás en una fila debajo.
    pub mosaic_featured: bool,
    pub low_latency: bool,
    /// Códecs aceptados por Streamlink. "h264" es el más compatible; añadir h265/av1 ahorra datos.
    pub codecs: String,
    /// Retroceso del directo: volver atrás, ir a los momentos y guardar clips, con caché en
    /// disco. Apagado por defecto, también en configuraciones guardadas antes de existir.
    #[serde(default)]
    pub rewind_enabled: bool,
    /// Minutos de directo que se pueden retroceder con el retroceso encendido.
    pub rewind_minutes: u32,
    pub hwdec: bool,
    /// Mosaico ligero: los directos secundarios van por HLS directo a mpv (sin un proceso de
    /// Streamlink por directo). Ahorra ~50 MB por directo a cambio de algo más de retraso.
    pub light_mosaic: bool,
    /// Al minimizar la ventana, desactivar la decodificación de vídeo (sigue el audio).
    pub audio_only_when_minimized: bool,
    pub volume: f64,
    pub channel_volumes: HashMap<String, f64>,
    pub vod_positions: HashMap<String, f64>,
    pub clip_seconds: u32,
    pub clips_dir: String,

    // --- Chat ---
    pub chat_font_size: f32,
    pub show_timestamps: bool,
    pub show_badges: bool,
    pub animated_emotes: bool,
    pub hide_bots: bool,
    pub bot_names: Vec<String>,
    pub highlight_words: Vec<String>,
    pub hidden_words: Vec<String>,
    /// Pestaña «Momentos» del chat. Apagada por defecto, también en configuraciones guardadas
    /// antes de existir; apagada, el detector no hace nada.
    #[serde(default)]
    pub moments_tab: bool,
    /// Con la pestaña encendida, detectar los picos de actividad.
    pub moments_enabled: bool,
    pub moments_sensitivity: f32,

    // --- Avisos ---
    pub notifications: bool,
    pub notify_all_live: bool,
    pub muted_channels: Vec<String>,
    pub alert_rules: Vec<AlertRule>,

    // --- Interfaz ---
    pub recent_channels: Vec<String>,
    /// Canales favoritos fijados arriba en la barra lateral y en Siguiendo (minúsculas).
    #[serde(default)]
    pub favorite_channels: Vec<String>,
    pub sidebar_width: f32,
    pub chat_width: f32,
    /// El usuario ocultó el chat con su botón.
    pub chat_hidden: bool,
    /// Barra lateral reducida a avatares por elección del usuario.
    pub sidebar_collapsed: bool,
    /// Modo cine: sólo vídeo, controles y chat.
    pub theater: bool,
    /// Ancho del mini reproductor flotante (puntos).
    pub mini_width: f32,
    /// Esquina superior izquierda del mini reproductor; `None` = abajo a la derecha.
    pub mini_pos: Option<[f32; 2]>,
    /// Cargar los mensajes recientes al abrir un chat (servicio de terceros).
    pub chat_history: bool,
    /// Emotes usados hace poco desde el selector (el más reciente primero).
    pub recent_emotes: Vec<String>,
    /// Sección «Acerca de» del canal desplegada bajo el vídeo.
    pub about_open: bool,
    /// Al cerrar la ventana, seguir en la bandeja del sistema avisando de directos.
    pub close_to_tray: bool,
    /// Ya se explicó una vez que la app sigue en la bandeja.
    pub tray_hint_shown: bool,
    /// Teclas multimedia y panel de medios de Windows.
    pub media_keys: bool,
    /// Con batería, limitar la calidad a 720p (opcional: desactivado salvo que se elija).
    pub battery_saver: bool,
    /// Directos programados de los que avisar al empezar.
    pub reminders: Vec<Reminder>,
    /// Color de acento de la interfaz (clave de `style::ACCENTS`).
    pub accent: String,
    /// Fondo negro puro (pantallas OLED).
    pub oled: bool,
    /// Animaciones suaves en transiciones e indicadores de carga.
    #[serde(default = "default_true")]
    pub animations: bool,
    /// Mientras se ve un directo, la barra lateral se reduce a avatares (más sitio al vídeo).
    pub rail_when_watching: bool,
    /// Usuarios cuyos mensajes no se muestran (minúsculas).
    pub ignored_users: Vec<String>,
    /// Densidad del chat: 0 compacta, 1 normal, 2 cómoda.
    pub chat_density: u8,
    /// En el mosaico, un solo chat con los mensajes de todos los directos.
    pub mosaic_chat_combined: bool,
    /// Vídeos empezados (fila «Continuar viendo»).
    pub vod_history: Vec<VodEntry>,
    /// Filtro de idioma en Explorar y categorías (`None` = todos los idiomas).
    #[serde(default)]
    pub explore_language: Option<String>,
    pub ui_scale: f32,
    /// Preferencias y estado persistido de las actualizaciones automáticas.
    #[serde(default)]
    pub updates: UpdatesConfig,
    /// Se eligió «Usar sin instalar» al abrir el exe fuera de la carpeta de instalación: no se
    /// vuelve a ofrecer instalar al arrancar (sigue en Ajustes).
    #[serde(default)]
    pub run_without_install: bool,
}

/// Preferencias y seguimiento de actualizaciones automáticas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    /// Buscar actualizaciones automáticamente al iniciar (una vez cada 24 h).
    #[serde(default = "default_true")]
    pub check_on_startup: bool,
    /// Marca temporal Unix (segundos) de la última comprobación completada con éxito.
    pub last_check_unix: Option<i64>,
    /// Versión omitida por el usuario (formato `X.Y.Z`).
    pub skipped_version: Option<String>,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            check_on_startup: true,
            last_check_unix: None,
            skipped_version: None,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            use_custom_client_id: false,
            moderation_tools: None,
            streamlink_path: String::new(),
            mpv_path: String::new(),
            preferred_quality: "best".into(),
            secondary_quality: "480p".into(),
            mosaic_featured: false,
            low_latency: true,
            codecs: "h264".into(),
            rewind_enabled: false,
            rewind_minutes: 5,
            hwdec: true,
            light_mosaic: true,
            audio_only_when_minimized: true,
            volume: 70.0,
            channel_volumes: HashMap::new(),
            vod_positions: HashMap::new(),
            clip_seconds: 30,
            clips_dir: String::new(),
            chat_font_size: 14.0,
            show_timestamps: false,
            show_badges: true,
            animated_emotes: true,
            hide_bots: false,
            bot_names: DEFAULT_BOTS.iter().map(|s| s.to_string()).collect(),
            highlight_words: Vec::new(),
            hidden_words: Vec::new(),
            moments_tab: false,
            moments_enabled: true,
            moments_sensitivity: 1.0,
            notifications: true,
            notify_all_live: true,
            muted_channels: Vec::new(),
            alert_rules: Vec::new(),
            recent_channels: Vec::new(),
            favorite_channels: Vec::new(),
            sidebar_width: 240.0,
            chat_width: 340.0,
            chat_hidden: false,
            sidebar_collapsed: false,
            theater: false,
            mini_width: 384.0,
            mini_pos: None,
            chat_history: true,
            recent_emotes: Vec::new(),
            about_open: false,
            close_to_tray: true,
            tray_hint_shown: false,
            media_keys: true,
            battery_saver: false,
            reminders: Vec::new(),
            accent: "violeta".into(),
            oled: false,
            animations: true,
            rail_when_watching: true,
            ignored_users: Vec::new(),
            chat_density: 1,
            mosaic_chat_combined: false,
            vod_history: Vec::new(),
            explore_language: None,
            ui_scale: 1.0,
            updates: UpdatesConfig::default(),
            run_without_install: false,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        crate::paths::data_dir().join("config.json")
    }

    /// Carga la configuración; si no existe o está dañada devuelve los valores por defecto.
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &std::path::Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        let parsed = decode_text(&bytes)
            .ok_or_else(|| "no es texto UTF-8 ni UTF-16".to_string())
            .and_then(|text| parse(&text).map_err(|e| e.to_string()));
        match parsed {
            Ok(cfg) => cfg.sanitized(),
            Err(err) => {
                log::warn!("config.json inválido ({err}); se usan valores por defecto");
                let _ = std::fs::rename(path, path.with_extension("json.bad"));
                Self::default()
            }
        }
    }

    /// Escritura atómica: primero a un temporal y luego se renombra.
    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).context("serializar configuración")?;
        std::fs::write(&tmp, text).with_context(|| format!("escribir {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("reemplazar {}", path.display()))?;
        Ok(())
    }

    /// Corrige valores fuera de rango que pudieran venir de una edición manual.
    pub fn sanitized(mut self) -> Self {
        self.volume = self.volume.clamp(0.0, 130.0);
        self.rewind_minutes = self.rewind_minutes.min(60);
        self.clip_seconds = self.clip_seconds.clamp(5, 300);
        self.chat_font_size = self.chat_font_size.clamp(9.0, 28.0);
        self.moments_sensitivity = self.moments_sensitivity.clamp(0.3, 3.0);
        self.sidebar_width = self.sidebar_width.clamp(160.0, 480.0);
        self.chat_width = self.chat_width.clamp(220.0, 700.0);
        self.mini_width = self.mini_width.clamp(MINI_MIN_W, MINI_MAX_W);
        if self
            .mini_pos
            .is_some_and(|p| !p.iter().all(|v| v.is_finite()))
        {
            self.mini_pos = None;
        }
        self.ui_scale = self.ui_scale.clamp(0.7, 2.0);
        let defaults = Self::default();
        self.preferred_quality = self.preferred_quality.trim().to_string();
        if !crate::streamlink::valid_quality(&self.preferred_quality) {
            self.preferred_quality = defaults.preferred_quality;
        }
        self.secondary_quality = self.secondary_quality.trim().to_string();
        if !crate::streamlink::valid_quality(&self.secondary_quality) {
            self.secondary_quality = defaults.secondary_quality;
        }
        self.codecs = self
            .codecs
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(",");
        if !crate::streamlink::valid_codecs(&self.codecs) {
            self.codecs = defaults.codecs;
        }
        self.client_id = self.client_id.trim().to_string();
        self.explore_language = self.explore_language.and_then(|lang| {
            let normalized = lang.trim().to_ascii_lowercase();
            EXPLORE_LANGUAGES
                .iter()
                .any(|(code, _)| *code == normalized)
                .then_some(normalized)
        });
        self.recent_channels.truncate(20);
        self.favorite_channels =
            sanitize_favorite_channels(std::mem::take(&mut self.favorite_channels));
        self.updates.skipped_version = self
            .updates
            .skipped_version
            .take()
            .map(|v| v.trim().trim_start_matches('v').to_string())
            .filter(|v| !v.is_empty());
        cap_channel_volumes(&mut self.channel_volumes, &[]);
        self
    }

    /// Guarda el volumen de un canal acotando el mapa a `MAX_CHANNEL_VOLUMES`,
    /// protegiendo tanto la clave recién guardada como los canales abiertos en pantalla.
    pub fn set_channel_volume(&mut self, login: String, volume: f64, open: &[&str]) {
        self.channel_volumes.insert(login.clone(), volume);
        let mut protected = Vec::with_capacity(open.len() + 1);
        protected.push(login.as_str());
        protected.extend_from_slice(open);
        cap_channel_volumes(&mut self.channel_volumes, &protected);
    }

    /// Minutos de retroceso del directo, o `None` si está apagado.
    pub fn rewind_window(&self) -> Option<u32> {
        self.rewind_enabled.then_some(self.rewind_minutes)
    }

    pub fn clips_dir(&self) -> PathBuf {
        if self.clips_dir.trim().is_empty() {
            crate::paths::default_clips_dir()
        } else {
            PathBuf::from(self.clips_dir.trim())
        }
    }

    pub fn remember_channel(&mut self, login: &str) {
        let login = login.to_lowercase();
        self.recent_channels.retain(|c| c != &login);
        self.recent_channels.insert(0, login);
        self.recent_channels.truncate(20);
    }

    /// Se buscan momentos sólo con la pestaña «Momentos» y la detección encendidas.
    pub fn moments_active(&self) -> bool {
        self.moments_tab && self.moments_enabled
    }

    /// Client ID efectivo para iniciar sesión o validar la API: el propio si está activo o no hay
    /// ninguno incluido; si no, el incluido en la compilación.
    pub fn effective_client_id(&self, bundled: Option<&str>) -> Option<String> {
        if !self.use_custom_client_id
            && let Some(id) = bundled.map(str::trim).filter(|id| !id.is_empty())
        {
            return Some(id.to_string());
        }
        let custom = self.client_id.trim();
        (!custom.is_empty()).then(|| custom.to_string())
    }
}

/// Decide si las herramientas de moderación están activas: respeta la preferencia explícita
/// y, si aún es `None`, hereda el estado de los permisos ya concedidos en la sesión.
pub fn effective_moderation_tools(cfg: Option<bool>, session_scopes: Option<&[String]>) -> bool {
    match cfg {
        Some(v) => v,
        None => session_scopes.is_some_and(crate::auth::has_any_mod_scope),
    }
}

fn default_true() -> bool {
    true
}

fn sanitize_favorite_channels(raw: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut clean = Vec::with_capacity(raw.len().min(MAX_FAVORITE_CHANNELS));
    for ch in raw {
        let norm = ch.trim().to_lowercase();
        if !norm.is_empty() && seen.insert(norm.clone()) {
            clean.push(norm);
            if clean.len() >= MAX_FAVORITE_CHANNELS {
                break;
            }
        }
    }
    clean
}

fn cap_channel_volumes(map: &mut HashMap<String, f64>, protected: &[&str]) {
    while map.len() > MAX_CHANNEL_VOLUMES {
        let Some(victim) = map
            .keys()
            .find(|k| !protected.contains(&k.as_str()))
            .cloned()
        else {
            break;
        };
        map.remove(&victim);
    }
}

/// Lee la configuración. Acepta la marca BOM del principio que añaden algunos editores de
/// Windows (y PowerShell): sin esto, un `config.json` editado a mano se daba por inválido y se
/// perdían todos los ajustes.
/// Texto de un archivo que pudo editarse a mano: UTF-8 (con o sin BOM) o UTF-16 con BOM (lo
/// que escribe `>` en PowerShell 5).
fn decode_text(bytes: &[u8]) -> Option<String> {
    let utf16 = |rest: &[u8], big_endian: bool| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if big_endian {
                    u16::from_be_bytes(pair)
                } else {
                    u16::from_le_bytes(pair)
                }
            })
            .collect();
        String::from_utf16(&units).ok()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

#[derive(Deserialize)]
struct RawClientIdMode {
    #[serde(default)]
    use_custom_client_id: Option<bool>,
}

fn parse(text: &str) -> serde_json::Result<Config> {
    let clean = text.trim_start_matches('\u{feff}');
    let mut cfg: Config = serde_json::from_str(clean)?;
    let raw: RawClientIdMode = serde_json::from_str(clean)?;
    if raw.use_custom_client_id.is_none() && !cfg.client_id.trim().is_empty() {
        cfg.use_custom_client_id = true;
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_with_bom_still_loads() {
        let cfg = parse("\u{feff}{\"secondary_quality\": \"360p\"}").expect("con BOM");
        assert_eq!(cfg.secondary_quality, "360p");
        assert!(parse("no es json").is_err());
    }

    #[test]
    fn config_in_utf16_still_loads() {
        let json = "{\"secondary_quality\": \"720p30\"}";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(json.encode_utf16().flat_map(u16::to_le_bytes));
        let text = decode_text(&bytes).expect("UTF-16");
        assert_eq!(parse(&text).expect("json").secondary_quality, "720p30");
        assert!(decode_text(&[0xC3, 0x28]).is_none());
    }

    #[test]
    fn roundtrip_keeps_values() {
        let cfg = Config {
            client_id: "abc".into(),
            alert_rules: vec![AlertRule {
                enabled: true,
                channel: "x".into(),
                ..Default::default()
            }],
            ..Config::default()
        };
        let text = serde_json::to_string(&cfg).expect("serializa");
        let back: Config = serde_json::from_str(&text).expect("deserializa");
        assert_eq!(back.client_id, "abc");
        assert_eq!(back.alert_rules.len(), 1);
    }

    #[test]
    fn missing_fields_use_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"client_id":"z"}"#).expect("json parcial");
        assert_eq!(cfg.client_id, "z");
        assert_eq!(cfg.preferred_quality, "best");
        assert!(!cfg.bot_names.is_empty());
    }

    #[test]
    fn rewind_is_off_by_default_and_for_saved_configs() {
        let fresh = Config::default();
        assert!(!fresh.rewind_enabled && fresh.rewind_window().is_none());
        // Un `config.json` anterior, con sus minutos elegidos pero sin el campo nuevo.
        let legacy: Config = serde_json::from_str(r#"{"rewind_minutes":12}"#).expect("json");
        assert!(!legacy.rewind_enabled && legacy.rewind_window().is_none());
        assert_eq!(legacy.rewind_minutes, 12, "los minutos se conservan");
        let on: Config =
            serde_json::from_str(r#"{"rewind_enabled":true,"rewind_minutes":12}"#).expect("json");
        assert_eq!(on.rewind_window(), Some(12));
    }

    #[test]
    fn moments_tab_is_off_by_default_and_for_saved_configs() {
        let fresh = Config::default();
        assert!(!fresh.moments_tab && !fresh.moments_active());

        let legacy: Config =
            serde_json::from_str(r#"{"client_id":"legacy","moments_enabled":true}"#)
                .expect("json antiguo");
        assert!(
            !legacy.moments_tab && !legacy.moments_active(),
            "una configuración guardada sin el campo debe cargar con la pestaña apagada"
        );

        let on: Config = serde_json::from_str(r#"{"moments_tab":true}"#).expect("json");
        assert!(on.moments_tab && on.moments_active());
        let no_detection: Config =
            serde_json::from_str(r#"{"moments_tab":true,"moments_enabled":false}"#).expect("json");
        assert!(!no_detection.moments_active());
    }

    #[test]
    fn animations_defaults_to_true_and_loads_from_legacy_json() {
        assert!(Config::default().animations);

        let legacy: Config =
            serde_json::from_str(r#"{"client_id":"legacy","oled":true}"#).expect("json antiguo");
        assert!(
            legacy.animations,
            "una configuración antigua sin el campo animations debe cargar con true"
        );

        let disabled: Config =
            serde_json::from_str(r#"{"animations":false}"#).expect("json desactivado");
        assert!(!disabled.animations);
    }

    #[test]
    fn sanitize_clamps_out_of_range() {
        let cfg = Config {
            volume: 900.0,
            rewind_minutes: 999,
            chat_font_size: 2.0,
            ..Config::default()
        }
        .sanitized();
        assert_eq!(cfg.volume, 130.0);
        assert_eq!(cfg.rewind_minutes, 60);
        assert_eq!(cfg.chat_font_size, 9.0);
    }

    #[test]
    fn remember_channel_dedups_and_orders() {
        let mut cfg = Config::default();
        cfg.remember_channel("A");
        cfg.remember_channel("b");
        cfg.remember_channel("a");
        assert_eq!(cfg.recent_channels, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn sanitize_resets_invalid_streamlink_options_to_defaults() {
        let cfg = Config {
            preferred_quality: "--player=calc".into(),
            secondary_quality: "best,".into(),
            codecs: "H264 --bad".into(),
            ..Config::default()
        }
        .sanitized();
        let def = Config::default();
        assert_eq!(cfg.preferred_quality, def.preferred_quality);
        assert_eq!(cfg.secondary_quality, def.secondary_quality);
        assert_eq!(cfg.codecs, def.codecs);
        assert!(crate::streamlink::valid_quality(&cfg.preferred_quality));
        assert!(crate::streamlink::valid_quality(&cfg.secondary_quality));
        assert!(crate::streamlink::valid_codecs(&cfg.codecs));
    }

    #[test]
    fn sanitize_preserves_valid_streamlink_options_and_is_idempotent() {
        let json = r#"{
            "preferred_quality": "720p60",
            "secondary_quality": "audio_only",
            "codecs": "h264,h265,av1"
        }"#;
        let once = parse(json).expect("config viejo válido").sanitized();
        assert_eq!(once.preferred_quality, "720p60");
        assert_eq!(once.secondary_quality, "audio_only");
        assert_eq!(once.codecs, "h264,h265,av1");

        let twice = once.clone().sanitized();
        assert_eq!(twice.preferred_quality, once.preferred_quality);
        assert_eq!(twice.secondary_quality, once.secondary_quality);
        assert_eq!(twice.codecs, once.codecs);
    }

    #[test]
    fn old_config_with_invalid_values_loads_and_sanitizes() {
        let json = r#"{
            "preferred_quality": "",
            "secondary_quality": "-x",
            "codecs": "h264,"
        }"#;
        let cfg = parse(json)
            .expect("no debe rechazar el archivo")
            .sanitized();
        assert_eq!(cfg.preferred_quality, "best");
        assert_eq!(cfg.secondary_quality, "480p");
        assert_eq!(cfg.codecs, "h264");
    }

    #[test]
    fn sanitize_trims_and_normalizes_valid_streamlink_options() {
        let cfg = Config {
            preferred_quality: " 720p60 ".into(),
            secondary_quality: " 480p ".into(),
            codecs: " H264, h265 ".into(),
            ..Config::default()
        }
        .sanitized();
        assert_eq!(cfg.preferred_quality, "720p60");
        assert_eq!(cfg.secondary_quality, "480p");
        assert_eq!(cfg.codecs, "h264,h265");
    }

    #[test]
    fn channel_volumes_is_capped_on_insert_and_sanitize() {
        /// Entradas extra por encima del límite para comprobar el recorte.
        const EXTRA_ENTRIES: usize = 25;
        /// Volumen de prueba válido dentro del rango permitido.
        const SAMPLE_VOLUME: f64 = 65.0;

        let mut cfg = Config::default();
        for i in 0..(MAX_CHANNEL_VOLUMES + EXTRA_ENTRIES) {
            cfg.set_channel_volume(format!("canal_{i}"), SAMPLE_VOLUME, &[]);
        }
        assert_eq!(
            cfg.channel_volumes.len(),
            MAX_CHANNEL_VOLUMES,
            "set_channel_volume debe respetar el tope"
        );

        let mut raw = Config::default();
        for i in 0..(MAX_CHANNEL_VOLUMES + EXTRA_ENTRIES) {
            raw.channel_volumes
                .insert(format!("guardado_{i}"), SAMPLE_VOLUME);
        }
        let sanitized = raw.sanitized();
        assert_eq!(
            sanitized.channel_volumes.len(),
            MAX_CHANNEL_VOLUMES,
            "sanitized debe recortar channel_volumes al tope"
        );
    }

    #[test]
    fn set_channel_volume_never_evicts_newly_inserted_key() {
        /// Inserciones adicionales con el mapa ya lleno para comprobar que ninguna se pierde.
        const EXTRA_INSERTS: usize = 50;
        /// Volumen inicial de relleno.
        const INITIAL_VOLUME: f64 = 40.0;
        /// Volumen distintivo de la clave recién guardada.
        const FRESH_VOLUME: f64 = 85.0;

        let mut cfg = Config::default();
        for i in 0..MAX_CHANNEL_VOLUMES {
            cfg.set_channel_volume(format!("base_{i}"), INITIAL_VOLUME, &[]);
        }
        for i in 0..EXTRA_INSERTS {
            let key = format!("recien_guardado_{i}");
            cfg.set_channel_volume(key.clone(), FRESH_VOLUME, &[]);
            assert_eq!(
                cfg.channel_volumes.len(),
                MAX_CHANNEL_VOLUMES,
                "el mapa debe seguir acotado al tope"
            );
            assert_eq!(
                cfg.channel_volumes.get(&key).copied(),
                Some(FRESH_VOLUME),
                "la clave recién insertada ({key}) nunca debe expulsarse"
            );
        }
    }

    #[test]
    fn set_channel_volume_keeping_preserves_new_and_open_channels() {
        /// Inserciones adicionales con el mapa lleno para forzar expulsiones repetidas.
        const EXTRA_INSERTS: usize = 50;
        /// Volumen de los canales abiertos protegidos.
        const OPEN_VOLUME: f64 = 55.0;
        /// Volumen de relleno para canales cerrados.
        const FILLER_VOLUME: f64 = 30.0;
        /// Volumen del canal recién ajustado.
        const FRESH_VOLUME: f64 = 90.0;

        let open = ["abierto_1", "abierto_2", "abierto_3"];
        let mut cfg = Config::default();
        for ch in open {
            cfg.channel_volumes.insert(ch.to_string(), OPEN_VOLUME);
        }
        for i in 0..(MAX_CHANNEL_VOLUMES - open.len()) {
            cfg.channel_volumes
                .insert(format!("cerrado_{i}"), FILLER_VOLUME);
        }

        for i in 0..EXTRA_INSERTS {
            let key = format!("nuevo_{i}");
            cfg.set_channel_volume(key.clone(), FRESH_VOLUME, &open);
            assert_eq!(cfg.channel_volumes.len(), MAX_CHANNEL_VOLUMES);
            assert_eq!(
                cfg.channel_volumes.get(&key).copied(),
                Some(FRESH_VOLUME),
                "la clave recién guardada ({key}) debe permanecer"
            );
            for ch in open {
                assert_eq!(
                    cfg.channel_volumes.get(ch).copied(),
                    Some(OPEN_VOLUME),
                    "el canal abierto ({ch}) nunca debe expulsarse"
                );
            }
        }
    }

    #[test]
    fn moderation_tools_migration_and_legacy_json() {
        let base: Vec<String> = crate::auth::BASE_SCOPES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let with_mod: Vec<String> = crate::auth::BASE_SCOPES
            .iter()
            .chain(std::iter::once(&crate::auth::MOD_SCOPES[0]))
            .map(|s| (*s).to_string())
            .collect();

        // Instalación nueva: sin ajuste ni sesión -> false.
        assert!(!effective_moderation_tools(None, None));
        // Sesión existente con moderación: hereda true.
        assert!(effective_moderation_tools(None, Some(&with_mod)));
        // Sesión existente solo con permisos básicos: hereda false.
        assert!(!effective_moderation_tools(None, Some(&base)));
        // Elección explícita del usuario manda sobre los scopes de la sesión.
        assert!(!effective_moderation_tools(Some(false), Some(&with_mod)));
        assert!(effective_moderation_tools(Some(true), None));

        // JSON antiguo sin el campo carga con None.
        let legacy: Config =
            serde_json::from_str(r#"{"client_id":"legacy"}"#).expect("json antiguo");
        assert_eq!(legacy.moderation_tools, None);
        assert_eq!(Config::default().moderation_tools, None);
    }

    #[test]
    fn explore_language_defaults_to_none_and_loads_from_legacy_json() {
        assert_eq!(Config::default().explore_language, None);

        let legacy: Config =
            serde_json::from_str(r#"{"client_id":"legacy"}"#).expect("json antiguo");
        assert_eq!(
            legacy.explore_language, None,
            "una configuración antigua sin explore_language debe cargar con None"
        );
    }

    #[test]
    fn explore_language_roundtrip_keeps_valid_code() {
        let cfg = Config {
            explore_language: Some("es".into()),
            ..Config::default()
        };
        let text = serde_json::to_string(&cfg).expect("serializa");
        let back = serde_json::from_str::<Config>(&text)
            .expect("deserializa")
            .sanitized();
        assert_eq!(back.explore_language.as_deref(), Some("es"));
    }

    #[test]
    fn sanitize_normalizes_valid_explore_language_and_drops_invalid() {
        let normalized = Config {
            explore_language: Some(" ES ".into()),
            ..Config::default()
        }
        .sanitized();
        assert_eq!(normalized.explore_language.as_deref(), Some("es"));

        for invalid in ["xx", "", "   ", "es-ES", "123"] {
            let cfg = Config {
                explore_language: Some(invalid.into()),
                ..Config::default()
            }
            .sanitized();
            assert_eq!(
                cfg.explore_language, None,
                "el código no permitido «{invalid}» debe sanearse a None"
            );
        }
    }

    #[test]
    fn explore_language_label_maps_allowed_codes_and_defaults_to_todos() {
        assert_eq!(explore_language_label(None), "Todos");
        assert_eq!(explore_language_label(Some("es")), "Español");
        assert_eq!(explore_language_label(Some("ja")), "日本語");
        assert_eq!(explore_language_label(Some("desconocido")), "Todos");
    }

    #[test]
    fn favorite_channels_defaults_empty_and_roundtrips() {
        assert!(Config::default().favorite_channels.is_empty());

        let legacy: Config =
            serde_json::from_str(r#"{"client_id":"legacy"}"#).expect("json antiguo");
        assert!(
            legacy.favorite_channels.is_empty(),
            "una configuración sin favorite_channels debe cargar vacía"
        );

        let cfg = Config {
            favorite_channels: vec!["alfa".into(), "beta".into()],
            ..Config::default()
        };
        let text = serde_json::to_string(&cfg).expect("serializa");
        let back: Config = serde_json::from_str(&text).expect("deserializa");
        assert_eq!(
            back.favorite_channels,
            vec!["alfa".to_string(), "beta".to_string()]
        );
    }

    #[test]
    fn sanitize_normalizes_and_dedups_favorite_channels_preserving_order() {
        let cfg = Config {
            favorite_channels: vec![
                "  Ibai ".into(),
                "".into(),
                "   ".into(),
                "AuronPlay".into(),
                "ibai".into(),
                "  AURONPLAY  ".into(),
                "IlloJuan".into(),
            ],
            ..Config::default()
        }
        .sanitized();

        assert_eq!(
            cfg.favorite_channels,
            vec![
                "ibai".to_string(),
                "auronplay".to_string(),
                "illojuan".to_string()
            ]
        );
    }

    #[test]
    fn sanitize_caps_favorite_channels_to_max_after_dedup() {
        let mut raw = vec!["".to_string(), "  ".to_string()];
        // Duplicados al inicio no deben consumir el cupo de 50 canales únicos.
        for _ in 0..10 {
            raw.push("Canal_0".to_string());
        }
        for i in 0..(MAX_FAVORITE_CHANNELS + 15) {
            raw.push(format!("  Canal_{i}  "));
        }

        let cfg = Config {
            favorite_channels: raw,
            ..Config::default()
        }
        .sanitized();

        assert_eq!(cfg.favorite_channels.len(), MAX_FAVORITE_CHANNELS);
        assert_eq!(
            cfg.favorite_channels.first().map(String::as_str),
            Some("canal_0")
        );
        assert_eq!(
            cfg.favorite_channels.last().map(String::as_str),
            Some("canal_49")
        );
    }

    #[test]
    fn updates_config_defaults_and_sanitizes_skipped_version() {
        let legacy: Config =
            serde_json::from_str(r#"{"client_id":"legacy"}"#).expect("json antiguo");
        assert!(legacy.updates.check_on_startup);
        assert_eq!(legacy.updates.last_check_unix, None);
        assert_eq!(legacy.updates.skipped_version, None);

        let cfg = Config {
            updates: UpdatesConfig {
                check_on_startup: false,
                last_check_unix: Some(1_700_000_000),
                skipped_version: Some("  v0.6.0 ".into()),
            },
            ..Config::default()
        }
        .sanitized();
        assert!(!cfg.updates.check_on_startup);
        assert_eq!(cfg.updates.last_check_unix, Some(1_700_000_000));
        assert_eq!(cfg.updates.skipped_version.as_deref(), Some("0.6.0"));

        let empty_skip = Config {
            updates: UpdatesConfig {
                skipped_version: Some("  v ".into()),
                ..UpdatesConfig::default()
            },
            ..Config::default()
        }
        .sanitized();
        assert_eq!(empty_skip.updates.skipped_version, None);
    }

    #[test]
    fn use_custom_client_id_defaults_to_false_and_migrates_only_when_absent() {
        assert!(!Config::default().use_custom_client_id);

        // JSON previo con client_id guardado pero sin use_custom_client_id -> migra a true.
        let legacy_with_id = parse(r#"{"client_id":"customclientidtest0123456789ab"}"#)
            .expect("json previo con client_id")
            .sanitized();
        assert!(
            legacy_with_id.use_custom_client_id,
            "un config.json previo con client_id debe activar el modo propio"
        );
        assert_eq!(legacy_with_id.client_id, "customclientidtest0123456789ab");

        // JSON previo sin client_id (o vacío) y sin el campo -> sigue en false.
        let legacy_empty = parse(r#"{"client_id":"   "}"#)
            .expect("json previo vacío")
            .sanitized();
        assert!(!legacy_empty.use_custom_client_id);

        let legacy_missing = parse(r#"{"oled":true}"#)
            .expect("json sin client_id")
            .sanitized();
        assert!(!legacy_missing.use_custom_client_id);

        // Si el usuario desactiva después el modo propio y se guarda false explícito,
        // al recargar se respeta false aunque siga habiendo un client_id antiguo guardado.
        let explicit_false =
            parse(r#"{"client_id":"customclientidtest0123456789ab","use_custom_client_id":false}"#)
                .expect("json con false explícito")
                .sanitized();
        assert!(!explicit_false.use_custom_client_id);

        // Roundtrip en disco manteniendo false explícito.
        let tmp = crate::test_support::TempDir::new("config-custom-mode");
        let path = tmp.path().join("config.json");
        explicit_false.save_to(&path).expect("guardar config");
        let reloaded = Config::load_from(&path);
        assert!(!reloaded.use_custom_client_id);
        assert_eq!(reloaded.client_id, "customclientidtest0123456789ab");
    }

    #[test]
    fn effective_client_id_respects_mode_and_bundled_availability() {
        let bundled = Some("abcdefghijklmnopqrstuvwxyz0123");

        let bundled_mode = Config {
            client_id: "customclientidtest0123456789ab".into(),
            use_custom_client_id: false,
            ..Config::default()
        };
        assert_eq!(
            bundled_mode.effective_client_id(bundled).as_deref(),
            bundled
        );

        let custom_mode = Config {
            client_id: "customclientidtest0123456789ab".into(),
            use_custom_client_id: true,
            ..Config::default()
        };
        assert_eq!(
            custom_mode.effective_client_id(bundled).as_deref(),
            Some("customclientidtest0123456789ab")
        );

        let custom_empty = Config {
            client_id: String::new(),
            use_custom_client_id: true,
            ..Config::default()
        };
        assert_eq!(custom_empty.effective_client_id(bundled), None);

        // Sin Client ID incluido, siempre usa cfg.client_id si no está vacío.
        assert_eq!(
            bundled_mode.effective_client_id(None).as_deref(),
            Some("customclientidtest0123456789ab")
        );
        assert_eq!(Config::default().effective_client_id(None), None);
    }
}
