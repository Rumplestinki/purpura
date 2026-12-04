//! Recordatorios de directos programados («avísame»): se guardan en la configuración y,
//! al llegar la hora, se muestra un aviso que abre el directo.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Pasado este margen tras la hora prevista, un recordatorio ya no se muestra (la app
/// estaba cerrada a esa hora) y se descarta.
const STALE_AFTER: Duration = Duration::hours(2);
/// Máximo de recordatorios guardados.
pub const MAX_REMINDERS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reminder {
    pub login: String,
    pub display: String,
    /// Inicio previsto (RFC 3339, como lo da Twitch).
    pub start: String,
    pub title: String,
}

impl Reminder {
    pub fn matches(&self, login: &str, start: &str) -> bool {
        self.login == login && self.start == start
    }
}

/// Separa los recordatorios que toca mostrar ya de los que siguen pendientes. Los que
/// llevan demasiado tiempo vencidos, o tienen una fecha ilegible, se descartan.
pub fn split_due(list: &[Reminder], now: DateTime<Utc>) -> (Vec<Reminder>, Vec<Reminder>) {
    let mut due = Vec::new();
    let mut keep = Vec::new();
    for r in list {
        let Ok(start) = DateTime::parse_from_rfc3339(&r.start) else {
            continue;
        };
        let start = start.with_timezone(&Utc);
        if now < start {
            keep.push(r.clone());
        } else if now - start < STALE_AFTER {
            due.push(r.clone());
        }
    }
    (due, keep)
}

/// Pone o quita el recordatorio; devuelve `true` si queda puesto.
pub fn toggle(list: &mut Vec<Reminder>, r: Reminder) -> bool {
    if let Some(pos) = list.iter().position(|x| x.matches(&r.login, &r.start)) {
        list.remove(pos);
        return false;
    }
    list.push(r);
    if list.len() > MAX_REMINDERS {
        list.remove(0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rem(start: &str) -> Reminder {
        Reminder {
            login: "ibai".into(),
            display: "Ibai".into(),
            start: start.into(),
            title: "Velada".into(),
        }
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn fires_at_start_time_and_drops_stale_or_broken_ones() {
        let list = vec![
            rem("2026-12-03T20:00:00Z"),
            rem("2026-12-03T21:00:00Z"),
            rem("2026-12-03T15:00:00Z"),
            rem("no es una fecha"),
        ];
        let (due, keep) = split_due(&list, at("2026-12-03T20:00:30Z"));
        assert_eq!(due, vec![rem("2026-12-03T20:00:00Z")]);
        assert_eq!(keep, vec![rem("2026-12-03T21:00:00Z")]);
    }

    #[test]
    fn toggle_adds_then_removes() {
        let mut list = Vec::new();
        assert!(toggle(&mut list, rem("2026-12-03T20:00:00Z")));
        assert_eq!(list.len(), 1);
        assert!(!toggle(&mut list, rem("2026-12-03T20:00:00Z")));
        assert!(list.is_empty());
        for i in 0..=MAX_REMINDERS {
            toggle(
                &mut list,
                rem(&format!("2026-12-{:02}T20:00:00Z", i % 28 + 1)),
            );
            list.last_mut().unwrap().title = format!("{i}");
        }
        assert!(list.len() <= MAX_REMINDERS);
    }
}
