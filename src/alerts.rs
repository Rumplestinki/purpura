//! Avisos inteligentes: decide qué notificaciones mostrar a partir de los cambios
//! en los canales seguidos (entra en directo, cambia de juego o de título).
//!
//! Lógica pura, sin E/S, para poder probarla.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub login: String,
    pub title: String,
    pub body: String,
}

/// Preferencias que afectan a los avisos.
pub struct AlertPrefs<'a> {
    pub notify_all_live: bool,
    pub muted_channels: &'a [String],
    pub rules: &'a [AlertRule],
}

/// Compara el estado anterior con el actual y devuelve los avisos a mostrar.
///
/// `previous == None` indica la primera consulta tras arrancar: no se avisa de nada para
/// no inundar al usuario con todos los canales que ya estaban en directo.
pub fn evaluate(
    previous: Option<&HashMap<String, LiveSnapshot>>,
    current: &[LiveSnapshot],
    prefs: &AlertPrefs<'_>,
) -> Vec<Alert> {
    let Some(previous) = previous else {
        return Vec::new();
    };
    let mut alerts = Vec::new();
    for live in current {
        let login = live.login.to_lowercase();
        let before = previous.get(&login);
        let rule_now = prefs.rules.iter().find(|r| r.matches(live));
        let rule_before = before.and_then(|b| prefs.rules.iter().find(|r| r.matches(b)));

        // Regla que empieza a cumplirse (al entrar en directo o al cambiar juego/título).
        if let Some(rule) = rule_now
            && rule_before.is_none()
        {
            alerts.push(Alert {
                login: login.clone(),
                title: format!("{} · {}", live.display_name, rule.describe()),
                body: summary(live),
            });
            continue;
        }

        let muted = prefs
            .muted_channels
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&login));
        if before.is_none() && prefs.notify_all_live && !muted {
            alerts.push(Alert {
                login,
                title: format!("{} está en directo", live.display_name),
                body: summary(live),
            });
        }
    }
    alerts
}

fn summary(live: &LiveSnapshot) -> String {
    if live.game.is_empty() {
        live.title.clone()
    } else {
        format!("{} — {}", live.game, live.title)
    }
}

/// Convierte la lista actual en el mapa que se usará como "estado anterior" la próxima vez.
pub fn index(current: &[LiveSnapshot]) -> HashMap<String, LiveSnapshot> {
    current
        .iter()
        .map(|l| (l.login.to_lowercase(), l.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(login: &str, game: &str, title: &str) -> LiveSnapshot {
        LiveSnapshot {
            login: login.into(),
            display_name: login.to_uppercase(),
            game: game.into(),
            title: title.into(),
        }
    }

    fn prefs<'a>(rules: &'a [AlertRule], muted: &'a [String], all: bool) -> AlertPrefs<'a> {
        AlertPrefs {
            notify_all_live: all,
            muted_channels: muted,
            rules,
        }
    }

    #[test]
    fn first_poll_never_alerts() {
        let now = vec![live("a", "Elden Ring", "hola")];
        assert!(evaluate(None, &now, &prefs(&[], &[], true)).is_empty());
    }

    #[test]
    fn going_live_alerts_when_notify_all() {
        let prev = HashMap::new();
        let now = vec![live("a", "Chess", "partida")];
        let alerts = evaluate(Some(&prev), &now, &prefs(&[], &[], true));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].login, "a");
        assert!(alerts[0].title.contains("está en directo"));
    }

    #[test]
    fn muted_channel_is_silent_unless_rule_matches() {
        let prev = HashMap::new();
        let now = vec![live("a", "Chess", "partida")];
        let muted = vec!["A".to_string()];
        assert!(evaluate(Some(&prev), &now, &prefs(&[], &muted, true)).is_empty());

        let rules = vec![AlertRule {
            enabled: true,
            game_contains: "chess".into(),
            ..Default::default()
        }];
        let alerts = evaluate(Some(&prev), &now, &prefs(&rules, &muted, true));
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].title.contains("juego contiene"));
    }

    #[test]
    fn game_change_triggers_rule_once() {
        let rules = vec![AlertRule {
            enabled: true,
            channel: "b".into(),
            game_contains: "elden".into(),
            ..Default::default()
        }];
        let p = prefs(&rules, &[], false);
        let before = index(&[live("b", "Just Chatting", "charla")]);
        let after = vec![live("b", "ELDEN RING", "jefe final")];
        let alerts = evaluate(Some(&before), &after, &p);
        assert_eq!(alerts.len(), 1);

        // Ya coincidía antes: no se repite.
        let again = evaluate(Some(&index(&after)), &after, &p);
        assert!(again.is_empty());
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
        let prev = HashMap::new();
        let now = vec![live("a", "Chess", "x")];
        assert!(evaluate(Some(&prev), &now, &prefs(&rules, &[], false)).is_empty());
    }

    #[test]
    fn title_rule_is_case_insensitive() {
        let rule = AlertRule {
            enabled: true,
            title_contains: "TORNEO".into(),
            ..Default::default()
        };
        assert!(rule.matches(&live("x", "", "Gran torneo final")));
        assert!(!rule.matches(&live("x", "", "charla")));
    }
}
