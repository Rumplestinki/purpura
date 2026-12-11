//! Cliente de la API oficial Helix de Twitch (https://dev.twitch.tv/docs/api/).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::auth::{self, SessionStore};

const BASE: &str = "https://api.twitch.tv/helix";
/// Tope máximo de canales seguidos que se recuperan de la API de Twitch.
pub const MAX_FOLLOWED_CHANNELS: usize = 1000;

#[derive(Debug, Clone, Deserialize)]
pub struct Stream {
    pub user_id: String,
    pub user_login: String,
    pub user_name: String,
    #[serde(default)]
    pub game_id: String,
    #[serde(default)]
    pub game_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub viewer_count: u64,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub thumbnail_url: String,
    /// Etiquetas del directo («Español», «Speedrun»…); Twitch puede mandarlas a `null`.
    #[serde(default, deserialize_with = "null_as_default")]
    pub tags: Vec<String>,
}

/// Lee `null` como el valor por defecto (Twitch manda `null` en algunas listas vacías).
fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

impl Stream {
    pub fn thumbnail(&self, w: u32, h: u32) -> String {
        self.thumbnail_url
            .replace("{width}", &w.to_string())
            .replace("{height}", &h.to_string())
    }
}

/// Emote de Twitch de un set que la cuenta puede usar (suscripciones, Prime, globales…).
#[derive(Debug, Clone, Deserialize)]
pub struct TwitchEmote {
    pub id: String,
    pub name: String,
    /// «subscriptions», «follower», «bitstier», «globals»…
    #[serde(default)]
    pub emote_type: String,
    /// Canal al que pertenece («0» o vacío para los globales).
    #[serde(default)]
    pub owner_id: String,
}

/// Cuántos sets admite cada petición a /chat/emotes/set.
const EMOTE_SETS_PER_REQUEST: usize = 25;

#[derive(Debug, Clone, Deserialize)]
pub struct User {
    pub id: String,
    pub login: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub profile_image_url: String,
    /// «partner», «affiliate» o vacío.
    #[serde(default)]
    pub broadcaster_type: String,
    /// Fecha de creación de la cuenta (RFC 3339).
    #[serde(default)]
    pub created_at: String,
}

/// Baneo o expulsión vigente de un usuario en un canal.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BanInfo {
    /// Fin de la expulsión (RFC 3339); vacío si el baneo es permanente.
    #[serde(default)]
    pub expires_at: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub moderator_name: String,
}

#[derive(Debug, Deserialize)]
struct Follower {
    followed_at: String,
}

/// Error HTTP de Helix: conserva el código para distinguir, por ejemplo, «no existe» (404).
#[derive(Debug)]
pub struct HttpError {
    pub status: reqwest::StatusCode,
    message: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

/// Indica si el error corresponde a una respuesta HTTP `429 Too Many Requests` de Helix.
pub fn is_rate_limited(err: &anyhow::Error) -> bool {
    err.downcast_ref::<HttpError>()
        .is_some_and(|e| e.status == reqwest::StatusCode::TOO_MANY_REQUESTS)
}

fn is_not_found(err: &anyhow::Error) -> bool {
    err.downcast_ref::<HttpError>()
        .is_some_and(|e| e.status == reqwest::StatusCode::NOT_FOUND)
}

/// Datos editables del canal (sección «Acerca de»).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChannelInfo {
    #[serde(default)]
    pub broadcaster_language: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Avisos de contenido: «ProfanityVulgarity», «Gambling»…
    #[serde(default)]
    pub content_classification_labels: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleCategory {
    #[serde(default)]
    pub name: String,
}

/// Un directo previsto en el horario del canal.
#[derive(Debug, Clone, Deserialize)]
pub struct ScheduleSegment {
    pub start_time: String,
    #[serde(default)]
    pub title: String,
    pub category: Option<ScheduleCategory>,
    /// Si está cancelado, hasta cuándo.
    pub canceled_until: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Vacation {
    pub start_time: String,
    pub end_time: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Schedule {
    #[serde(default)]
    pub segments: Option<Vec<ScheduleSegment>>,
    pub vacation: Option<Vacation>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: Option<T>,
}

#[derive(Deserialize)]
struct FollowersTotal {
    total: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Team {
    #[serde(default)]
    pub team_display_name: String,
}

/// Directos que se piden del horario.
const SCHEDULE_ITEMS: usize = 5;

#[derive(Debug, Clone, Deserialize)]
pub struct Game {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub box_art_url: String,
}

impl Game {
    pub fn box_art(&self, w: u32, h: u32) -> String {
        self.box_art_url
            .replace("{width}", &w.to_string())
            .replace("{height}", &h.to_string())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChannelResult {
    pub id: String,
    pub broadcaster_login: String,
    pub display_name: String,
    #[serde(default)]
    pub game_name: String,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub thumbnail_url: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Video {
    pub id: String,
    pub user_login: String,
    #[serde(default)]
    pub user_name: String,
    pub title: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub thumbnail_url: String,
    #[serde(default)]
    pub view_count: u64,
    #[serde(default)]
    pub duration: String,
}

impl Video {
    pub fn thumbnail(&self, w: u32, h: u32) -> String {
        self.thumbnail_url
            .replace("%{width}", &w.to_string())
            .replace("%{height}", &h.to_string())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Clip {
    pub url: String,
    #[serde(default)]
    pub creator_name: String,
    pub title: String,
    #[serde(default)]
    pub view_count: u64,
    #[serde(default)]
    pub thumbnail_url: String,
    #[serde(default)]
    pub duration: f32,
    /// Fecha del clip (RFC 3339).
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FollowedChannel {
    pub broadcaster_id: String,
    pub broadcaster_login: String,
    pub broadcaster_name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BadgeVersion {
    pub id: String,
    pub image_url_1x: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BadgeSet {
    pub set_id: String,
    pub versions: Vec<BadgeVersion>,
}

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Page<T> {
    /// `/search/categories` manda `null` cuando no hay resultados.
    #[serde(deserialize_with = "null_as_default")]
    data: Vec<T>,
    #[serde(default)]
    pagination: Pagination,
}

#[derive(Debug, Default, Deserialize)]
struct Pagination {
    cursor: Option<String>,
}

/// Una página de una lista y el cursor de la siguiente (`None` si era la última).
#[derive(Debug, Clone)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

impl<T> From<Page<T>> for Paged<T> {
    fn from(page: Page<T>) -> Self {
        let next = page
            .pagination
            .cursor
            .filter(|c| !c.is_empty() && !page.data.is_empty());
        Self {
            items: page.data,
            next,
        }
    }
}

impl<T> Paged<T> {
    /// Lista sin más páginas.
    pub fn last(items: Vec<T>) -> Self {
        Self { items, next: None }
    }
}

/// Elementos por página en las listas que cargan más al bajar (el máximo de Helix).
const PAGE_SIZE: usize = 100;

/// `/search/categories` da la carátula con un tamaño fijo (52×72) en lugar de la plantilla de
/// `/games/top`: se convierte en plantilla para pedirla al mismo tamaño que las demás.
fn with_box_art_template(mut game: Game) -> Game {
    game.box_art_url = game.box_art_url.replace("-52x72.", "-{width}x{height}.");
    game
}

#[derive(Clone)]
pub struct Helix {
    http: reqwest::Client,
    store: SessionStore,
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// Último `Ratelimit-Remaining` recibido de Helix (`-1` si aún no se conoce).
    rate_limit_remaining: Arc<AtomicI64>,
}

impl Helix {
    pub fn new(http: reqwest::Client, store: SessionStore) -> Self {
        Self {
            http,
            store,
            refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            rate_limit_remaining: Arc::new(AtomicI64::new(-1)),
        }
    }

    /// Último valor conocido de la cabecera `Ratelimit-Remaining` devuelto por Helix.
    pub fn rate_limit_remaining(&self) -> Option<u32> {
        let value = self.rate_limit_remaining.load(Ordering::Relaxed);
        u32::try_from(value).ok()
    }

    fn record_rate_limit(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(val) = headers
            .get("ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u32>().ok())
        {
            self.rate_limit_remaining
                .store(i64::from(val), Ordering::Relaxed);
        }
    }

    fn session(&self) -> anyhow::Result<auth::Session> {
        self.store
            .get()
            .ok_or_else(|| anyhow!("inicia sesión para usar esta función"))
    }

    fn session_with_version(&self) -> anyhow::Result<(auth::Session, u64)> {
        let (session, version) = self.store.snapshot();
        let session = session.ok_or_else(|| anyhow!("inicia sesión para usar esta función"))?;
        Ok((session, version))
    }

    /// Envía una petición con el token actual; si Twitch responde 401, renueva el token una
    /// vez y reintenta.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<reqwest::Response> {
        let mut retried = false;
        loop {
            let (session, version) = self.session_with_version()?;
            let mut req = self
                .http
                .request(method.clone(), format!("{BASE}{path}"))
                .header("Client-Id", &session.client_id)
                .bearer_auth(&session.access_token)
                .query(query);
            if let Some(body) = &body {
                req = req.json(body);
            }
            let resp = req.send().await.with_context(|| format!("Helix {path}"))?;
            self.record_rate_limit(resp.headers());
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED && !retried {
                retried = true;
                if self.refresh_session(&session, version).await? {
                    continue;
                }
            }
            if !resp.status().is_success() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let msg = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| {
                        v.get("message")
                            .and_then(|m| m.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or(text);
                return Err(HttpError {
                    status,
                    message: format!("Twitch respondió {status} en {path}: {msg}"),
                }
                .into());
            }
            return Ok(resp);
        }
    }

    async fn refresh_session(
        &self,
        session: &auth::Session,
        seen_version: u64,
    ) -> anyhow::Result<bool> {
        refresh_single_flight(
            &self.store,
            &self.refresh_lock,
            session,
            seen_version,
            |client_id, refresh_token| {
                let http = self.http.clone();
                let client_id = client_id.to_string();
                let refresh_token = refresh_token.to_string();
                let prev = session.clone();
                async move {
                    let tokens = auth::refresh(&http, &client_id, &refresh_token).await?;
                    let new = match auth::validate(&http, &tokens.access_token).await {
                        Ok(info) => auth::Session {
                            client_id,
                            access_token: tokens.access_token,
                            refresh_token: tokens.refresh_token.or(prev.refresh_token),
                            login: info.login,
                            user_id: info.user_id,
                            scopes: info.scopes,
                        },
                        Err(err) if err.is_invalid() => return Err(err),
                        Err(err) => {
                            log::warn!(
                                "token renovado, pero falló /validate ({err}); se conserva el nuevo token"
                            );
                            auth::Session {
                                access_token: tokens.access_token,
                                refresh_token: tokens.refresh_token.or(prev.refresh_token),
                                ..prev
                            }
                        }
                    };
                    Ok(new)
                }
            },
        )
        .await
    }

    async fn get_page<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> anyhow::Result<Page<T>> {
        let resp = self.send(reqwest::Method::GET, path, query, None).await?;
        resp.json()
            .await
            .with_context(|| format!("respuesta inválida de {path}"))
    }

    async fn get_list<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> anyhow::Result<Vec<T>> {
        Ok(self.get_page(path, query).await?.data)
    }

    /// Una página de la lista, a partir del cursor `after`.
    async fn get_paged<T: DeserializeOwned>(
        &self,
        path: &str,
        mut query: Vec<(&str, String)>,
        after: Option<&str>,
    ) -> anyhow::Result<Paged<T>> {
        if let Some(after) = after {
            query.push(("after", after.to_string()));
        }
        Ok(self.get_page(path, &query).await?.into())
    }

    /// Recorre varias páginas hasta `max_items`.
    async fn get_all<T: DeserializeOwned>(
        &self,
        path: &str,
        base: &[(&str, String)],
        max_items: usize,
    ) -> anyhow::Result<Vec<T>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = base.to_vec();
            if let Some(c) = &cursor {
                query.push(("after", c.clone()));
            }
            let page: Page<T> = self.get_page(path, &query).await?;
            let got = page.data.len();
            out.extend(page.data);
            cursor = page.pagination.cursor.filter(|c| !c.is_empty());
            if got == 0 || cursor.is_none() || out.len() >= max_items {
                break;
            }
        }
        out.truncate(max_items);
        Ok(out)
    }

    // ---------------------------------------------------------------- consultas

    pub async fn followed_streams(&self) -> anyhow::Result<Vec<Stream>> {
        let s = self.session()?;
        self.get_all(
            "/streams/followed",
            &[("user_id", s.user_id), ("first", "100".into())],
            500,
        )
        .await
    }

    pub async fn followed_channels(&self) -> anyhow::Result<Vec<FollowedChannel>> {
        let s = self.session()?;
        self.get_all(
            "/channels/followed",
            &[("user_id", s.user_id), ("first", "100".into())],
            MAX_FOLLOWED_CHANNELS,
        )
        .await
    }

    /// Desde cuándo sigue `user_id` al canal (`None` si no lo sigue). Sólo para el propio canal
    /// o sus moderadores, con el permiso `moderator:read:followers`.
    pub async fn follow_since(
        &self,
        broadcaster_id: &str,
        user_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let query = [
            ("broadcaster_id", broadcaster_id.to_string()),
            ("user_id", user_id.to_string()),
        ];
        let list = self
            .get_list::<Follower>("/channels/followers", &query)
            .await?;
        Ok(list.into_iter().next().map(|f| f.followed_at))
    }

    /// Baneo o expulsión vigente de `user_id` (`None` si no tiene). Twitch sólo lo da con el
    /// token del propio canal.
    pub async fn ban_status(
        &self,
        broadcaster_id: &str,
        user_id: &str,
    ) -> anyhow::Result<Option<BanInfo>> {
        let query = [
            ("broadcaster_id", broadcaster_id.to_string()),
            ("user_id", user_id.to_string()),
        ];
        let list = self
            .get_list::<BanInfo>("/moderation/banned", &query)
            .await?;
        Ok(list.into_iter().next())
    }

    pub async fn users_by_id(&self, ids: &[String]) -> anyhow::Result<Vec<User>> {
        let mut out = Vec::new();
        for chunk in ids.chunks(100) {
            let query: Vec<(&str, String)> = chunk.iter().map(|id| ("id", id.clone())).collect();
            out.extend(self.get_list::<User>("/users", &query).await?);
        }
        Ok(out)
    }

    /// Emotes de los sets indicados (los que Twitch dice que la cuenta puede usar).
    pub async fn emote_sets(&self, set_ids: &[String]) -> anyhow::Result<Vec<TwitchEmote>> {
        let mut out = Vec::new();
        for chunk in set_ids.chunks(EMOTE_SETS_PER_REQUEST) {
            let query: Vec<(&str, String)> = chunk
                .iter()
                .map(|id| ("emote_set_id", id.clone()))
                .collect();
            out.extend(
                self.get_list::<TwitchEmote>("/chat/emotes/set", &query)
                    .await?,
            );
        }
        Ok(out)
    }

    /// Respuesta cuyo `data` es un objeto o puede venir vacío (`null`).
    async fn get_data<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> anyhow::Result<Option<T>> {
        let resp = self.send(reqwest::Method::GET, path, query, None).await?;
        let env: Envelope<T> = resp
            .json()
            .await
            .with_context(|| format!("respuesta inválida de {path}"))?;
        Ok(env.data)
    }

    /// Número de seguidores. Con un token que no es del canal ni de un moderador, Twitch
    /// sólo da el total (que es lo único que se pide).
    pub async fn followers_total(&self, broadcaster_id: &str) -> anyhow::Result<u64> {
        let query = [
            ("broadcaster_id", broadcaster_id.to_string()),
            ("first", "1".to_string()),
        ];
        let resp = self
            .send(reqwest::Method::GET, "/channels/followers", &query, None)
            .await?;
        let body: FollowersTotal = resp
            .json()
            .await
            .context("respuesta inválida de /channels/followers")?;
        Ok(body.total)
    }

    pub async fn channel_info(&self, broadcaster_id: &str) -> anyhow::Result<Option<ChannelInfo>> {
        let query = [("broadcaster_id", broadcaster_id.to_string())];
        Ok(self
            .get_list::<ChannelInfo>("/channels", &query)
            .await?
            .into_iter()
            .next())
    }

    /// Horario publicado. Twitch responde 404 si el canal no tiene: se trata como vacío.
    pub async fn schedule(&self, broadcaster_id: &str) -> anyhow::Result<Schedule> {
        self.schedule_with_limit(broadcaster_id, SCHEDULE_ITEMS)
            .await
    }

    /// Horario publicado con límite `first` configurable (1..=25). Twitch responde 404 si no tiene.
    pub async fn schedule_with_limit(
        &self,
        broadcaster_id: &str,
        first: usize,
    ) -> anyhow::Result<Schedule> {
        let query = [
            ("broadcaster_id", broadcaster_id.to_string()),
            ("first", first.clamp(1, 25).to_string()),
        ];
        match self.get_data::<Schedule>("/schedule", &query).await {
            Ok(s) => Ok(s.unwrap_or_default()),
            Err(e) if is_not_found(&e) => Ok(Schedule::default()),
            Err(e) => Err(e),
        }
    }

    pub async fn channel_teams(&self, broadcaster_id: &str) -> anyhow::Result<Vec<Team>> {
        let query = [("broadcaster_id", broadcaster_id.to_string())];
        Ok(self
            .get_data::<Vec<Team>>("/teams/channel", &query)
            .await?
            .unwrap_or_default())
    }

    pub async fn users_by_login(&self, logins: &[String]) -> anyhow::Result<Vec<User>> {
        let mut out = Vec::new();
        for chunk in logins.chunks(100) {
            let query: Vec<(&str, String)> =
                chunk.iter().map(|l| ("login", l.to_lowercase())).collect();
            out.extend(self.get_list::<User>("/users", &query).await?);
        }
        Ok(out)
    }

    pub async fn top_streams(
        &self,
        game_id: Option<&str>,
        language: Option<&str>,
    ) -> anyhow::Result<Vec<Stream>> {
        self.top_streams_with_limit(game_id, language, 60).await
    }

    pub async fn top_streams_with_limit(
        &self,
        game_id: Option<&str>,
        language: Option<&str>,
        first: usize,
    ) -> anyhow::Result<Vec<Stream>> {
        let query = top_streams_query_with_limit(game_id, language, first);
        self.get_list("/streams", &query).await
    }

    pub async fn streams_by_login(&self, logins: &[String]) -> anyhow::Result<Vec<Stream>> {
        let query: Vec<(&str, String)> = logins
            .iter()
            .take(100)
            .map(|l| ("user_login", l.to_lowercase()))
            .collect();
        self.get_list("/streams", &query).await
    }

    /// Página de las categorías más vistas, a partir del cursor `after`.
    pub async fn top_games(&self, after: Option<&str>) -> anyhow::Result<Paged<Game>> {
        let query = vec![("first", PAGE_SIZE.to_string())];
        self.get_paged("/games/top", query, after).await
    }

    /// Página de las categorías cuyo nombre coincide con `text`.
    pub async fn search_categories(
        &self,
        text: &str,
        after: Option<&str>,
    ) -> anyhow::Result<Paged<Game>> {
        let query = vec![
            ("query", text.to_string()),
            ("first", PAGE_SIZE.to_string()),
        ];
        let page = self
            .get_paged::<Game>("/search/categories", query, after)
            .await?;
        Ok(Paged {
            items: page.items.into_iter().map(with_box_art_template).collect(),
            next: page.next,
        })
    }

    /// Página de los directos de una categoría, a partir del cursor `after`.
    pub async fn category_streams(
        &self,
        game_id: &str,
        language: Option<&str>,
        after: Option<&str>,
    ) -> anyhow::Result<Paged<Stream>> {
        let query = top_streams_query_with_limit(Some(game_id), language, PAGE_SIZE);
        self.get_paged("/streams", query, after).await
    }

    pub async fn search_channels(&self, text: &str) -> anyhow::Result<Vec<ChannelResult>> {
        self.get_list(
            "/search/channels",
            &[("query", text.to_string()), ("first", "40".into())],
        )
        .await
    }

    pub async fn videos(&self, user_id: &str) -> anyhow::Result<Vec<Video>> {
        self.videos_with_limit(user_id, 30).await
    }

    /// Vídeos archivados de un usuario con límite `first` configurable (1..=100).
    pub async fn videos_with_limit(
        &self,
        user_id: &str,
        first: usize,
    ) -> anyhow::Result<Vec<Video>> {
        self.get_list(
            "/videos",
            &[
                ("user_id", user_id.to_string()),
                ("first", first.clamp(1, 100).to_string()),
                ("type", "archive".into()),
            ],
        )
        .await
    }

    pub async fn clips(&self, broadcaster_id: &str) -> anyhow::Result<Vec<Clip>> {
        let since = chrono::Utc::now() - chrono::Duration::days(30);
        self.get_list(
            "/clips",
            &[
                ("broadcaster_id", broadcaster_id.to_string()),
                ("first", "30".into()),
                (
                    "started_at",
                    since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                ),
            ],
        )
        .await
    }

    pub async fn global_badges(&self) -> anyhow::Result<Vec<BadgeSet>> {
        self.get_list("/chat/badges/global", &[]).await
    }

    pub async fn channel_badges(&self, broadcaster_id: &str) -> anyhow::Result<Vec<BadgeSet>> {
        self.get_list(
            "/chat/badges",
            &[("broadcaster_id", broadcaster_id.to_string())],
        )
        .await
    }

    // ---------------------------------------------------------------- moderación

    /// Banea (`duration_secs = None`) o expulsa temporalmente a un usuario.
    pub async fn ban(
        &self,
        broadcaster_id: &str,
        user_id: &str,
        duration_secs: Option<u32>,
        reason: &str,
    ) -> anyhow::Result<()> {
        let s = self.session()?;
        let mut data = serde_json::json!({ "user_id": user_id, "reason": reason });
        if let Some(d) = duration_secs {
            data["duration"] = serde_json::json!(d.clamp(1, 1_209_600));
        }
        self.send(
            reqwest::Method::POST,
            "/moderation/bans",
            &[
                ("broadcaster_id", broadcaster_id.to_string()),
                ("moderator_id", s.user_id),
            ],
            Some(serde_json::json!({ "data": data })),
        )
        .await?;
        Ok(())
    }

    pub async fn unban(&self, broadcaster_id: &str, user_id: &str) -> anyhow::Result<()> {
        let s = self.session()?;
        self.send(
            reqwest::Method::DELETE,
            "/moderation/bans",
            &[
                ("broadcaster_id", broadcaster_id.to_string()),
                ("moderator_id", s.user_id),
                ("user_id", user_id.to_string()),
            ],
            None,
        )
        .await?;
        Ok(())
    }

    /// Advertencia: el usuario tiene que leerla antes de volver a escribir.
    pub async fn warn(
        &self,
        broadcaster_id: &str,
        user_id: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        let s = self.session()?;
        self.send(
            reqwest::Method::POST,
            "/moderation/warnings",
            &[
                ("broadcaster_id", broadcaster_id.to_string()),
                ("moderator_id", s.user_id),
            ],
            Some(serde_json::json!({ "data": { "user_id": user_id, "reason": reason } })),
        )
        .await?;
        Ok(())
    }

    /// Cambia los modos del chat (`body` sólo lleva los campos que cambian).
    pub async fn update_chat_settings(
        &self,
        broadcaster_id: &str,
        body: serde_json::Value,
    ) -> anyhow::Result<()> {
        let s = self.session()?;
        self.send(
            reqwest::Method::PATCH,
            "/chat/settings",
            &[
                ("broadcaster_id", broadcaster_id.to_string()),
                ("moderator_id", s.user_id),
            ],
            Some(body),
        )
        .await?;
        Ok(())
    }

    pub async fn set_shield_mode(&self, broadcaster_id: &str, active: bool) -> anyhow::Result<()> {
        let s = self.session()?;
        self.send(
            reqwest::Method::PUT,
            "/moderation/shield_mode",
            &[
                ("broadcaster_id", broadcaster_id.to_string()),
                ("moderator_id", s.user_id),
            ],
            Some(serde_json::json!({ "is_active": active })),
        )
        .await?;
        Ok(())
    }

    /// Borra un mensaje concreto, o todo el chat si `message_id` es `None`.
    pub async fn delete_messages(
        &self,
        broadcaster_id: &str,
        message_id: Option<&str>,
    ) -> anyhow::Result<()> {
        // Sin message_id se borra TODO el chat: un id vacío nunca debe convertirse en eso.
        anyhow::ensure!(
            message_id.is_none_or(|id| !id.trim().is_empty()),
            "falta el identificador del mensaje"
        );
        let s = self.session()?;
        let mut query = vec![
            ("broadcaster_id", broadcaster_id.to_string()),
            ("moderator_id", s.user_id),
        ];
        if let Some(id) = message_id {
            query.push(("message_id", id.to_string()));
        }
        self.send(reqwest::Method::DELETE, "/moderation/chat", &query, None)
            .await?;
        Ok(())
    }
}

/// Construye los parámetros de consulta para `/streams` con categoría, idioma y límite.
fn top_streams_query_with_limit(
    game_id: Option<&str>,
    language: Option<&str>,
    first: usize,
) -> Vec<(&'static str, String)> {
    let mut query = vec![("first", first.clamp(1, 100).to_string())];
    if let Some(g) = game_id {
        query.push(("game_id", g.to_string()));
    }
    if let Some(lang) = language.map(str::trim).filter(|l| !l.is_empty()) {
        query.push(("language", lang.to_string()));
    }
    query
}

/// Construye los parámetros de consulta para `/streams` con categoría e idioma opcionales.
#[cfg(test)]
fn top_streams_query(game_id: Option<&str>, language: Option<&str>) -> Vec<(&'static str, String)> {
    top_streams_query_with_limit(game_id, language, 60)
}

/// Decide si conviene reintentar una petición cuando la sesión en `store` cambió respecto a la
/// versión observada: solo se reintenta si sigue siendo la misma cuenta (`user_id`).
fn resolve_changed_session(store: &SessionStore, prev_user_id: &str) -> anyhow::Result<bool> {
    match store.get() {
        Some(current) if current.user_id == prev_user_id => Ok(true),
        Some(_) => bail!("la sesión cambió; vuelve a intentarlo"),
        None => bail!("la sesión caducó; vuelve a iniciar sesión"),
    }
}

/// Coordina el refresco de token para que varios 401 simultáneos disparen como mucho un
/// único refresco. Devuelve `Ok(true)` si la sesión en `store` quedó renovada (por esta
/// tarea o por otra anterior) y conviene reintentar la petición.
async fn refresh_single_flight<F, Fut>(
    store: &SessionStore,
    lock: &tokio::sync::Mutex<()>,
    session: &auth::Session,
    seen_version: u64,
    do_refresh: F,
) -> anyhow::Result<bool>
where
    F: FnOnce(&str, &str) -> Fut,
    Fut: std::future::Future<Output = Result<auth::Session, auth::AuthError>>,
{
    let _guard = lock.lock().await;
    if store.version() != seen_version {
        return resolve_changed_session(store, &session.user_id);
    }
    let Some(refresh_token) = session.refresh_token.as_deref() else {
        store.set_if_version(seen_version, None);
        bail!("la sesión caducó; vuelve a iniciar sesión");
    };
    match do_refresh(&session.client_id, refresh_token).await {
        Ok(new) => {
            let login = new.login.clone();
            if store.set_if_version(seen_version, Some(new)) {
                log::info!("token renovado para {login}");
                Ok(true)
            } else {
                log::debug!(
                    "renovación de token descartada para {login}: la sesión cambió durante el refresco"
                );
                resolve_changed_session(store, &session.user_id)
            }
        }
        Err(err) if err.is_invalid() => {
            store.set_if_version(seen_version, None);
            Err(anyhow::Error::new(err).context("la sesión caducó; vuelve a iniciar sesión"))
        }
        Err(err) => Err(anyhow::Error::new(err).context("no se pudo renovar la sesión")),
    }
}

/// Tiempo transcurrido desde `started_at` (RFC 3339) en formato "2 h 05 min".
/// Duración de Twitch («6h18m15s», «45m2s», «59s») en segundos.
pub fn parse_duration(text: &str) -> Option<f64> {
    let mut total = 0u64;
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let n: u64 = number.parse().ok()?;
        number.clear();
        total += n * match c {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
    }
    (number.is_empty() && total > 0).then_some(total as f64)
}

/// Ordena resultados de búsqueda: primero el canal cuyo nombre coincide exactamente, luego
/// los que están en directo; el resto conserva el orden de Twitch.
pub fn rank_search(mut results: Vec<ChannelResult>, query: &str) -> Vec<ChannelResult> {
    let q = query.trim().trim_start_matches('@').to_lowercase();
    results.sort_by_key(|r| {
        let exact =
            r.broadcaster_login.eq_ignore_ascii_case(&q) || r.display_name.to_lowercase() == q;
        (!exact, !r.is_live)
    });
    results
}

pub fn uptime(started_at: &str) -> String {
    let Ok(start) = chrono::DateTime::parse_from_rfc3339(started_at) else {
        return String::new();
    };
    let secs = (chrono::Utc::now() - start.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else {
        format!("{m} min")
    }
}

/// "12345" -> "12,3 mil".
pub fn compact_number(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{} mil", one_decimal(n as f64 / 1_000.0)),
        _ => format!("{} M", one_decimal(n as f64 / 1_000_000.0)),
    }
}

/// Un decimal con coma, sin «,0» y sin decimales a partir de 100 («939 mil», «2,4 mil»).
fn one_decimal(x: f64) -> String {
    let text = if x >= 100.0 {
        format!("{x:.0}")
    } else {
        format!("{x:.1}")
    };
    text.strip_suffix(".0").unwrap_or(&text).replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_are_templated() {
        let s = Stream {
            user_id: "2".into(),
            user_login: "a".into(),
            user_name: "A".into(),
            game_id: String::new(),
            game_name: String::new(),
            title: String::new(),
            viewer_count: 0,
            started_at: String::new(),
            thumbnail_url: "https://x/live_user_a-{width}x{height}.jpg".into(),
            tags: Vec::new(),
        };
        assert_eq!(s.thumbnail(320, 180), "https://x/live_user_a-320x180.jpg");
    }

    #[test]
    fn stream_reads_tags_and_tolerates_null_or_missing() {
        let base = r#""user_id":"1","user_login":"a","user_name":"A""#;
        let with: Stream =
            serde_json::from_str(&format!(r#"{{{base},"tags":["Español","Speedrun"]}}"#))
                .expect("json con etiquetas");
        assert_eq!(with.tags, ["Español", "Speedrun"]);
        let null: Stream =
            serde_json::from_str(&format!(r#"{{{base},"tags":null}}"#)).expect("json con null");
        assert!(null.tags.is_empty());
        let missing: Stream = serde_json::from_str(&format!("{{{base}}}")).expect("json sin tags");
        assert!(missing.tags.is_empty());
    }

    #[test]
    fn user_reads_broadcaster_type() {
        let partner: User = serde_json::from_str(
            r#"{"id":"1","login":"a","display_name":"A","broadcaster_type":"partner"}"#,
        )
        .expect("json de socio");
        assert_eq!(partner.broadcaster_type, "partner");
        let plain: User =
            serde_json::from_str(r#"{"id":"2","login":"b","display_name":"B"}"#).expect("json");
        assert_eq!(plain.broadcaster_type, "");
    }

    fn result(login: &str, live: bool) -> ChannelResult {
        ChannelResult {
            id: login.into(),
            broadcaster_login: login.into(),
            display_name: login.into(),
            game_name: String::new(),
            is_live: live,
            thumbnail_url: String::new(),
            title: String::new(),
        }
    }

    #[test]
    fn parses_twitch_durations() {
        assert_eq!(parse_duration("6h18m15s"), Some(22695.0));
        assert_eq!(parse_duration("45m2s"), Some(2702.0));
        assert_eq!(parse_duration("59s"), Some(59.0));
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("12"), None);
        assert_eq!(parse_duration("3x"), None);
    }

    #[test]
    fn search_puts_exact_match_then_live_first() {
        let input = vec![
            result("grimmi", false),
            result("grimmrival", true),
            result("grimmzy", false),
            result("grimm", true),
        ];
        let ranked: Vec<String> = rank_search(input, " Grimm ")
            .into_iter()
            .map(|r| r.broadcaster_login)
            .collect();
        assert_eq!(ranked, ["grimm", "grimmrival", "grimmi", "grimmzy"]);
    }

    #[test]
    fn compact_numbers() {
        assert_eq!(compact_number(999), "999");
        assert_eq!(compact_number(12_345), "12,3 mil");
        assert_eq!(compact_number(2_500_000), "2,5 M");
        assert_eq!(compact_number(2_000), "2 mil");
        assert_eq!(compact_number(939_012), "939 mil");
        assert_eq!(compact_number(1_000_000), "1 M");
    }

    #[test]
    fn uptime_handles_garbage() {
        assert_eq!(uptime("no es fecha"), "");
        let start = (chrono::Utc::now() - chrono::Duration::minutes(125)).to_rfc3339();
        assert_eq!(uptime(&start), "2 h 05 min");
    }

    #[test]
    fn page_parses_without_pagination() {
        let p: Page<Game> =
            serde_json::from_str(r#"{"data":[{"id":"1","name":"Chess","box_art_url":"u"}]}"#)
                .expect("json");
        assert_eq!(p.data.len(), 1);
        assert!(p.pagination.cursor.is_none());
    }

    fn paged(json: &str) -> Paged<Game> {
        serde_json::from_str::<Page<Game>>(json)
            .expect("json")
            .into()
    }

    #[test]
    fn paged_reads_the_cursor_of_the_next_page() {
        let p = paged(r#"{"data":[{"id":"1","name":"Chess"}],"pagination":{"cursor":"abc"}}"#);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.next.as_deref(), Some("abc"));
    }

    #[test]
    fn paged_without_cursor_is_the_last_page() {
        for json in [
            r#"{"data":[{"id":"1","name":"Chess"}]}"#,
            r#"{"data":[{"id":"1","name":"Chess"}],"pagination":{}}"#,
            r#"{"data":[{"id":"1","name":"Chess"}],"pagination":{"cursor":""}}"#,
            // Una página vacía con cursor no lleva a ninguna parte.
            r#"{"data":[],"pagination":{"cursor":"abc"}}"#,
            // La búsqueda de categorías sin resultados llega con `data` a null.
            r#"{"data":null}"#,
        ] {
            assert_eq!(paged(json).next, None, "{json}");
        }
    }

    #[test]
    fn search_category_box_art_becomes_a_template() {
        let g = |url: &str| Game {
            id: "1".into(),
            name: "Chess".into(),
            box_art_url: url.into(),
        };
        let found = with_box_art_template(g("https://x/ttv-boxart/743-52x72.jpg"));
        assert_eq!(
            found.box_art(188, 250),
            "https://x/ttv-boxart/743-188x250.jpg"
        );
        let top = with_box_art_template(g("https://x/743-{width}x{height}.jpg"));
        assert_eq!(top.box_art(188, 250), "https://x/743-188x250.jpg");
    }

    fn test_session(access: &str, refresh: Option<&str>) -> auth::Session {
        auth::Session {
            client_id: "client-1".into(),
            access_token: access.into(),
            refresh_token: refresh.map(str::to_string),
            login: "tester".into(),
            user_id: "1".into(),
            scopes: vec!["chat:read".into()],
        }
    }

    #[tokio::test]
    async fn concurrent_401_triggers_single_refresh() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let initial = test_session("expired-token", Some("refresh-1"));
        let store = SessionStore::in_memory(Some(initial.clone()));
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = store.version();

        let run = |store: SessionStore,
                   lock: Arc<tokio::sync::Mutex<()>>,
                   calls: Arc<AtomicUsize>,
                   session: auth::Session| async move {
            refresh_single_flight(&store, &lock, &session, seen, |_cid, _rt| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(test_session("fresh-token", Some("refresh-2")))
                }
            })
            .await
        };

        let t1 = tokio::spawn(run(
            store.clone(),
            lock.clone(),
            calls.clone(),
            initial.clone(),
        ));
        let t2 = tokio::spawn(run(store.clone(), lock.clone(), calls.clone(), initial));

        let (r1, r2) = tokio::join!(t1, t2);
        assert!(r1.expect("tarea 1").expect("refresco 1"));
        assert!(r2.expect("tarea 2").expect("refresco 2"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.get().expect("sesión renovada").access_token,
            "fresh-token"
        );
    }

    #[tokio::test]
    async fn transient_refresh_error_preserves_session() {
        let initial = test_session("token-1", Some("refresh-1"));
        let store = SessionStore::in_memory(Some(initial.clone()));
        let lock = tokio::sync::Mutex::new(());
        let seen = store.version();

        let res = refresh_single_flight(&store, &lock, &initial, seen, |_cid, _rt| async {
            Err(auth::AuthError::new(
                auth::AuthErrorKind::Unchecked,
                "HTTP 503 Service Unavailable",
            ))
        })
        .await;

        assert!(res.is_err());
        assert_eq!(store.get(), Some(initial));
        assert_eq!(store.version(), seen);
    }

    #[tokio::test]
    async fn invalid_refresh_error_clears_session_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let initial = test_session("token-1", Some("refresh-revoked"));
        let store = SessionStore::in_memory(Some(initial.clone()));
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = store.version();

        let run = |store: SessionStore,
                   lock: Arc<tokio::sync::Mutex<()>>,
                   calls: Arc<AtomicUsize>,
                   session: auth::Session| async move {
            refresh_single_flight(&store, &lock, &session, seen, |_cid, _rt| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Err(auth::AuthError::new(
                        auth::AuthErrorKind::Invalid,
                        "HTTP 400 Invalid refresh token",
                    ))
                }
            })
            .await
        };

        let t1 = tokio::spawn(run(
            store.clone(),
            lock.clone(),
            calls.clone(),
            initial.clone(),
        ));
        let t2 = tokio::spawn(run(store.clone(), lock.clone(), calls.clone(), initial));

        let (r1, r2) = tokio::join!(t1, t2);
        assert!(r1.expect("tarea 1").is_err());
        assert!(r2.expect("tarea 2").is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(store.get().is_none());
    }

    fn test_session_for_user(
        user_id: &str,
        login: &str,
        access: &str,
        refresh: Option<&str>,
    ) -> auth::Session {
        auth::Session {
            client_id: "client-1".into(),
            access_token: access.into(),
            refresh_token: refresh.map(str::to_string),
            login: login.into(),
            user_id: user_id.into(),
            scopes: vec!["chat:read".into()],
        }
    }

    #[tokio::test]
    async fn refresh_during_logout_does_not_revive_session() {
        let initial = test_session_for_user("1", "alice", "expired", Some("ref-old"));
        let store = SessionStore::in_memory(Some(initial.clone()));
        let lock = tokio::sync::Mutex::new(());
        let seen = store.version();
        let store_in_fut = store.clone();

        let res = refresh_single_flight(&store, &lock, &initial, seen, |_cid, _rt| async move {
            // El usuario cierra sesión mientras la petición de refresco está en vuelo.
            store_in_fut.set(None);
            Ok(test_session_for_user(
                "1",
                "alice",
                "revived-token",
                Some("ref-new"),
            ))
        })
        .await;

        assert!(res.is_err(), "tras cerrar sesión no debe reintentar");
        assert!(
            store.get().is_none(),
            "renovar el token no debe revivir la sesión cerrada"
        );
    }

    #[tokio::test]
    async fn refresh_during_account_switch_preserves_new_account_and_errors() {
        let account_a = test_session_for_user("1", "alice", "expired-a", Some("ref-a"));
        let account_b = test_session_for_user("2", "bob", "fresh-b", Some("ref-b"));
        let store = SessionStore::in_memory(Some(account_a.clone()));
        let lock = tokio::sync::Mutex::new(());
        let seen = store.version();
        let store_in_fut = store.clone();
        let account_b_in_fut = account_b.clone();

        let res = refresh_single_flight(&store, &lock, &account_a, seen, |_cid, _rt| async move {
            store_in_fut.set(Some(account_b_in_fut));
            Ok(test_session_for_user(
                "1",
                "alice",
                "refreshed-a",
                Some("ref-a2"),
            ))
        })
        .await;

        assert!(
            res.is_err(),
            "no debe reintentar una petición de la cuenta A con la cuenta B"
        );
        assert_eq!(store.get(), Some(account_b));
    }

    #[tokio::test]
    async fn refresh_during_same_account_update_preserves_new_session_and_retries() {
        let initial = test_session_for_user("1", "alice", "old-a", Some("ref-a"));
        let mut upgraded = test_session_for_user("1", "alice", "upgraded-a", Some("ref-upgraded"));
        upgraded.scopes.push("moderator:read:followers".into());
        let store = SessionStore::in_memory(Some(initial.clone()));
        let lock = tokio::sync::Mutex::new(());
        let seen = store.version();
        let store_in_fut = store.clone();
        let upgraded_in_fut = upgraded.clone();

        let res = refresh_single_flight(&store, &lock, &initial, seen, |_cid, _rt| async move {
            store_in_fut.set(Some(upgraded_in_fut));
            Ok(test_session_for_user(
                "1",
                "alice",
                "stale-refresh-a",
                Some("ref-stale"),
            ))
        })
        .await;

        assert!(
            matches!(res, Ok(true)),
            "misma cuenta actualizada debe permitir reintentar con el token nuevo"
        );
        assert_eq!(store.get(), Some(upgraded));
    }

    #[tokio::test]
    async fn invalid_refresh_after_relogin_does_not_clear_new_session() {
        let initial = test_session_for_user("1", "alice", "old-a", Some("ref-revoked"));
        let relogin = test_session_for_user("2", "bob", "fresh-b", Some("ref-b"));
        let store = SessionStore::in_memory(Some(initial.clone()));
        let lock = tokio::sync::Mutex::new(());
        let seen = store.version();
        let store_in_fut = store.clone();
        let relogin_in_fut = relogin.clone();

        let res = refresh_single_flight(&store, &lock, &initial, seen, |_cid, _rt| async move {
            store_in_fut.set(Some(relogin_in_fut));
            Err(auth::AuthError::new(
                auth::AuthErrorKind::Invalid,
                "HTTP 400 Invalid refresh token",
            ))
        })
        .await;

        assert!(res.is_err());
        assert_eq!(
            store.get(),
            Some(relogin),
            "un rechazo del refresh anterior no debe borrar el nuevo inicio de sesión"
        );
    }

    #[tokio::test]
    async fn pre_await_account_switch_does_not_retry_request_under_other_user() {
        let account_a = test_session_for_user("1", "alice", "expired-a", Some("ref-a"));
        let account_b = test_session_for_user("2", "bob", "fresh-b", Some("ref-b"));
        let store = SessionStore::in_memory(Some(account_a.clone()));
        let lock = tokio::sync::Mutex::new(());
        let seen = store.version();

        // Antes de llegar a `refresh_single_flight`, la cuenta ya cambió a B.
        store.set(Some(account_b.clone()));

        let res = refresh_single_flight(&store, &lock, &account_a, seen, |_cid, _rt| async {
            panic!("no debe invocar do_refresh si la versión ya cambió");
        })
        .await;

        assert!(
            res.is_err(),
            "si la cuenta cambió antes del refresco, no debe reintentar con la cuenta B"
        );
        assert_eq!(store.get(), Some(account_b));
    }

    #[test]
    fn top_streams_query_includes_optional_game_id_and_language() {
        assert_eq!(top_streams_query(None, None), vec![("first", "60".into())]);
        assert_eq!(
            top_streams_query(Some("123"), None),
            vec![("first", "60".into()), ("game_id", "123".into())]
        );
        assert_eq!(
            top_streams_query(None, Some("es")),
            vec![("first", "60".into()), ("language", "es".into())]
        );
        assert_eq!(
            top_streams_query(Some("123"), Some("es")),
            vec![
                ("first", "60".into()),
                ("game_id", "123".into()),
                ("language", "es".into()),
            ]
        );
        assert_eq!(
            top_streams_query(None, Some("")),
            vec![("first", "60".into())]
        );
        assert_eq!(
            top_streams_query(Some("123"), Some("   ")),
            vec![("first", "60".into()), ("game_id", "123".into())]
        );
    }
}
