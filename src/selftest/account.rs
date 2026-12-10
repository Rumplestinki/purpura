//! Comprobaciones con la cuenta del usuario: API Helix (seguidos, explorar, búsqueda,
//! insignias), VOD y clips reproducibles, y chat identificado. No escribe nada en Twitch.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use tokio::sync::mpsc;

use super::Report;
use crate::auth::{self, Session, SessionStore};
use crate::chat::{self, ChatCmd, ChatEvent};
use crate::helix::{Helix, Stream};
use crate::streamlink::{self, StreamOpts};

/// Cuántos canales populares se prueban como mucho buscando uno con VOD y clips.
const MAX_CHANNELS_FOR_VODS: usize = 6;

pub(super) async fn run(
    r: &mut Report,
    rt: &tokio::runtime::Handle,
    http: &reqwest::Client,
    sl: Option<&Path>,
    opts: &StreamOpts,
    moderation_tools: Option<bool>,
) {
    let Some(stored) = auth::load_session() else {
        r.skip("Funciones con cuenta", "no hay sesión iniciada");
        return;
    };
    let (restored, changed) = match auth::restore(http, stored).await {
        auth::RestoreOutcome::Valid { session, changed } => (Ok(session), changed),
        auth::RestoreOutcome::Invalid(reason) => (
            Err(anyhow!(
                "la sesión caducó: vuelve a iniciar sesión ({reason})"
            )),
            false,
        ),
        auth::RestoreOutcome::Unchecked { reason, .. } => (
            Err(anyhow!("no se pudo comprobar la sesión: {reason}")),
            false,
        ),
    };
    let Some(session) = r.check("Sesión (token válido o renovado)", restored, |s| {
        format!("{} · permisos: {}", s.login, s.scopes.join(" "))
    }) else {
        return;
    };
    // Si el token se renovó, el anterior ya no sirve: se guarda como haría la app.
    let store = SessionStore::default();
    if changed {
        store.set(Some(session.clone()));
    } else {
        store.set_loaded(session.clone());
    }
    let helix = Helix::new(http.clone(), store);

    r.check(
        "Permisos concedidos",
        missing_scopes(&session, moderation_tools),
        |with_mod| {
            if *with_mod {
                "básicos y de moderación".into()
            } else {
                "básicos (moderación desactivada)".into()
            }
        },
    );
    check_following(r, &helix).await;
    let top = check_explore(r, &helix).await;
    check_lookup(r, &helix, &session, &top).await;
    check_about(r, &helix, &top).await;
    check_vods_and_clips(r, &helix, &top, sl, opts, http).await;
    let chat = authenticated_chat(rt, &session).await;
    r.check("Chat con tu cuenta", chat, |badges| {
        format!("conectado a #{} como {badges}", session.login)
    });
}

/// Exige siempre los permisos básicos y solo exige los de moderación si las herramientas de
/// moderación están activadas para esta configuración y sesión.
fn missing_scopes(session: &Session, moderation_tools: Option<bool>) -> anyhow::Result<bool> {
    let want_mod =
        crate::config::effective_moderation_tools(moderation_tools, Some(&session.scopes));
    let lacks = |s: &&str| !session.scopes.iter().any(|have| have == s);
    let mut missing: Vec<&'static str> = auth::BASE_SCOPES.iter().copied().filter(lacks).collect();
    if want_mod {
        missing.extend(auth::MOD_SCOPES.iter().copied().filter(lacks));
    }
    if missing.is_empty() {
        Ok(want_mod)
    } else {
        bail!(
            "faltan: {} (en Ajustes → Cuenta, vuelve a iniciar sesión o pulsa «Conceder permisos»)",
            missing.join(", ")
        )
    }
}

async fn check_following(r: &mut Report, helix: &Helix) {
    r.check(
        "Canales seguidos",
        helix.followed_channels().await,
        |list| format!("{} canales", list.len()),
    );
    r.check(
        "Seguidos en directo",
        helix.followed_streams().await,
        |list| {
            let names: Vec<&str> = list.iter().take(4).map(|s| s.user_name.as_str()).collect();
            format!("{} en directo ahora {:?}", list.len(), names)
        },
    );
}

async fn check_explore(r: &mut Report, helix: &Helix) -> Vec<Stream> {
    let games = r.check(
        "Explorar: categorías",
        helix.top_games(None).await.map(|p| p.items),
        |g| {
            format!(
                "{} categorías, la primera «{}»",
                g.len(),
                first_name(g.first().map(|g| &g.name))
            )
        },
    );
    if let Some(game) = games.as_ref().and_then(|g| g.first()) {
        r.check(
            "Explorar: directos de una categoría",
            helix.top_streams(Some(&game.id), None).await,
            |s| format!("{} directos en «{}»", s.len(), game.name),
        );
    }
    r.check(
        "Explorar: directos populares",
        helix.top_streams(None, None).await,
        |s| {
            format!(
                "{} directos, el primero {}",
                s.len(),
                first_name(s.first().map(|s| &s.user_name))
            )
        },
    )
    .unwrap_or_default()
}

async fn check_lookup(r: &mut Report, helix: &Helix, session: &Session, top: &[Stream]) {
    r.check(
        "Tu perfil",
        helix
            .users_by_login(std::slice::from_ref(&session.login))
            .await,
        |u| match u.first() {
            Some(u) => format!(
                "{} (avatar: {})",
                u.display_name,
                !u.profile_image_url.is_empty()
            ),
            None => "sin datos".into(),
        },
    );
    r.check(
        "Búsqueda de canales",
        helix.search_channels("ibai").await,
        |c| {
            let live = c.iter().filter(|c| c.is_live).count();
            format!("{} resultados para «ibai», {live} en directo", c.len())
        },
    );
    let logins: Vec<String> = top.iter().take(3).map(|s| s.user_login.clone()).collect();
    if !logins.is_empty() {
        r.check(
            "Estado de directos por canal",
            helix.streams_by_login(&logins).await,
            |s| format!("{} de {} siguen en directo", s.len(), logins.len()),
        );
    }
    r.check("Insignias globales", helix.global_badges().await, |b| {
        format!("{} tipos", b.len())
    });
    if let Some(first) = top.first() {
        r.check(
            "Insignias del canal",
            helix.channel_badges(&first.user_id).await,
            |b| format!("{} tipos en {}", b.len(), first.user_name),
        );
    }
}

/// Canales que se revisan para ver si hay horarios y enlaces en las biografías.
const ABOUT_SAMPLE: usize = 12;

/// Sección «Acerca de»: cada petición por separado (en la app un fallo sólo se registra) y
/// cuántos canales populares tienen horario o enlaces.
async fn check_about(r: &mut Report, helix: &Helix, top: &[Stream]) {
    let Some(first) = top.first() else { return };
    let id = &first.user_id;
    r.check(
        "Acerca de: seguidores",
        helix.followers_total(id).await,
        |n| {
            format!(
                "{} en {}",
                crate::helix::compact_number(*n),
                first.user_name
            )
        },
    );
    r.check(
        "Acerca de: datos del canal",
        helix.channel_info(id).await,
        |i| {
            let i = i.clone().unwrap_or_default();
            format!(
                "idioma «{}», {} etiquetas",
                i.broadcaster_language,
                i.tags.len()
            )
        },
    );
    r.check("Acerca de: equipo", helix.channel_teams(id).await, |t| {
        t.first()
            .map_or("sin equipo".into(), |t| t.team_display_name.clone())
    });
    let sample: Vec<&Stream> = top.iter().take(ABOUT_SAMPLE).collect();
    let mut with_schedule = Vec::new();
    let mut schedule_err = None;
    for s in &sample {
        match helix.schedule(&s.user_id).await {
            Ok(sch) if sch.segments.as_ref().is_some_and(|v| !v.is_empty()) => {
                with_schedule.push(s.user_login.clone())
            }
            Ok(_) => {}
            Err(e) => schedule_err = Some(e),
        }
    }
    let schedule = match schedule_err {
        Some(e) => Err(e),
        None => Ok(with_schedule),
    };
    r.check("Acerca de: horarios", schedule, |w| {
        format!(
            "{} de {} con horario: {}",
            w.len(),
            sample.len(),
            w.join(", ")
        )
    });
    let ids: Vec<String> = sample.iter().map(|s| s.user_id.clone()).collect();
    r.check(
        "Acerca de: enlaces en biografías",
        helix.users_by_id(&ids).await,
        |users| {
            let with_links: Vec<String> = users
                .iter()
                .filter(|u| !crate::channel_about::extract_links(&u.description).is_empty())
                .map(|u| u.login.clone())
                .collect();
            format!(
                "{} de {} con enlaces: {}",
                with_links.len(),
                users.len(),
                with_links.join(", ")
            )
        },
    );
}

async fn check_vods_and_clips(
    r: &mut Report,
    helix: &Helix,
    top: &[Stream],
    sl: Option<&Path>,
    opts: &StreamOpts,
    http: &reqwest::Client,
) {
    let mut vod = None;
    let mut clip = None;
    for stream in top.iter().take(MAX_CHANNELS_FOR_VODS) {
        if vod.is_none()
            && let Ok(list) = helix.videos(&stream.user_id).await
        {
            vod = list.into_iter().next();
        }
        if clip.is_none()
            && let Ok(list) = helix.clips(&stream.user_id).await
        {
            clip = list.into_iter().next();
        }
        if vod.is_some() && clip.is_some() {
            break;
        }
    }
    let Some(sl) = sl else {
        r.skip("VOD y clips", "falta Streamlink");
        return;
    };
    match vod {
        Some(v) => {
            let res = playable(sl, &streamlink::vod_url(&v.id), opts, http).await;
            r.check("VOD reproducible", res, |kind| {
                format!(
                    "«{}» de {} ({}) → {kind}",
                    short(&v.title),
                    v.user_login,
                    v.duration
                )
            });
        }
        None => r.skip(
            "VOD reproducible",
            "ningún canal popular tiene VOD públicos",
        ),
    }
    match clip {
        Some(c) => {
            let res = playable(sl, &c.url, opts, http).await;
            r.check("Clip reproducible", res, |kind| {
                format!("«{}» ({:.0} s) → {kind}", short(&c.title), c.duration)
            });
        }
        None => r.skip("Clip reproducible", "no se encontraron clips"),
    }
}

/// Resuelve la URL con Streamlink (como hace la app) y comprueba que sirve vídeo o una
/// lista HLS.
async fn playable(
    sl: &Path,
    url: &str,
    opts: &StreamOpts,
    http: &reqwest::Client,
) -> anyhow::Result<&'static str> {
    let media = streamlink::stream_url(sl, url, "worst", opts).await?;
    let resp = http
        .get(&media)
        .send()
        .await
        .context("descargar el vídeo")?
        .error_for_status()?;
    let mut body = resp;
    let mut head = Vec::new();
    while head.len() < 64 {
        match body.chunk().await? {
            Some(c) => head.extend_from_slice(&c),
            None => break,
        }
    }
    if head.starts_with(b"#EXTM3U") {
        Ok("lista HLS válida")
    } else if super::looks_like_video(&head) {
        Ok("vídeo descargable")
    } else {
        bail!("respuesta inesperada ({} bytes)", head.len())
    }
}

/// Entra en el chat del propio canal con la cuenta del usuario (sin escribir nada) y
/// espera el USERSTATE que Twitch sólo envía a usuarios identificados.
async fn authenticated_chat(
    rt: &tokio::runtime::Handle,
    session: &Session,
) -> anyhow::Result<String> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let cmd = chat::spawn(rt, move |ev| {
        let _ = tx.send(ev);
    });
    let creds = (session.login.clone(), session.access_token.clone());
    let _ = cmd.send(ChatCmd::Login(Some(creds)));
    let _ = cmd.send(ChatCmd::Join(session.login.clone()));
    let deadline = Instant::now() + Duration::from_secs(15);
    let result = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ChatEvent::UserState {
                channel, badges, ..
            })) if channel == session.login => {
                let names: Vec<String> = badges.into_iter().map(|(b, _)| b).collect();
                break Ok(if names.is_empty() {
                    "usuario".to_string()
                } else {
                    names.join(", ")
                });
            }
            Ok(Some(ChatEvent::Notice { text, .. })) if text.to_lowercase().contains("login") => {
                break Err(anyhow!(
                    "Twitch rechazó el inicio de sesión del chat: {text}"
                ));
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break Err(anyhow!("sin respuesta del chat en 15 s")),
        }
    };
    let _ = cmd.send(ChatCmd::Part(session.login.clone()));
    result
}

fn first_name(name: Option<&String>) -> &str {
    name.map_or("—", String::as_str)
}

fn short(text: &str) -> String {
    let mut out: String = text.chars().take(40).collect();
    if text.chars().count() > 40 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_with(scopes: &[&str]) -> Session {
        Session {
            client_id: "abcdefghijklmnopqrstuvwxyz0123".into(),
            access_token: "tok".into(),
            refresh_token: None,
            login: "tester".into(),
            user_id: "42".into(),
            scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn basic_session_without_moderation_is_ok() {
        let session = session_with(auth::BASE_SCOPES);
        assert!(missing_scopes(&session, None).is_ok());
        assert!(missing_scopes(&session, Some(false)).is_ok());
    }

    #[test]
    fn basic_session_with_moderation_enabled_fails_for_missing_mod_scopes() {
        let session = session_with(auth::BASE_SCOPES);
        let err = missing_scopes(&session, Some(true))
            .expect_err("con moderación activada debe exigir los permisos de moderación");
        let msg = err.to_string();
        for scope in auth::MOD_SCOPES {
            assert!(msg.contains(scope), "falta mencionar {scope} en: {msg}");
        }
    }

    #[test]
    fn full_session_with_moderation_is_ok() {
        let mut all: Vec<&str> = auth::BASE_SCOPES.to_vec();
        all.extend_from_slice(auth::MOD_SCOPES);
        let session = session_with(&all);
        assert!(missing_scopes(&session, Some(true)).is_ok());
        assert!(missing_scopes(&session, None).is_ok());
    }

    #[test]
    fn session_missing_basic_scope_fails() {
        let session = session_with(&["user:read:follows", "chat:read"]);
        let err = missing_scopes(&session, None).expect_err("debe fallar si falta chat:edit");
        assert!(err.to_string().contains("chat:edit"), "{err}");
    }
}
