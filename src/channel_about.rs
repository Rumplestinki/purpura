//! Sección «Acerca de» de un canal con lo que da la API oficial (Helix): biografía,
//! seguidores, horario, equipo, etiquetas y los enlaces que haya en la biografía.
//! Los paneles con imágenes de Twitch no están en Helix (sólo en su API privada), así que
//! no se muestran aquí: se abren en el navegador.

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, Timelike};

use crate::helix::{self, Helix};

/// Máximo de enlaces que se sacan de la biografía.
const MAX_LINKS: usize = 12;

#[derive(Debug, Clone)]
pub struct ChannelAbout {
    pub user: helix::User,
    pub followers: Option<u64>,
    pub info: helix::ChannelInfo,
    pub team: Option<String>,
    pub schedule: Vec<Upcoming>,
    /// Vacaciones anunciadas (inicio y fin ya con formato).
    pub vacation: Option<(String, String)>,
    pub links: Vec<Link>,
}

/// Directo previsto, con la fecha ya en hora local y en castellano.
#[derive(Debug, Clone, PartialEq)]
pub struct Upcoming {
    /// Inicio tal como lo da Twitch (RFC 3339), para los recordatorios.
    pub start: String,
    pub when: String,
    pub title: String,
    pub category: String,
    pub canceled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// Pide todo en paralelo. Sólo es obligatorio el usuario; el resto, si falla, se omite.
pub async fn fetch(h: &Helix, login: &str) -> anyhow::Result<ChannelAbout> {
    let user = h
        .users_by_login(&[login.to_string()])
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("el canal «{login}» no existe"))?;
    let id = user.id.clone();
    let (followers, info, schedule, teams) = tokio::join!(
        h.followers_total(&id),
        h.channel_info(&id),
        h.schedule(&id),
        h.channel_teams(&id)
    );
    for (what, err) in [
        ("seguidores", followers.as_ref().err()),
        ("canal", info.as_ref().err()),
        ("horario", schedule.as_ref().err()),
        ("equipo", teams.as_ref().err()),
    ] {
        if let Some(e) = err {
            log::warn!("acerca de {login} ({what}): {e:#}");
        }
    }
    let schedule = schedule.unwrap_or_default();
    let now = Local::now().naive_local();
    let upcoming = schedule
        .segments
        .unwrap_or_default()
        .iter()
        .filter_map(|s| upcoming(s, now))
        .collect();
    let vacation = schedule.vacation.and_then(|v| {
        Some((
            short_date(local_time(&v.start_time)?.date()),
            short_date(local_time(&v.end_time)?.date()),
        ))
    });
    Ok(ChannelAbout {
        links: extract_links(&user.description),
        user,
        followers: followers.ok(),
        info: info.ok().flatten().unwrap_or_default(),
        team: teams
            .ok()
            .and_then(|t| t.into_iter().next())
            .map(|t| t.team_display_name)
            .filter(|t| !t.is_empty()),
        schedule: upcoming,
        vacation,
    })
}

fn upcoming(s: &helix::ScheduleSegment, now: NaiveDateTime) -> Option<Upcoming> {
    Some(Upcoming {
        start: s.start_time.clone(),
        when: when_label(local_time(&s.start_time)?, now),
        title: s.title.clone(),
        category: s
            .category
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_default(),
        canceled: s.canceled_until.is_some(),
    })
}

fn local_time(rfc3339: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|t| t.with_timezone(&Local).naive_local())
}

const WEEKDAYS: [&str; 7] = ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"];
const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic",
];
const MONTHS_LONG: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];

fn short_date(d: NaiveDate) -> String {
    format!(
        "{} {} {}",
        WEEKDAYS[d.weekday().num_days_from_monday() as usize],
        d.day(),
        MONTHS[d.month0() as usize]
    )
}

/// «hoy · 20:00», «mañana · 20:00» o «mié 10 dic · 20:00». Twitch también devuelve los que
/// ya empezaron y no han terminado (eventos de varios días): «en curso · desde ayer 22:00».
pub fn when_label(start: NaiveDateTime, now: NaiveDateTime) -> String {
    let day = match (start.date() - now.date()).num_days() {
        -1 => "ayer".to_string(),
        0 => "hoy".to_string(),
        1 => "mañana".to_string(),
        _ => short_date(start.date()),
    };
    let time = format!("{:02}:{:02}", start.hour(), start.minute());
    if start <= now {
        format!("en curso · desde {day} {time}")
    } else {
        format!("{day} · {time}")
    }
}

/// «En Twitch desde junio de 2015».
pub fn since_label(created_at: &str) -> Option<String> {
    let d = DateTime::parse_from_rfc3339(created_at).ok()?;
    Some(format!(
        "En Twitch desde {} de {}",
        MONTHS_LONG[d.month0() as usize],
        d.year()
    ))
}

pub fn broadcaster_label(kind: &str) -> Option<&'static str> {
    match kind {
        "partner" => Some("Partner"),
        "affiliate" => Some("Afiliado"),
        _ => None,
    }
}

pub fn language_name(code: &str) -> String {
    let name = match code {
        "es" => "Español",
        "en" => "Inglés",
        "pt" => "Portugués",
        "fr" => "Francés",
        "de" => "Alemán",
        "it" => "Italiano",
        "ja" => "Japonés",
        "ko" => "Coreano",
        "zh" => "Chino",
        "ru" => "Ruso",
        "ca" => "Catalán",
        "other" => "Otro idioma",
        "" => return String::new(),
        other => return other.to_uppercase(),
    };
    name.to_string()
}

/// Avisos de contenido que pone el propio canal.
pub fn content_label(id: &str) -> &str {
    match id {
        "ProfanityVulgarity" => "Lenguaje malsonante",
        "Gambling" => "Apuestas",
        "DrugsIntoxication" => "Drogas o alcohol",
        "SexualThemes" => "Temas sexuales",
        "ViolentGraphic" => "Violencia explícita",
        "DebatedSocialIssuesAndPolitics" => "Política y temas sociales",
        "MatureGame" => "Juego para adultos",
        other => other,
    }
}

/// Dominios que se reconocen aunque se escriban sin «https://».
const KNOWN_SITES: [(&str, &str); 16] = [
    ("instagram.com", "Instagram"),
    ("x.com", "X"),
    ("twitter.com", "X"),
    ("youtube.com", "YouTube"),
    ("youtu.be", "YouTube"),
    ("tiktok.com", "TikTok"),
    ("discord.gg", "Discord"),
    ("discord.com", "Discord"),
    ("kick.com", "Kick"),
    ("facebook.com", "Facebook"),
    ("threads.net", "Threads"),
    ("linktr.ee", "Linktree"),
    ("twitch.tv", "Twitch"),
    ("bsky.app", "Bluesky"),
    ("throne.com", "Throne"),
    ("streamelements.com", "StreamElements"),
];

fn site_name(host: &str) -> Option<&'static str> {
    KNOWN_SITES
        .iter()
        .find(|(domain, _)| host == *domain || host.ends_with(&format!(".{domain}")))
        .map(|(_, name)| *name)
}

/// Enlaces de la biografía: con «http(s)://», con «www.» o de redes conocidas escritas sin
/// esquema («instagram.com/usuario»). Sólo se aceptan http y https.
pub fn extract_links(text: &str) -> Vec<Link> {
    let mut out: Vec<Link> = Vec::new();
    let separators = |c: char| c.is_whitespace() || matches!(c, '|' | '•' | '·' | ',' | '(' | ')');
    for word in text.split(separators) {
        let word = word.trim_matches(|c: char| {
            matches!(
                c,
                '.' | ':' | ';' | '!' | '?' | '"' | '\'' | '«' | '»' | '[' | ']' | '<' | '>'
            )
        });
        let Some(link) = to_link(word) else { continue };
        if out.len() < MAX_LINKS && !out.iter().any(|l| l.url == link.url) {
            out.push(link);
        }
    }
    out
}

fn to_link(word: &str) -> Option<Link> {
    let lower = word.to_ascii_lowercase();
    let candidate = if lower.starts_with("https://") || lower.starts_with("http://") {
        word.to_string()
    } else if lower.starts_with("www.") {
        format!("https://{word}")
    } else {
        let host = lower.split('/').next().unwrap_or("");
        site_name(host)?;
        // Un dominio suelto («x.com») no es un enlace a un perfil.
        if !word.contains('/') {
            return None;
        }
        format!("https://{word}")
    };
    let url = reqwest::Url::parse(&candidate).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_start_matches("www.").to_string();
    if !host.contains('.') {
        return None;
    }
    let label = site_name(&host).map_or(host.clone(), str::to_string);
    Some(Link {
        label,
        url: url.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(text: &str) -> Vec<(String, String)> {
        extract_links(text)
            .into_iter()
            .map(|l| (l.label, l.url))
            .collect()
    }

    #[test]
    fn finds_links_with_and_without_scheme() {
        let found = labels(
            "Streamer. Redes: instagram.com/alguien | https://x.com/alguien, \
             (www.mi-web.es) y discord.gg/abc123.",
        );
        assert_eq!(
            found,
            vec![
                ("Instagram".into(), "https://instagram.com/alguien".into()),
                ("X".into(), "https://x.com/alguien".into()),
                ("mi-web.es".into(), "https://www.mi-web.es/".into()),
                ("Discord".into(), "https://discord.gg/abc123".into()),
            ]
        );
    }

    #[test]
    fn ignores_non_web_schemes_bare_domains_and_duplicates() {
        assert!(labels("javascript:alert(1) file:///C:/x ftp://a.b/c").is_empty());
        assert!(labels("sígueme en x.com o en youtube.com").is_empty());
        let dup = labels("https://youtube.com/@a https://youtube.com/@a");
        assert_eq!(dup.len(), 1);
        assert_eq!(dup[0].0, "YouTube");
    }

    #[test]
    fn subdomains_of_known_sites_get_their_name() {
        let found = labels("https://m.youtube.com/@canal y https://vm.tiktok.com/xyz");
        let names: Vec<&str> = found.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(names, vec!["YouTube", "TikTok"]);
    }

    #[test]
    fn schedule_dates_are_relative_to_now() {
        let at = |d: u32, h: u32| {
            NaiveDate::from_ymd_opt(2026, 12, d)
                .unwrap()
                .and_hms_opt(h, 5, 0)
                .unwrap()
        };
        let now = at(3, 12);
        assert_eq!(when_label(at(3, 20), now), "hoy · 20:05");
        assert_eq!(when_label(at(4, 9), now), "mañana · 09:05");
        assert_eq!(when_label(at(10, 18), now), "jue 10 dic · 18:05");
        // Ya empezados y sin terminar.
        assert_eq!(when_label(at(2, 22), now), "en curso · desde ayer 22:05");
        assert_eq!(when_label(at(3, 10), now), "en curso · desde hoy 10:05");
    }

    #[test]
    fn labels_in_spanish() {
        assert_eq!(
            since_label("2015-06-12T10:00:00Z").as_deref(),
            Some("En Twitch desde junio de 2015")
        );
        assert_eq!(since_label("no es fecha"), None);
        assert_eq!(language_name("es"), "Español");
        assert_eq!(language_name("sv"), "SV");
        assert_eq!(content_label("Gambling"), "Apuestas");
        assert_eq!(broadcaster_label("affiliate"), Some("Afiliado"));
        assert_eq!(broadcaster_label(""), None);
    }
}
