//! Inicio de sesión con Twitch mediante el "Device Code Flow" oficial.
//!
//! No hace falta ningún secreto: el usuario registra una aplicación pública en
//! dev.twitch.tv y pega aquí su Client ID. Los tokens se guardan cifrados con DPAPI.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

/// Permisos básicos para usar la app (seguidos y chat).
pub const BASE_SCOPES: &[&str] = &["user:read:follows", "chat:read", "chat:edit"];
/// Permisos opcionales de moderación (solo se piden si el usuario activa las herramientas de moderación).
pub const MOD_SCOPES: &[&str] = &[
    "moderator:manage:banned_users",
    "moderator:manage:chat_messages",
    "moderator:manage:chat_settings",
    "moderator:manage:warnings",
    "moderator:manage:shield_mode",
    "moderator:read:followers",
];

/// Permisos solicitados separados por espacio según si la moderación está activada.
pub fn scopes_for(moderation: bool) -> String {
    if moderation {
        let mut all = Vec::with_capacity(BASE_SCOPES.len() + MOD_SCOPES.len());
        all.extend_from_slice(BASE_SCOPES);
        all.extend_from_slice(MOD_SCOPES);
        all.join(" ")
    } else {
        BASE_SCOPES.join(" ")
    }
}

/// Indica si la sesión concede al menos un permiso de moderación.
pub fn has_any_mod_scope(scopes: &[String]) -> bool {
    MOD_SCOPES
        .iter()
        .any(|req| scopes.iter().any(|have| have == req))
}

/// Indica si la sesión concede todos los permisos de moderación que usa la app.
pub fn has_all_mod_scopes(scopes: &[String]) -> bool {
    MOD_SCOPES
        .iter()
        .all(|req| scopes.iter().any(|have| have == req))
}

const ID_BASE: &str = "https://id.twitch.tv/oauth2";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub login: String,
    pub user_id: String,
    pub scopes: Vec<String>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("client_id", &"<redacted>")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("login", &self.login)
            .field("user_id", &self.user_id)
            .field("scopes", &self.scopes)
            .finish()
    }
}

#[derive(Clone)]
enum Persist {
    Default,
    #[cfg(test)]
    Memory,
    #[cfg(test)]
    Path(PathBuf),
}

/// Sesión compartida entre la interfaz y las tareas de red. `version` cambia cada vez que
/// el token cambia (inicio de sesión, renovación o cierre), para que el chat se reconecte.
#[derive(Clone)]
pub struct SessionStore {
    inner: Arc<RwLock<Option<Session>>>,
    version: Arc<AtomicU64>,
    disk_lock: Arc<Mutex<u64>>,
    persist: Persist,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self {
            inner: Arc::new(RwLock::new(None)),
            version: Arc::new(AtomicU64::new(0)),
            disk_lock: Arc::new(Mutex::new(0)),
            persist: Persist::Default,
        }
    }
}

impl SessionStore {
    #[cfg(test)]
    pub(crate) fn in_memory(session: Option<Session>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(session)),
            version: Arc::new(AtomicU64::new(0)),
            disk_lock: Arc::new(Mutex::new(0)),
            persist: Persist::Memory,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_path(path: PathBuf, session: Option<Session>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(session)),
            version: Arc::new(AtomicU64::new(0)),
            disk_lock: Arc::new(Mutex::new(0)),
            persist: Persist::Path(path),
        }
    }

    pub fn get(&self) -> Option<Session> {
        self.inner.read().ok().and_then(|g| g.clone())
    }

    /// Devuelve la sesión actual junto con su número de versión de forma coherente.
    pub fn snapshot(&self) -> (Option<Session>, u64) {
        let guard = self.inner.read().ok();
        let session = guard.as_ref().and_then(|g| (*g).clone());
        let version = self.version.load(Ordering::SeqCst);
        (session, version)
    }

    /// Actualiza la sesión en memoria y en disco solo si ha cambiado respecto a la actual.
    pub fn set(&self, session: Option<Session>) {
        if !self.replace_in_memory(session) {
            return;
        }
        self.sync_disk();
    }

    /// Actualiza la sesión en memoria y en disco solo si la versión actual coincide con `expected`.
    /// Devuelve `false` sin cambiar nada si otra operación modificó la sesión entre medias.
    pub fn set_if_version(&self, expected: u64, session: Option<Session>) -> bool {
        {
            let Ok(mut guard) = self.inner.write() else {
                return false;
            };
            if self.version.load(Ordering::SeqCst) != expected {
                return false;
            }
            if *guard == session {
                return true;
            }
            *guard = session;
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        self.sync_disk();
        true
    }

    /// Borra `session.bin` en disco solo si la versión sigue siendo `expected` y no hay sesión
    /// cargada en memoria.
    pub fn delete_disk_if_version(&self, expected: u64) -> bool {
        let Ok(mut last_synced) = self.disk_lock.lock() else {
            return false;
        };
        let (latest, latest_ver) = self.snapshot();
        if latest_ver != expected || latest.is_some() {
            return false;
        }
        self.write_disk(None);
        *last_synced = latest_ver;
        true
    }

    /// Carga en memoria una sesión ya persistida en disco sin reescribir `session.bin`.
    pub fn set_loaded(&self, session: Session) {
        self.replace_in_memory(Some(session));
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    fn replace_in_memory(&self, session: Option<Session>) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        if *guard == session {
            return false;
        }
        *guard = session;
        self.version.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// Sincroniza en disco la última versión en memoria respetando siempre el orden
    /// `disk_lock -> inner.read()` para evitar bloqueos mutuos y escrituras fuera de orden.
    fn sync_disk(&self) {
        let Ok(mut last_synced) = self.disk_lock.lock() else {
            return;
        };
        let (latest, latest_ver) = self.snapshot();
        if latest_ver == *last_synced {
            return;
        }
        self.write_disk(latest.as_ref());
        *last_synced = latest_ver;
    }

    fn write_disk(&self, session: Option<&Session>) {
        match &self.persist {
            Persist::Default => match session {
                Some(s) => {
                    if let Err(err) = save_session(s) {
                        log::warn!("no se pudo guardar la sesión: {err:#}");
                    }
                }
                None => delete_session(),
            },
            #[cfg(test)]
            Persist::Memory => {}
            #[cfg(test)]
            Persist::Path(path) => match session {
                Some(s) => {
                    if let Err(err) = save_session_to(path, s) {
                        log::warn!("no se pudo guardar la sesión: {err:#}");
                    }
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            },
        }
    }
}

#[derive(Clone, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for DeviceCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCode")
            .field("device_code", &"<redacted>")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Clasificación de un error OAuth contra `id.twitch.tv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthErrorKind {
    /// Rechazo OAuth confirmado (HTTP 400 o 401): la sesión o el token ya no sirven.
    Invalid,
    /// Fallo temporal o de red (timeout, sin conexión, 429, 5xx…): no se puede confirmar
    /// que la sesión haya caducado.
    Unchecked,
}

/// Clasifica un fallo al consultar `id.twitch.tv`: `Some(status)` si hubo respuesta HTTP
/// no exitosa, o `None` en fallos de red/timeout antes de recibir código HTTP.
pub fn classify_oauth_status(status: Option<reqwest::StatusCode>) -> AuthErrorKind {
    match status {
        Some(reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED) => {
            AuthErrorKind::Invalid
        }
        _ => AuthErrorKind::Unchecked,
    }
}

/// Error devuelto por `validate` y `refresh` que conserva si fue rechazo OAuth confirmado.
#[derive(Debug)]
pub struct AuthError {
    pub kind: AuthErrorKind,
    pub message: String,
}

impl AuthError {
    pub fn new(kind: AuthErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn is_invalid(&self) -> bool {
        self.kind == AuthErrorKind::Invalid
    }

    fn from_status(status: reqwest::StatusCode, message: String) -> Self {
        Self::new(classify_oauth_status(Some(status)), message)
    }

    fn unchecked(message: impl Into<String>) -> Self {
        Self::new(classify_oauth_status(None), message)
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AuthError {}

/// Resultado de comprobar la sesión guardada al arrancar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// La sesión sirve (validada o renovada). `changed` indica si difiere de la guardada.
    Valid { session: Session, changed: bool },
    /// Twitch rechazó la sesión de forma confirmada (400/401 o 401 sin refresh token).
    Invalid(String),
    /// No se pudo comprobar (red, timeout, 429 o 5xx): se conserva la sesión guardada.
    Unchecked { session: Session, reason: String },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Validation {
    pub login: String,
    pub user_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct TwitchError {
    #[serde(default)]
    message: String,
}

async fn error_message(resp: reqwest::Response) -> String {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<TwitchError>(&text)
        .map(|e| e.message)
        .unwrap_or(text);
    format!("HTTP {status}: {msg}")
}

/// Limpia un Client ID incluido en tiempo de compilación y comprueba su formato.
pub fn resolve_bundled_client_id(raw: Option<&str>) -> Option<String> {
    raw.and_then(|id| clean_client_id(id).ok())
}

/// Client ID incluido en la compilación (`PURPURA_CLIENT_ID`), si existe y es válido.
pub fn bundled_client_id() -> Option<String> {
    resolve_bundled_client_id(option_env!("PURPURA_CLIENT_ID"))
}

/// Limpia un Client ID pegado (espacios, comillas, saltos de línea alrededor) y comprueba
/// su forma: los de Twitch son unas 30 letras y números.
pub fn clean_client_id(raw: &str) -> Result<String, &'static str> {
    let id = raw.trim_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'');
    if id.is_empty() {
        return Err("Pega primero tu Client ID.");
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) || !(20..=40).contains(&id.len()) {
        return Err(
            "Eso no parece un Client ID: son unas 30 letras y números, sin espacios. \
             Cópialo otra vez desde dev.twitch.tv/console (el «Client ID», no el «Client Secret»).",
        );
    }
    Ok(id.to_string())
}

/// Paso 1: pide un código que el usuario introducirá en twitch.tv/activate.
pub async fn start_device_flow(
    http: &reqwest::Client,
    client_id: &str,
    scopes: &str,
) -> anyhow::Result<DeviceCode> {
    anyhow::ensure!(!client_id.trim().is_empty(), "falta el Client ID");
    let resp = http
        .post(format!("{ID_BASE}/device"))
        .form(&[("client_id", client_id.trim()), ("scopes", scopes)])
        .send()
        .await
        .context("no se pudo contactar con id.twitch.tv")?;
    if !resp.status().is_success() {
        bail!(
            "Twitch rechazó la solicitud ({})",
            error_message(resp).await
        );
    }
    resp.json().await.context("respuesta de /device inválida")
}

/// Paso 2: espera a que el usuario autorice. Devuelve los tokens.
pub async fn poll_device(
    http: &reqwest::Client,
    client_id: &str,
    scopes: &str,
    code: &DeviceCode,
) -> anyhow::Result<TokenResponse> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(code.expires_in.max(30));
    let mut interval = Duration::from_secs(code.interval.clamp(1, 30));
    loop {
        tokio::time::sleep(interval).await;
        if tokio::time::Instant::now() > deadline {
            bail!("el código caducó; vuelve a intentarlo");
        }
        let resp = http
            .post(format!("{ID_BASE}/token"))
            .form(&[
                ("client_id", client_id.trim()),
                ("scopes", scopes),
                ("device_code", code.device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(err) => {
                log::warn!("error de red esperando la autorización: {err}");
                continue;
            }
        };
        if resp.status().is_success() {
            return resp.json().await.context("respuesta de /token inválida");
        }
        let msg = error_message(resp).await;
        if msg.contains("authorization_pending") {
            continue;
        }
        if msg.contains("slow_down") {
            interval += Duration::from_secs(5);
            continue;
        }
        bail!("autorización rechazada ({msg})");
    }
}

/// Renueva el token de acceso (clientes públicos: sin secreto).
pub async fn refresh(
    http: &reqwest::Client,
    client_id: &str,
    refresh_token: &str,
) -> Result<TokenResponse, AuthError> {
    let resp = http
        .post(format!("{ID_BASE}/token"))
        .form(&[
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|err| AuthError::unchecked(format!("no se pudo renovar el token: {err}")))?;
    let status = resp.status();
    if !status.is_success() {
        let msg = error_message(resp).await;
        return Err(AuthError::from_status(
            status,
            format!("no se pudo renovar la sesión ({msg})"),
        ));
    }
    resp.json()
        .await
        .map_err(|err| AuthError::unchecked(format!("respuesta de renovación inválida: {err}")))
}

/// Valida un token. Distingue rechazo OAuth (400/401) de fallos temporales/de red.
pub async fn validate(http: &reqwest::Client, token: &str) -> Result<Validation, AuthError> {
    let resp = http
        .get(format!("{ID_BASE}/validate"))
        .header("Authorization", format!("OAuth {token}"))
        .send()
        .await
        .map_err(|err| AuthError::unchecked(format!("no se pudo validar el token: {err}")))?;
    let status = resp.status();
    if !status.is_success() {
        let msg = error_message(resp).await;
        return Err(AuthError::from_status(
            status,
            format!("validación fallida ({msg})"),
        ));
    }
    resp.json()
        .await
        .map_err(|err| AuthError::unchecked(format!("respuesta de validación inválida: {err}")))
}

pub async fn revoke(http: &reqwest::Client, client_id: &str, token: &str) {
    let _ = http
        .post(format!("{ID_BASE}/revoke"))
        .form(&[("client_id", client_id), ("token", token)])
        .send()
        .await;
}

/// Convierte la respuesta de tokens en una sesión completa (con login e id de usuario).
pub async fn session_from_tokens(
    http: &reqwest::Client,
    client_id: &str,
    tokens: TokenResponse,
) -> anyhow::Result<Session> {
    let info = validate(http, &tokens.access_token).await?;
    Ok(Session {
        client_id: client_id.trim().to_string(),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        login: info.login,
        user_id: info.user_id,
        scopes: info.scopes,
    })
}

/// Comprueba la sesión guardada al arrancar y la renueva si hace falta.
pub async fn restore(http: &reqwest::Client, stored: Session) -> RestoreOutcome {
    match validate(http, &stored.access_token).await {
        Ok(info) => {
            let updated = Session {
                login: info.login,
                user_id: info.user_id,
                scopes: info.scopes,
                ..stored.clone()
            };
            let changed = updated != stored;
            RestoreOutcome::Valid {
                session: updated,
                changed,
            }
        }
        Err(err) if !err.is_invalid() => RestoreOutcome::Unchecked {
            session: stored,
            reason: err.to_string(),
        },
        Err(err) => {
            let Some(refresh_token) = stored.refresh_token.as_deref() else {
                return RestoreOutcome::Invalid(err.to_string());
            };
            match refresh(http, &stored.client_id, refresh_token).await {
                Ok(tokens) => match validate(http, &tokens.access_token).await {
                    Ok(info) => {
                        let refreshed = Session {
                            client_id: stored.client_id.clone(),
                            access_token: tokens.access_token,
                            refresh_token: tokens.refresh_token.or(stored.refresh_token.clone()),
                            login: info.login,
                            user_id: info.user_id,
                            scopes: info.scopes,
                        };
                        let changed = refreshed != stored;
                        RestoreOutcome::Valid {
                            session: refreshed,
                            changed,
                        }
                    }
                    Err(val_err) if val_err.is_invalid() => {
                        RestoreOutcome::Invalid(val_err.to_string())
                    }
                    Err(val_err) => {
                        log::warn!(
                            "token renovado al arrancar, pero falló /validate ({val_err}); se conserva el nuevo token"
                        );
                        let refreshed = Session {
                            access_token: tokens.access_token,
                            refresh_token: tokens.refresh_token.or(stored.refresh_token.clone()),
                            ..stored.clone()
                        };
                        let changed = refreshed != stored;
                        RestoreOutcome::Valid {
                            session: refreshed,
                            changed,
                        }
                    }
                },
                Err(ref_err) if ref_err.is_invalid() => {
                    RestoreOutcome::Invalid(ref_err.to_string())
                }
                Err(ref_err) => RestoreOutcome::Unchecked {
                    session: stored,
                    reason: ref_err.to_string(),
                },
            }
        }
    }
}

fn session_path() -> PathBuf {
    crate::paths::data_dir().join("session.bin")
}

fn save_session_to(path: &Path, session: &Session) -> anyhow::Result<()> {
    let mut json = serde_json::to_vec(session)?;
    let enc = crate::secure::protect(&json);
    crate::secure::wipe(&mut json);
    let enc = enc?;
    let tmp = path.with_extension("bin.tmp");
    std::fs::write(&tmp, enc).with_context(|| format!("escribir {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("reemplazar {}", path.display()))?;
    Ok(())
}

fn load_session_from(path: &Path) -> Option<Session> {
    let enc = std::fs::read(path).ok()?;
    let mut plain = crate::secure::unprotect(&enc)
        .map_err(|err| log::warn!("sesión guardada ilegible: {err:#}"))
        .ok()?;
    let session = serde_json::from_slice(&plain).ok();
    crate::secure::wipe(&mut plain);
    session
}

pub fn save_session(session: &Session) -> anyhow::Result<()> {
    save_session_to(&session_path(), session)
}

pub fn load_session() -> Option<Session> {
    load_session_from(&session_path())
}

pub fn delete_session() {
    let _ = std::fs::remove_file(session_path());
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use reqwest::StatusCode;

    use super::*;

    fn sample_session(access: &str, refresh: Option<&str>) -> Session {
        Session {
            client_id: "abcdefghijklmnopqrstuvwxyz0123".into(),
            access_token: access.into(),
            refresh_token: refresh.map(str::to_string),
            login: "tester".into(),
            user_id: "42".into(),
            scopes: vec!["chat:read".into()],
        }
    }

    fn temp_session_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "purpura-test-{label}-{}-{nanos}.bin",
            std::process::id()
        ))
    }

    #[test]
    fn accepts_pasted_client_id_with_noise() {
        let id = "abcdefghijklmnopqrstuvwxyz0123";
        assert_eq!(clean_client_id(id), Ok(id.to_string()));
        assert_eq!(clean_client_id(&format!("  {id}\r\n")), Ok(id.to_string()));
        assert_eq!(clean_client_id(&format!("\"{id}\"")), Ok(id.to_string()));
    }

    #[test]
    fn rejects_empty_and_malformed_client_ids() {
        assert_eq!(clean_client_id("   "), Err("Pega primero tu Client ID."));
        assert!(clean_client_id("Client ID: abcdefghijklmnopqrstuvwxyz0123").is_err());
        assert!(clean_client_id("abc").is_err());
        assert!(clean_client_id("https://dev.twitch.tv/console/apps").is_err());
    }

    #[test]
    fn resolve_bundled_client_id_validates_and_cleans() {
        let id = "abcdefghijklmnopqrstuvwxyz0123";
        assert_eq!(resolve_bundled_client_id(None), None);
        assert_eq!(resolve_bundled_client_id(Some("")), None);
        assert_eq!(resolve_bundled_client_id(Some("   ")), None);
        assert_eq!(resolve_bundled_client_id(Some("abc")), None);
        assert_eq!(
            resolve_bundled_client_id(Some("invalid!client_id_1234567890")),
            None
        );
        assert_eq!(resolve_bundled_client_id(Some(id)), Some(id.to_string()));
        assert_eq!(
            resolve_bundled_client_id(Some(&format!("  \"{id}\"\r\n "))),
            Some(id.to_string())
        );
    }

    #[test]
    fn classify_oauth_status_distinguishes_invalid_and_unchecked() {
        assert_eq!(
            classify_oauth_status(Some(StatusCode::BAD_REQUEST)),
            AuthErrorKind::Invalid
        );
        assert_eq!(
            classify_oauth_status(Some(StatusCode::UNAUTHORIZED)),
            AuthErrorKind::Invalid
        );

        // Error de red / timeout (sin código HTTP), limitación de tasa y errores 5xx.
        assert_eq!(classify_oauth_status(None), AuthErrorKind::Unchecked);
        assert_eq!(
            classify_oauth_status(Some(StatusCode::TOO_MANY_REQUESTS)),
            AuthErrorKind::Unchecked
        );
        assert_eq!(
            classify_oauth_status(Some(StatusCode::INTERNAL_SERVER_ERROR)),
            AuthErrorKind::Unchecked
        );
        assert_eq!(
            classify_oauth_status(Some(StatusCode::BAD_GATEWAY)),
            AuthErrorKind::Unchecked
        );
        assert_eq!(
            classify_oauth_status(Some(StatusCode::SERVICE_UNAVAILABLE)),
            AuthErrorKind::Unchecked
        );
    }

    #[test]
    fn debug_redacts_tokens() {
        let session = sample_session("secret-access-token-123", Some("secret-refresh-token-456"));
        let session_dbg = format!("{session:?}");
        assert!(!session_dbg.contains(&session.client_id));
        assert!(!session_dbg.contains("secret-access-token-123"));
        assert!(!session_dbg.contains("secret-refresh-token-456"));
        assert!(session_dbg.contains("<redacted>"));

        let tokens = TokenResponse {
            access_token: "tok-access-xyz".into(),
            refresh_token: Some("tok-refresh-abc".into()),
        };
        let tokens_dbg = format!("{tokens:?}");
        assert!(!tokens_dbg.contains("tok-access-xyz"));
        assert!(!tokens_dbg.contains("tok-refresh-abc"));
        assert!(tokens_dbg.contains("<redacted>"));

        let device = DeviceCode {
            device_code: "secret-device-code-789".into(),
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://www.twitch.tv/activate".into(),
            expires_in: 1800,
            interval: 5,
        };
        let device_dbg = format!("{device:?}");
        assert!(!device_dbg.contains("secret-device-code-789"));
        assert!(device_dbg.contains("<redacted>"));
        assert!(device_dbg.contains("ABCD-EFGH"));
    }

    #[test]
    fn save_and_load_session_atomic_roundtrip() {
        let path = temp_session_path("atomic");
        let tmp = path.with_extension("bin.tmp");
        let session = sample_session("access-atomic", Some("refresh-atomic"));

        save_session_to(&path, &session).expect("guardar sesión en temporal");
        assert!(path.exists());
        assert!(
            !tmp.exists(),
            "el temporal debe renombrarse, no quedar suelto"
        );

        let loaded = load_session_from(&path).expect("cargar sesión");
        assert_eq!(loaded, session);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn session_store_skips_redundant_writes_and_set_loaded_does_not_write() {
        let path = temp_session_path("store");
        let s1 = sample_session("tok-1", Some("ref-1"));
        let s2 = sample_session("tok-2", Some("ref-2"));
        let store = SessionStore::with_path(path.clone(), None);

        // `set_loaded` actualiza memoria y versión sin escribir a disco.
        store.set_loaded(s1.clone());
        assert_eq!(store.version(), 1);
        assert_eq!(store.get().as_ref(), Some(&s1));
        assert!(!path.exists());

        // `set` con la misma sesión no incrementa versión ni escribe en disco.
        store.set(Some(s1.clone()));
        assert_eq!(store.version(), 1);
        assert!(!path.exists());

        // `set` con una sesión distinta sí escribe y sube la versión.
        store.set(Some(s2.clone()));
        assert_eq!(store.version(), 2);
        assert!(path.exists());

        // Repetir `set` con `s2` no sube versión.
        store.set(Some(s2));
        assert_eq!(store.version(), 2);

        // `set(None)` borra el archivo y sube la versión; repetir `set(None)` no hace nada.
        store.set(None);
        assert_eq!(store.version(), 3);
        assert!(!path.exists());
        store.set(None);
        assert_eq!(store.version(), 3);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("bin.tmp"));
    }

    #[test]
    fn set_if_version_updates_only_on_matching_version_and_skips_noop_disk_write() {
        let path = temp_session_path("set-if-version");
        let s1 = sample_session("tok-1", Some("ref-1"));
        let s2 = sample_session("tok-2", Some("ref-2"));
        let s3 = sample_session("tok-3", Some("ref-3"));
        let store = SessionStore::with_path(path.clone(), None);

        // Con versión correcta aplica el cambio, sube versión y escribe en disco.
        assert!(store.set_if_version(0, Some(s1.clone())));
        assert_eq!(store.version(), 1);
        assert_eq!(store.get().as_ref(), Some(&s1));
        assert_eq!(load_session_from(&path).as_ref(), Some(&s1));

        // Con versión vieja devuelve false y no cambia memoria, disco ni versión.
        assert!(!store.set_if_version(0, Some(s2.clone())));
        assert_eq!(store.version(), 1);
        assert_eq!(store.get().as_ref(), Some(&s1));
        assert_eq!(load_session_from(&path).as_ref(), Some(&s1));

        // Con versión correcta y el mismo valor devuelve true sin subir versión ni reescribir disco.
        let _ = std::fs::remove_file(&path);
        assert!(store.set_if_version(1, Some(s1.clone())));
        assert_eq!(store.version(), 1);
        assert_eq!(store.get().as_ref(), Some(&s1));
        assert!(
            !path.exists(),
            "un valor idéntico no debe volver a escribir en disco"
        );

        // Un cambio posterior con versión correcta sí escribe en disco.
        assert!(store.set_if_version(1, Some(s3.clone())));
        assert_eq!(store.version(), 2);
        assert_eq!(load_session_from(&path).as_ref(), Some(&s3));

        // Un set_if_version(None) con versión vieja no borra la sesión actual ni su archivo.
        assert!(!store.set_if_version(1, None));
        assert_eq!(store.version(), 2);
        assert_eq!(store.get().as_ref(), Some(&s3));
        assert_eq!(load_session_from(&path).as_ref(), Some(&s3));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("bin.tmp"));
    }

    #[test]
    fn late_sync_disk_after_logout_does_not_revive_session_file() {
        let path = temp_session_path("disk-order");
        let s1 = sample_session("tok-1", Some("ref-1"));
        let s2 = sample_session("tok-2", Some("ref-2"));
        let store = SessionStore::with_path(path.clone(), None);

        // Sesión inicial persistida en disco.
        store.set(Some(s1));
        assert!(path.exists());

        // Simula una actualización en memoria cuya escritura a disco se retrasa hasta
        // después de un `set(None)` (cierre de sesión).
        assert!(store.replace_in_memory(Some(s2)));
        store.set(None);
        assert!(!path.exists());

        // La sincronización tardía del cambio anterior no debe hacer reaparecer `session.bin`.
        store.sync_disk();
        assert!(store.get().is_none());
        assert!(
            !path.exists(),
            "una sincronización retrasada no debe recrear session.bin tras cerrar sesión"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("bin.tmp"));
    }

    #[test]
    fn blocked_disk_write_from_older_set_flushes_newer_logout_state() {
        let path = temp_session_path("disk-lock-race");
        let s1 = sample_session("tok-1", Some("ref-1"));
        let s2 = sample_session("tok-2", Some("ref-2"));
        let store = SessionStore::with_path(path.clone(), None);
        store.set(Some(s1));
        assert!(path.exists());

        // Retenemos `disk_lock` para bloquear deterministamente el `sync_disk` de otro hilo.
        let disk_guard = store.disk_lock.lock().expect("disk_lock");
        let store_bg = store.clone();
        let s2_bg = s2.clone();
        let handle = std::thread::spawn(move || {
            store_bg.set(Some(s2_bg));
        });

        // Esperamos a que el hilo actualice memoria y suelte el RwLock antes de bloquearse en disco.
        while store.version() < 2 {
            std::thread::yield_now();
        }
        assert_eq!(store.get().as_ref(), Some(&s2));

        // Mientras el hilo sigue esperando `disk_lock`, el usuario cierra sesión en memoria.
        assert!(store.replace_in_memory(None));
        drop(disk_guard);

        handle.join().expect("hilo de escritura");
        // Finaliza la sincronización del cierre; debe ser idempotente y sin archivo en disco.
        store.sync_disk();
        assert!(store.get().is_none());
        assert!(
            !path.exists(),
            "el hilo antiguo al liberar disk_lock debe sincronizar el estado final None"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("bin.tmp"));
    }

    #[test]
    fn delete_disk_if_version_respects_current_version_and_memory() {
        let path = temp_session_path("delete-if-version");
        let old = sample_session("tok-old", None);
        let manual = sample_session("tok-manual", Some("ref-manual"));
        save_session_to(&path, &old).expect("escribir sesión previa");

        // Caso 1: versión y memoria vacía coinciden -> borra el archivo en disco.
        let store_empty = SessionStore::with_path(path.clone(), None);
        assert!(store_empty.delete_disk_if_version(0));
        assert!(!path.exists());

        // Caso 2: el usuario ya inició sesión -> versión distinta, NO debe borrar `session.bin`.
        let store_manual = SessionStore::with_path(path.clone(), None);
        store_manual.set(Some(manual.clone()));
        assert!(path.exists());
        assert!(!store_manual.delete_disk_if_version(0));
        assert_eq!(load_session_from(&path).as_ref(), Some(&manual));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("bin.tmp"));
    }

    #[test]
    fn scopes_for_false_requests_only_base_scopes_without_moderation() {
        let scopes = scopes_for(false);
        let parts: Vec<&str> = scopes.split_whitespace().collect();
        assert_eq!(parts, BASE_SCOPES);
        assert_eq!(parts.len(), 3);
        assert!(
            parts.iter().all(|s| !s.starts_with("moderator:")),
            "sin moderación no debe pedirse ningún scope moderator:*: {scopes}"
        );
    }

    #[test]
    fn scopes_for_true_requests_all_base_and_moderation_scopes() {
        let scopes = scopes_for(true);
        let parts: Vec<&str> = scopes.split_whitespace().collect();
        assert_eq!(parts.len(), 9);
        for req in BASE_SCOPES.iter().chain(MOD_SCOPES.iter()) {
            assert!(parts.contains(req), "falta el permiso {req} en {scopes}");
        }
    }

    #[test]
    fn mod_scope_helpers_detect_none_partial_and_full_sets() {
        let base_only: Vec<String> = BASE_SCOPES.iter().map(|s| (*s).to_string()).collect();
        assert!(!has_any_mod_scope(&base_only));
        assert!(!has_all_mod_scopes(&base_only));

        let mut partial = base_only.clone();
        partial.push(MOD_SCOPES[0].to_string());
        assert!(has_any_mod_scope(&partial));
        assert!(!has_all_mod_scopes(&partial));

        let mut full = base_only;
        full.extend(MOD_SCOPES.iter().map(|s| (*s).to_string()));
        assert!(has_any_mod_scope(&full));
        assert!(has_all_mod_scopes(&full));
    }
}
