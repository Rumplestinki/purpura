//! Avisos de directos: decide qué notificaciones mostrar cuando un canal seguido
//! empieza un directo nuevo (una única vez por directo).
//!
//! Lógica pura, sin E/S, para poder probarla.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Tiempo sin ver un canal antes de olvidar su último directo conocido.
const PRUNE_AFTER: Duration = Duration::from_secs(12 * 3600);

/// Regla definida por el usuario. Los campos vacíos significan "cualquiera".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertRule {
    pub enabled: bool,
    /// Login del canal (minúsculas). Vacío = cualquier canal seguido.
    pub channel: String,
    /// Texto que debe contener el nombre del juego/categoría (sin distinguir mayúsculas).
    pub game_contains: String,
    /// Texto que debe contener el título del directo (sin distinguir mayúsculas).
    pub title_contains: String,
}

impl AlertRule {
    /// Una regla sin ningún criterio no se considera válida (sería igual a "avisar de todo").
    pub fn is_meaningful(&self) -> bool {
        !(self.channel.trim().is_empty()
            && self.game_contains.trim().is_empty()
            && self.title_contains.trim().is_empty())
    }

    pub fn matches(&self, live: &LiveSnapshot) -> bool {
        if !self.enabled || !self.is_meaningful() {
            return false;
        }
        let channel = self.channel.trim().to_lowercase();
        if !channel.is_empty() && channel != live.login.to_lowercase() {
            return false;
        }
        contains_ci(&live.game, &self.game_contains)
            && contains_ci(&live.title, &self.title_contains)
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.channel.trim().is_empty() {
            parts.push(format!("canal {}", self.channel.trim()));
        }
        if !self.game_contains.trim().is_empty() {
            parts.push(format!("juego contiene «{}»", self.game_contains.trim()));
        }
        if !self.title_contains.trim().is_empty() {
            parts.push(format!("título contiene «{}»", self.title_contains.trim()));
        }
        parts.join(", ")
    }
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    let needle = needle.trim();
    needle.is_empty() || haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Estado de un canal seguido que está en directo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSnapshot {
    pub login: String,
    pub display_name: String,
    pub game: String,
    pub title: String,
    pub started_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub login: String,
    pub title: String,
    pub body: String,
}

/// Preferencias que afectan a los avisos.
pub struct AlertPrefs<'a> {
    pub notifications: bool,
    pub notify_all_live: bool,
    pub muted_channels: &'a [String],
    pub rules: &'a [AlertRule],
}

#[derive(Debug)]
struct SeenStream {
    started_at: String,
    last_seen: Instant,
}

/// Seguimiento de directos ya vistos para avisar una única vez al empezar cada directo nuevo.
#[derive(Debug, Default)]
pub struct AlertState {
    seeded: bool,
    /// Último `started_at` conocido por canal (`login` en minúsculas) y cuándo se vio por última vez.
    known: HashMap<String, SeenStream>,
    /// Canales (`login` en minúsculas) presentes en la consulta inmediatamente anterior.
    /// Se usa como respaldo cuando `started_at` llega vacío.
    prev_present: HashSet<String>,
}

impl AlertState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reinicia el estado (por ejemplo, al cerrar sesión).
    pub fn reset(&mut self) {
        self.seeded = false;
        self.known.clear();
        self.prev_present.clear();
    }

    /// Actualiza el estado con la consulta actual y devuelve los avisos a mostrar.
    ///
    /// El primer sondeo tras arrancar o tras `reset` siembra el estado sin emitir avisos,
    /// para no inundar al usuario con todos los canales que ya estaban en directo.
    pub fn evaluate(
        &mut self,
        current: &[LiveSnapshot],
        prefs: &AlertPrefs<'_>,
        now: Instant,
    ) -> Vec<Alert> {
        let emit = self.seeded && prefs.notifications;
        self.seeded = true;

        let mut alerts = Vec::new();
        let mut next_present = HashSet::with_capacity(current.len());

        for live in current {
            let login = live.login.to_lowercase();
            if !next_present.insert(login.clone()) {
                continue;
            }
            let started_at = live.started_at.trim();
            let is_new = if started_at.is_empty() {
                !self.prev_present.contains(&login)
            } else {
                match self.known.get(&login) {
                    Some(prev) => prev.started_at != started_at,
                    None => !self.prev_present.contains(&login),
                }
            };

            if !started_at.is_empty() {
                self.known.insert(
                    login.clone(),
                    SeenStream {
                        started_at: started_at.to_string(),
                        last_seen: now,
                    },
                );
            } else if let Some(seen) = self.known.get_mut(&login) {
                seen.last_seen = now;
            }

            if !emit || !is_new {
                continue;
            }

            if let Some(rule) = prefs.rules.iter().find(|r| r.matches(live)) {
                alerts.push(Alert {
                    login,
                    title: format!("{} · {}", live.display_name, rule.describe()),
                    body: summary(live),
                });
                continue;
            }

            let muted = prefs
                .muted_channels
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&login));
            if prefs.notify_all_live && !muted {
                alerts.push(Alert {
                    login,
                    title: format!("{} está en directo", live.display_name),
                    body: summary(live),
                });
            }
        }

        self.known
            .retain(|_, seen| now.saturating_duration_since(seen.last_seen) <= PRUNE_AFTER);
        self.prev_present = next_present;
        alerts
    }
}

fn summary(live: &LiveSnapshot) -> String {
    if live.game.is_empty() {
        live.title.clone()
    } else {
        format!("{} — {}", live.game, live.title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(login: &str, game: &str, title: &str, started_at: &str) -> LiveSnapshot {
        LiveSnapshot {
            login: login.into(),
            display_name: login.to_uppercase(),
            game: game.into(),
            title: title.into(),
            started_at: started_at.into(),
        }
    }

    fn prefs<'a>(rules: &'a [AlertRule], muted: &'a [String], all: bool) -> AlertPrefs<'a> {
        AlertPrefs {
            notifications: true,
            notify_all_live: all,
            muted_channels: muted,
            rules,
        }
    }

    #[test]
    fn first_poll_never_alerts() {
        let mut state = AlertState::new();
        let t0 = Instant::now();
        let now = vec![live("a", "Elden Ring", "hola", "2026-01-01T10:00:00Z")];
        assert!(state.evaluate(&now, &prefs(&[], &[], true), t0).is_empty());
    }

    #[test]
    fn going_live_alerts_when_notify_all() {
        let mut state = AlertState::new();
        let t0 = Instant::now();
        assert!(state.evaluate(&[], &prefs(&[], &[], true), t0).is_empty());

        let now = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];
        let alerts = state.evaluate(&now, &prefs(&[], &[], true), t0 + Duration::from_secs(60));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].login, "a");
        assert!(alerts[0].title.contains("está en directo"));
    }

    #[test]
    fn muted_channel_is_silent_unless_rule_matches() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(60);
        let now = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];
        let muted = vec!["A".to_string()];

        let mut state_no_rule = AlertState::new();
        state_no_rule.evaluate(&[], &prefs(&[], &muted, true), t0);
        assert!(
            state_no_rule
                .evaluate(&now, &prefs(&[], &muted, true), t1)
                .is_empty()
        );

        let rules = vec![AlertRule {
            enabled: true,
            game_contains: "chess".into(),
            ..Default::default()
        }];
        let mut state_with_rule = AlertState::new();
        state_with_rule.evaluate(&[], &prefs(&rules, &muted, true), t0);
        let alerts = state_with_rule.evaluate(&now, &prefs(&rules, &muted, true), t1);
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].title.contains("juego contiene"));
    }

    #[test]
    fn title_change_does_not_alert() {
        let rules = vec![AlertRule {
            enabled: true,
            title_contains: "torneo".into(),
            ..Default::default()
        }];
        let p = prefs(&rules, &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();

        let before = vec![live("a", "Just Chatting", "charla", "2026-01-01T10:00:00Z")];
        assert!(state.evaluate(&before, &p, t0).is_empty());

        let after = vec![live(
            "a",
            "Just Chatting",
            "Gran TORNEO hoy",
            "2026-01-01T10:00:00Z",
        )];
        assert!(
            state
                .evaluate(&after, &p, t0 + Duration::from_secs(60))
                .is_empty()
        );
    }

    #[test]
    fn game_change_does_not_trigger_rule() {
        let rules = vec![AlertRule {
            enabled: true,
            channel: "b".into(),
            game_contains: "elden".into(),
            ..Default::default()
        }];
        let p = prefs(&rules, &[], false);
        let mut state = AlertState::new();
        let t0 = Instant::now();

        let before = vec![live("b", "Just Chatting", "charla", "2026-01-01T10:00:00Z")];
        assert!(state.evaluate(&before, &p, t0).is_empty());

        let after = vec![live(
            "b",
            "ELDEN RING",
            "jefe final",
            "2026-01-01T10:00:00Z",
        )];
        assert!(
            state
                .evaluate(&after, &p, t0 + Duration::from_secs(60))
                .is_empty()
        );
    }

    #[test]
    fn transient_absence_with_same_started_at_does_not_alert() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();
        let stream = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];

        // Primer sondeo: siembra el estado sin avisar.
        assert!(state.evaluate(&stream, &p, t0).is_empty());
        // Twitch omite temporalmente el canal en una consulta.
        assert!(
            state
                .evaluate(&[], &p, t0 + Duration::from_secs(60))
                .is_empty()
        );
        // Vuelve con el mismo started_at: no avisa.
        assert!(
            state
                .evaluate(&stream, &p, t0 + Duration::from_secs(120))
                .is_empty()
        );
    }

    #[test]
    fn new_started_at_alerts() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();

        let first = vec![live("a", "Chess", "mañana", "2026-01-01T10:00:00Z")];
        assert!(state.evaluate(&first, &p, t0).is_empty());

        // Falta en una consulta y vuelve con un nuevo directo (distinto started_at).
        assert!(
            state
                .evaluate(&[], &p, t0 + Duration::from_secs(60))
                .is_empty()
        );
        let second = vec![live("a", "Chess", "tarde", "2026-01-01T18:00:00Z")];
        let alerts = state.evaluate(&second, &p, t0 + Duration::from_secs(120));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].login, "a");

        // En la siguiente consulta con el mismo started_at nuevo ya no vuelve a avisar.
        assert!(
            state
                .evaluate(&second, &p, t0 + Duration::from_secs(180))
                .is_empty()
        );
    }

    #[test]
    fn empty_started_at_falls_back_to_previous_poll() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();

        let a = vec![live("a", "Chess", "partida", "")];
        // Primer sondeo: no avisa.
        assert!(state.evaluate(&a, &p, t0).is_empty());
        // Ya estaba en la consulta anterior: no avisa.
        assert!(
            state
                .evaluate(&a, &p, t0 + Duration::from_secs(60))
                .is_empty()
        );
        // Deja de aparecer.
        assert!(
            state
                .evaluate(&[], &p, t0 + Duration::from_secs(120))
                .is_empty()
        );
        // Reaparece sin started_at: no estaba en la consulta inmediatamente anterior, así que avisa.
        let alerts = state.evaluate(&a, &p, t0 + Duration::from_secs(180));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].login, "a");
    }

    #[test]
    fn empty_started_at_followed_by_non_empty_does_not_alert() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();

        // En la primera consulta llega sin started_at (queda en prev_present, pero no en known).
        let without_ts = vec![live("a", "Chess", "partida", "")];
        assert!(state.evaluate(&without_ts, &p, t0).is_empty());

        // En la siguiente ya llega con started_at: como ya estaba en prev_present, no avisa
        // y queda registrado en known.
        let with_ts = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];
        assert!(
            state
                .evaluate(&with_ts, &p, t0 + Duration::from_secs(60))
                .is_empty()
        );

        // Si falta una consulta y vuelve con el mismo started_at, sigue sin avisar.
        assert!(
            state
                .evaluate(&[], &p, t0 + Duration::from_secs(120))
                .is_empty()
        );
        assert!(
            state
                .evaluate(&with_ts, &p, t0 + Duration::from_secs(180))
                .is_empty()
        );
    }

    #[test]
    fn prunes_entries_unseen_for_more_than_12_hours() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();
        let stream = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];

        // Semilla inicial.
        assert!(state.evaluate(&stream, &p, t0).is_empty());

        // Exactamente 12 h sin verse: todavía NO se poda.
        let at_12h = t0 + Duration::from_secs(12 * 3600);
        assert!(state.evaluate(&[], &p, at_12h).is_empty());
        assert!(state.known.contains_key("a"));
        // Vuelve a verse a las 12 h exactas: no avisa y refresca last_seen a at_12h.
        assert!(state.evaluate(&stream, &p, at_12h).is_empty());

        // Más de 12 h después de at_12h sin verse: SÍ se poda.
        let after_12h = at_12h + Duration::from_secs(12 * 3600 + 1);
        assert!(state.evaluate(&[], &p, after_12h).is_empty());
        assert!(!state.known.contains_key("a"));

        // Al reaparecer tras la poda se trata como un directo nuevo.
        let alerts = state.evaluate(&stream, &p, after_12h + Duration::from_secs(60));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].login, "a");
    }

    #[test]
    fn same_started_at_after_more_than_12_hours_without_polls_does_not_alert() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();
        let stream = vec![live("a", "Chess", "maratón", "2026-01-01T10:00:00Z")];

        // Primer sondeo: siembra el estado sin avisar.
        assert!(state.evaluate(&stream, &p, t0).is_empty());

        // Pasan >12 h sin sondeos (p. ej. suspensión o corte de red) y el mismo directo sigue vivo.
        let after_12h = t0 + Duration::from_secs(12 * 3600 + 60);
        assert!(state.evaluate(&stream, &p, after_12h).is_empty());
        assert!(state.known.contains_key("a"));
    }

    #[test]
    fn reset_re_seeds_next_poll_without_alerting() {
        let p = prefs(&[], &[], true);
        let mut state = AlertState::new();
        let t0 = Instant::now();

        state.evaluate(&[], &p, t0);
        state.reset();

        let now = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];
        assert!(
            state
                .evaluate(&now, &p, t0 + Duration::from_secs(60))
                .is_empty()
        );
    }

    #[test]
    fn disabled_notifications_updates_state_without_alerting() {
        let rules = vec![AlertRule {
            enabled: true,
            game_contains: "chess".into(),
            ..Default::default()
        }];
        let mut p_off = prefs(&rules, &[], true);
        p_off.notifications = false;
        let p_on = prefs(&rules, &[], true);

        let mut state = AlertState::new();
        let t0 = Instant::now();
        // Semilla inicial vacía.
        assert!(state.evaluate(&[], &p_off, t0).is_empty());

        // Con notificaciones desactivadas entra en directo un canal: no devuelve avisos,
        // pero sí actualiza el estado.
        let stream = vec![live("a", "Chess", "partida", "2026-01-01T10:00:00Z")];
        assert!(
            state
                .evaluate(&stream, &p_off, t0 + Duration::from_secs(60))
                .is_empty()
        );

        // Al reactivar las notificaciones en la siguiente consulta, el directo ya conocido no avisa.
        assert!(
            state
                .evaluate(&stream, &p_on, t0 + Duration::from_secs(120))
                .is_empty()
        );

        // Un directo distinto con notificaciones activadas sí avisa.
        let next = vec![live("a", "Chess", "revancha", "2026-01-01T18:00:00Z")];
        let alerts = state.evaluate(&next, &p_on, t0 + Duration::from_secs(180));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].login, "a");
    }

    #[test]
    fn disabled_or_empty_rules_do_nothing() {
        let rules = vec![
            AlertRule {
                enabled: false,
                game_contains: "chess".into(),
                ..Default::default()
            },
            AlertRule {
                enabled: true,
                ..Default::default()
            },
        ];
        let mut state = AlertState::new();
        let t0 = Instant::now();
        state.evaluate(&[], &prefs(&rules, &[], false), t0);

        let now = vec![live("a", "Chess", "x", "2026-01-01T10:00:00Z")];
        assert!(
            state
                .evaluate(
                    &now,
                    &prefs(&rules, &[], false),
                    t0 + Duration::from_secs(60)
                )
                .is_empty()
        );
    }

    #[test]
    fn title_rule_is_case_insensitive() {
        let rule = AlertRule {
            enabled: true,
            title_contains: "TORNEO".into(),
            ..Default::default()
        };
        assert!(rule.matches(&live("x", "", "Gran torneo final", "2026-01-01T10:00:00Z")));
        assert!(!rule.matches(&live("x", "", "charla", "2026-01-01T10:00:00Z")));
    }
}
