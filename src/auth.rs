//! Inicio de sesión con Twitch mediante el "Device Code Flow" oficial.
//!
//! No hace falta ningún secreto: el usuario registra una aplicación pública en
//! dev.twitch.tv y pega aquí su Client ID. Los tokens se guardan cifrados con DPAPI.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

/// Permisos solicitados. Sólo lo necesario para la app.
pub const SCOPES: &str = "user:read:follows chat:read chat:edit \
moderator:manage:banned_users moderator:manage:chat_messages \
moderator:manage:chat_settings moderator:manage:warnings moderator:manage:shield_mode moderator:read:followers";
/// Permisos añadidos después (modos del chat, advertencias, escudo, seguidores en la tarjeta): una sesión antigua no
/// los tiene hasta volver a entrar, y todo lo demás funciona igual.
pub const LATER_SCOPES: &[&str] = &[
    "moderator:manage:chat_settings",
    "moderator:manage:warnings",
    "moderator:manage:shield_mode",
    "moderator:read:followers",
];

const ID_BASE: &str = "https://id.twitch.tv/oauth2";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub login: String,
    pub user_id: String,
    pub scopes: Vec<String>,
}

/// Sesión compartida entre la interfaz y las tareas de red. `version` cambia cada vez que
/// el token cambia (inicio de sesión, renovación o cierre), para que el chat se reconecte.
#[derive(Clone, Default)]
pub struct SessionStore {
    inner: Arc<RwLock<Option<Session>>>,
    version: Arc<AtomicU64>,
}

impl SessionStore {
    pub fn get(&self) -> Option<Session> {
        self.inner.read().ok().and_then(|g| g.clone())
    }

    pub fn set(&self, session: Option<Session>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = session.clone();
        }
        self.version.fetch_add(1, Ordering::SeqCst);
        match session {
            Some(s) => {
                if let Err(err) = save_session(&s) {
                    log::warn!("no se pudo guardar la sesión: {err:#}");
                }
            }
            None => delete_session(),
        }
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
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
) -> anyhow::Result<DeviceCode> {
    anyhow::ensure!(!client_id.trim().is_empty(), "falta el Client ID");
    let resp = http
        .post(format!("{ID_BASE}/device"))
        .form(&[("client_id", client_id.trim()), ("scopes", SCOPES)])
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
                ("scopes", SCOPES),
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
) -> anyhow::Result<TokenResponse> {
    let resp = http
        .post(format!("{ID_BASE}/token"))
        .form(&[
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .context("no se pudo renovar el token")?;
    if !resp.status().is_success() {
        bail!(
            "no se pudo renovar la sesión ({})",
            error_message(resp).await
        );
    }
    resp.json()
        .await
        .context("respuesta de renovación inválida")
}

/// Valida un token. `Ok(None)` significa que el token ya no es válido.
pub async fn validate(http: &reqwest::Client, token: &str) -> anyhow::Result<Option<Validation>> {
    let resp = http
        .get(format!("{ID_BASE}/validate"))
        .header("Authorization", format!("OAuth {token}"))
        .send()
        .await
        .context("no se pudo validar el token")?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if !resp.status().is_success() {
        bail!("validación fallida ({})", error_message(resp).await);
    }
    Ok(Some(
        resp.json()
            .await
            .context("respuesta de validación inválida")?,
    ))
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
    let info = validate(http, &tokens.access_token)
        .await?
        .context("Twitch devolvió un token que no es válido")?;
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
pub async fn restore(http: &reqwest::Client, stored: Session) -> anyhow::Result<Option<Session>> {
    if let Some(info) = validate(http, &stored.access_token).await? {
        return Ok(Some(Session {
            login: info.login,
            user_id: info.user_id,
            scopes: info.scopes,
            ..stored
        }));
    }
    let Some(refresh_token) = stored.refresh_token.as_deref() else {
        return Ok(None);
    };
    match refresh(http, &stored.client_id, refresh_token).await {
        Ok(tokens) => Ok(Some(
            session_from_tokens(http, &stored.client_id, tokens).await?,
        )),
        Err(err) => {
            log::warn!("no se pudo renovar la sesión guardada: {err:#}");
            Ok(None)
        }
    }
}

fn session_path() -> std::path::PathBuf {
    crate::paths::data_dir().join("session.bin")
}

pub fn save_session(session: &Session) -> anyhow::Result<()> {
    let json = serde_json::to_vec(session)?;
    let enc = crate::secure::protect(&json)?;
    std::fs::write(session_path(), enc).context("escribir session.bin")
}

pub fn load_session() -> Option<Session> {
    let enc = std::fs::read(session_path()).ok()?;
    let plain = crate::secure::unprotect(&enc)
        .map_err(|err| log::warn!("sesión guardada ilegible: {err:#}"))
        .ok()?;
    serde_json::from_slice(&plain).ok()
}

pub fn delete_session() {
    let _ = std::fs::remove_file(session_path());
}

#[cfg(test)]
mod tests {
    use super::clean_client_id;

    #[test]
    fn accepts_pasted_client_id_with_noise() {
        let id = "gp762nuuoqcoxypju8c569th9wz7q5";
        assert_eq!(clean_client_id(id), Ok(id.to_string()));
        assert_eq!(clean_client_id(&format!("  {id}\r\n")), Ok(id.to_string()));
        assert_eq!(clean_client_id(&format!("\"{id}\"")), Ok(id.to_string()));
    }

    #[test]
    fn rejects_empty_and_malformed_client_ids() {
        assert_eq!(clean_client_id("   "), Err("Pega primero tu Client ID."));
        assert!(clean_client_id("Client ID: gp762nuuoqcoxypju8c569th9wz7q5").is_err());
        assert!(clean_client_id("abc").is_err());
        assert!(clean_client_id("https://dev.twitch.tv/console/apps").is_err());
    }
}
