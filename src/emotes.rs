//! Emotes de terceros (7TV, BTTV y FFZ) a partir de sus APIs públicas.

use std::collections::HashMap;

use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    SevenTv,
    Bttv,
    Ffz,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::SevenTv => "7TV",
            Provider::Bttv => "BTTV",
            Provider::Ffz => "FFZ",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EmoteInfo {
    pub code: String,
    pub url: String,
    pub provider: Provider,
    /// Emotes "zero-width" de 7TV, pensados para superponerse al anterior.
    pub zero_width: bool,
}

pub type EmoteMap = HashMap<String, EmoteInfo>;

pub fn twitch_emote_url(id: &str) -> String {
    format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/1.0")
}

// ------------------------------------------------------------------ 7TV

#[derive(Deserialize)]
struct SevenSet {
    #[serde(default)]
    emotes: Vec<SevenEmote>,
}

#[derive(Deserialize)]
struct SevenUser {
    emote_set: Option<SevenSet>,
}

#[derive(Deserialize)]
struct SevenEmote {
    name: String,
    data: Option<SevenData>,
}

#[derive(Deserialize)]
struct SevenData {
    #[serde(default)]
    flags: u32,
    host: SevenHost,
}

#[derive(Deserialize)]
struct SevenHost {
    url: String,
    #[serde(default)]
    files: Vec<SevenFile>,
}

#[derive(Deserialize)]
struct SevenFile {
    name: String,
}

const SEVEN_ZERO_WIDTH: u32 = 1 << 8;

/// Normaliza una URL de emote (convirtiendo `//host/...` en `https://host/...`) y exige
/// esquema `https://` válido, con host no vacío y sin credenciales ni caracteres de control.
fn normalize_https_url(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.trim() != raw || raw.chars().any(char::is_control) {
        return None;
    }
    let candidate = if let Some(rest) = raw.strip_prefix("//") {
        // Evita que `///ruta` se interprete como `https:///ruta` con host falso.
        if rest.starts_with('/') {
            return None;
        }
        format!("https://{rest}")
    } else {
        raw.to_string()
    };
    let (scheme, after_scheme) = candidate.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") || after_scheme.starts_with('/') {
        return None;
    }
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('\\') || authority.contains('@') {
        return None;
    }
    let url = reqwest::Url::parse(&candidate).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none_or(str::is_empty)
    {
        return None;
    }
    Some(url.into())
}

fn seven_to_map(emotes: Vec<SevenEmote>) -> EmoteMap {
    emotes
        .into_iter()
        .filter_map(|e| {
            let data = e.data?;
            let file = ["1x.webp", "1x.gif", "1x.png"]
                .into_iter()
                .find(|want| data.host.files.iter().any(|f| f.name == *want))
                .unwrap_or("1x.webp");
            let base = normalize_https_url(&data.host.url)?;
            let url = normalize_https_url(&format!("{}/{file}", base.trim_end_matches('/')))?;
            Some((
                e.name.clone(),
                EmoteInfo {
                    code: e.name,
                    url,
                    provider: Provider::SevenTv,
                    zero_width: data.flags & SEVEN_ZERO_WIDTH != 0,
                },
            ))
        })
        .collect()
}

// ------------------------------------------------------------------ BTTV y FFZ (vía caché de BTTV)

#[derive(Deserialize)]
struct BttvEmote {
    id: String,
    code: String,
}

#[derive(Deserialize)]
struct BttvUser {
    #[serde(default, rename = "channelEmotes")]
    channel_emotes: Vec<BttvEmote>,
    #[serde(default, rename = "sharedEmotes")]
    shared_emotes: Vec<BttvEmote>,
}

fn bttv_to_map(emotes: Vec<BttvEmote>) -> EmoteMap {
    emotes
        .into_iter()
        .filter_map(|e| {
            if e.id.is_empty()
                || e.id == "."
                || e.id == ".."
                || e.id.contains(['/', '\\', '?', '#'])
            {
                return None;
            }
            let url = normalize_https_url(&format!("https://cdn.betterttv.net/emote/{}/1x", e.id))?;
            Some((
                e.code.clone(),
                EmoteInfo {
                    url,
                    code: e.code,
                    provider: Provider::Bttv,
                    zero_width: false,
                },
            ))
        })
        .collect()
}

#[derive(Deserialize)]
struct FfzEmote {
    code: String,
    images: HashMap<String, Option<String>>,
}

fn ffz_to_map(emotes: Vec<FfzEmote>) -> EmoteMap {
    emotes
        .into_iter()
        .filter_map(|e| {
            let raw = e.images.get("1x").cloned().flatten()?;
            let url = normalize_https_url(&raw)?;
            Some((
                e.code.clone(),
                EmoteInfo {
                    code: e.code,
                    url,
                    provider: Provider::Ffz,
                    zero_width: false,
                },
            ))
        })
        .collect()
}

async fn get_json<T: for<'de> Deserialize<'de>>(
    http: &reqwest::Client,
    url: &str,
) -> anyhow::Result<Option<T>> {
    let resp = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let resp = resp
        .error_for_status()
        .with_context(|| format!("GET {url}"))?;
    Ok(Some(
        resp.json()
            .await
            .with_context(|| format!("JSON de {url}"))?,
    ))
}

/// Une varios mapas: los primeros tienen prioridad.
fn merge(maps: Vec<EmoteMap>) -> EmoteMap {
    let mut out = EmoteMap::new();
    for map in maps.into_iter().rev() {
        out.extend(map);
    }
    out
}

/// Emotes globales de los tres proveedores. Los fallos de un proveedor no afectan al resto.
pub async fn fetch_global(http: &reqwest::Client) -> EmoteMap {
    let (seven, bttv, ffz) = tokio::join!(
        get_json::<SevenSet>(http, "https://7tv.io/v3/emote-sets/global"),
        get_json::<Vec<BttvEmote>>(http, "https://api.betterttv.net/3/cached/emotes/global"),
        get_json::<Vec<FfzEmote>>(
            http,
            "https://api.betterttv.net/3/cached/frankerfacez/emotes/global"
        ),
    );
    let seven = log_err("7TV global", seven)
        .flatten()
        .map(|s| seven_to_map(s.emotes));
    let bttv = log_err("BTTV global", bttv).flatten().map(bttv_to_map);
    let ffz = log_err("FFZ global", ffz).flatten().map(ffz_to_map);
    merge(vec![
        seven.unwrap_or_default(),
        bttv.unwrap_or_default(),
        ffz.unwrap_or_default(),
    ])
}

/// Emotes de un canal concreto (por id de Twitch).
pub async fn fetch_channel(http: &reqwest::Client, room_id: &str) -> EmoteMap {
    let seven_url = format!("https://7tv.io/v3/users/twitch/{room_id}");
    let bttv_url = format!("https://api.betterttv.net/3/cached/users/twitch/{room_id}");
    let ffz_url = format!("https://api.betterttv.net/3/cached/frankerfacez/users/twitch/{room_id}");
    let (seven, bttv, ffz) = tokio::join!(
        get_json::<SevenUser>(http, &seven_url),
        get_json::<BttvUser>(http, &bttv_url),
        get_json::<Vec<FfzEmote>>(http, &ffz_url),
    );
    let seven = log_err("7TV canal", seven)
        .flatten()
        .and_then(|u| u.emote_set)
        .map(|s| seven_to_map(s.emotes));
    let bttv = log_err("BTTV canal", bttv).flatten().map(|u| {
        let mut all = u.channel_emotes;
        all.extend(u.shared_emotes);
        bttv_to_map(all)
    });
    let ffz = log_err("FFZ canal", ffz).flatten().map(ffz_to_map);
    merge(vec![
        seven.unwrap_or_default(),
        bttv.unwrap_or_default(),
        ffz.unwrap_or_default(),
    ])
}

fn log_err<T>(what: &str, r: anyhow::Result<T>) -> Option<T> {
    r.map_err(|e| log::warn!("{what}: {e:#}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_prefers_webp_and_marks_zero_width() {
        let json = r#"{"emotes":[{"name":"RainTime","data":{"flags":256,"host":{"url":"//cdn.7tv.app/emote/X","files":[{"name":"1x.avif"},{"name":"1x.webp"}]}}},
                                {"name":"Static","data":{"flags":0,"host":{"url":"//cdn.7tv.app/emote/Y","files":[{"name":"1x.png"}]}}}]}"#;
        let set: SevenSet = serde_json::from_str(json).expect("json 7tv");
        let map = seven_to_map(set.emotes);
        let rain = &map["RainTime"];
        assert_eq!(rain.url, "https://cdn.7tv.app/emote/X/1x.webp");
        assert!(rain.zero_width);
        assert_eq!(map["Static"].url, "https://cdn.7tv.app/emote/Y/1x.png");
        assert!(!map["Static"].zero_width);
    }

    #[test]
    fn bttv_and_ffz_parse() {
        let bttv: Vec<BttvEmote> =
            serde_json::from_str(r#"[{"id":"abc","code":"catJAM","imageType":"gif"}]"#)
                .expect("bttv");
        let map = bttv_to_map(bttv);
        assert_eq!(map["catJAM"].url, "https://cdn.betterttv.net/emote/abc/1x");

        let ffz: Vec<FfzEmote> = serde_json::from_str(
            r#"[{"id":9,"code":"ZrehplaR","images":{"1x":"https://cdn.betterttv.net/frankerfacez_emote/9/1","2x":null}}]"#,
        )
        .expect("ffz");
        assert_eq!(ffz_to_map(ffz)["ZrehplaR"].provider, Provider::Ffz);
    }

    #[test]
    fn merge_priority_first_wins() {
        let mut a = EmoteMap::new();
        a.insert(
            "x".into(),
            EmoteInfo {
                code: "x".into(),
                url: "a".into(),
                provider: Provider::SevenTv,
                zero_width: false,
            },
        );
        let mut b = EmoteMap::new();
        b.insert(
            "x".into(),
            EmoteInfo {
                code: "x".into(),
                url: "b".into(),
                provider: Provider::Bttv,
                zero_width: false,
            },
        );
        assert_eq!(merge(vec![a, b])["x"].url, "a");
    }

    #[test]
    fn seven_normalizes_scheme_relative_and_rejects_unsafe_urls() {
        let json = r#"{"emotes":[
            {"name":"ProtoRel","data":{"flags":0,"host":{"url":"//cdn.7tv.app/emote/1","files":[{"name":"1x.webp"}]}}},
            {"name":"HttpsOk","data":{"flags":0,"host":{"url":"https://cdn.7tv.app/emote/2","files":[{"name":"1x.png"}]}}},
            {"name":"HttpBad","data":{"flags":0,"host":{"url":"http://cdn.7tv.app/emote/3","files":[{"name":"1x.webp"}]}}},
            {"name":"FileBad","data":{"flags":0,"host":{"url":"file:///etc/passwd","files":[{"name":"1x.webp"}]}}},
            {"name":"JsBad","data":{"flags":0,"host":{"url":"javascript:alert(1)","files":[{"name":"1x.webp"}]}}},
            {"name":"RelBad","data":{"flags":0,"host":{"url":"/emote/4","files":[{"name":"1x.webp"}]}}},
            {"name":"TripleSlash","data":{"flags":0,"host":{"url":"///cdn.7tv.app/emote/5","files":[{"name":"1x.webp"}]}}},
            {"name":"Malformed","data":{"flags":0,"host":{"url":"https://","files":[{"name":"1x.webp"}]}}},
            {"name":"UserInfo","data":{"flags":0,"host":{"url":"https://user:pass@cdn.7tv.app/emote/6","files":[{"name":"1x.webp"}]}}}
        ]}"#;
        let set: SevenSet = serde_json::from_str(json).expect("json 7tv");
        let map = seven_to_map(set.emotes);
        assert_eq!(map["ProtoRel"].url, "https://cdn.7tv.app/emote/1/1x.webp");
        assert_eq!(map["HttpsOk"].url, "https://cdn.7tv.app/emote/2/1x.png");
        for bad in [
            "HttpBad",
            "FileBad",
            "JsBad",
            "RelBad",
            "TripleSlash",
            "Malformed",
            "UserInfo",
        ] {
            assert!(
                !map.contains_key(bad),
                "se esperaba descartar {bad}, pero quedó {:?}",
                map.get(bad)
            );
        }
    }

    #[test]
    fn ffz_normalizes_scheme_relative_and_rejects_unsafe_urls() {
        let json = r#"[
            {"code":"ProtoRel","images":{"1x":"//cdn.frankerfacez.com/emote/1/1"}},
            {"code":"HttpsOk","images":{"1x":"https://cdn.frankerfacez.com/emote/2/1"}},
            {"code":"HttpBad","images":{"1x":"http://cdn.frankerfacez.com/emote/3/1"}},
            {"code":"FileBad","images":{"1x":"file:///C:/Windows/win.ini"}},
            {"code":"JsBad","images":{"1x":"javascript:alert(1)"}},
            {"code":"RelBad","images":{"1x":"emote/4/1"}},
            {"code":"Empty","images":{"1x":""}}
        ]"#;
        let ffz: Vec<FfzEmote> = serde_json::from_str(json).expect("json ffz");
        let map = ffz_to_map(ffz);
        assert_eq!(
            map["ProtoRel"].url,
            "https://cdn.frankerfacez.com/emote/1/1"
        );
        assert_eq!(map["HttpsOk"].url, "https://cdn.frankerfacez.com/emote/2/1");
        for bad in ["HttpBad", "FileBad", "JsBad", "RelBad", "Empty"] {
            assert!(
                !map.contains_key(bad),
                "se esperaba descartar {bad}, pero quedó {:?}",
                map.get(bad)
            );
        }
    }

    #[test]
    fn bttv_rejects_invalid_ids() {
        let json = r#"[
            {"id":"5f1a2b3c","code":"Valid"},
            {"id":"","code":"Empty"},
            {"id":"../evil","code":"Traversal"},
            {"id":"a/b","code":"Slash"},
            {"id":"a?x=1","code":"Query"},
            {"id":"a#frag","code":"Frag"}
        ]"#;
        let bttv: Vec<BttvEmote> = serde_json::from_str(json).expect("json bttv");
        let map = bttv_to_map(bttv);
        assert_eq!(
            map["Valid"].url,
            "https://cdn.betterttv.net/emote/5f1a2b3c/1x"
        );
        for bad in ["Empty", "Traversal", "Slash", "Query", "Frag"] {
            assert!(
                !map.contains_key(bad),
                "se esperaba descartar {bad}, pero quedó {:?}",
                map.get(bad)
            );
        }
    }

    #[test]
    fn normalize_https_url_is_idempotent_and_strictly_https() {
        let prefixes = [
            "",
            "//",
            "///",
            "https://",
            "HTTPS://",
            "http://",
            "file:///",
            "javascript:",
            "ftp://",
            " ",
        ];
        let bodies = [
            "",
            "cdn.7tv.app/emote/1/1x.webp",
            "cdn.frankerfacez.com/emote/9/1",
            "user:pass@cdn.7tv.app/emote/1",
            r"cdn.7tv.app\evil/1",
            "cdn.7tv.app/a\nb",
        ];
        for prefix in prefixes {
            for body in bodies {
                let raw = format!("{prefix}{body}");
                if let Some(norm) = normalize_https_url(&raw) {
                    assert!(norm.starts_with("https://"), "no es https: {norm}");
                    assert_eq!(
                        normalize_https_url(&norm).as_deref(),
                        Some(norm.as_str()),
                        "no es idempotente para {raw}"
                    );
                }
            }
        }
    }
}
