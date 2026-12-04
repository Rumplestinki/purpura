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

fn seven_to_map(emotes: Vec<SevenEmote>) -> EmoteMap {
    emotes
        .into_iter()
        .filter_map(|e| {
            let data = e.data?;
            let file = ["1x.webp", "1x.gif", "1x.png"]
                .into_iter()
                .find(|want| data.host.files.iter().any(|f| f.name == *want))
                .unwrap_or("1x.webp");
            let base = if data.host.url.starts_with("//") {
                format!("https:{}", data.host.url)
            } else {
                data.host.url.clone()
            };
            Some((
                e.name.clone(),
                EmoteInfo {
                    code: e.name,
                    url: format!("{base}/{file}"),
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
        .map(|e| {
            (
                e.code.clone(),
                EmoteInfo {
                    url: format!("https://cdn.betterttv.net/emote/{}/1x", e.id),
                    code: e.code,
                    provider: Provider::Bttv,
                    zero_width: false,
                },
            )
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
            let url = e.images.get("1x").cloned().flatten()?;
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
}
