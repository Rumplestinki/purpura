//! Pausas publicitarias de Twitch. Streamlink descarta los anuncios y deja la salida parada
//! mientras duran: aquí se reconocen las líneas que registra y se lleva la cuenta atrás.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Margen sobre la duración anunciada: pasado, la pausa se da por terminada aunque no haya
/// llegado el aviso de reanudación.
const EXPIRY_GRACE: Duration = Duration::from_secs(30);
/// Tope de una pausa de duración desconocida (el bloque de anuncios más largo de Twitch).
const UNKNOWN_LIMIT: Duration = Duration::from_secs(180);
/// Cuánto debe avanzar el vídeo desde donde se congeló para saber que vuelven a llegar datos
/// (más que lo que quede suelto en el búfer).
const RESUME_ADVANCE_SECS: f64 = 3.0;

/// Lo que dice una línea de Streamlink sobre los anuncios.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdLine {
    /// El directo empieza con anuncios: no sale nada hasta que acaben.
    Preroll,
    /// Bloque de anuncios de tantos segundos.
    Detected(u32),
    /// Streamlink deja de mandar datos.
    Paused,
    Resumed,
}

/// Cuánto falta para volver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Countdown {
    Unknown,
    /// Segundos que faltan y cuánto tarda en cambiar ese número.
    In {
        secs: u32,
        next: Duration,
    },
    /// Ya ha pasado la duración anunciada.
    Soon,
}

/// Estado de los anuncios de un proceso de Streamlink.
#[derive(Debug, Default)]
pub struct AdState {
    /// Cuándo se detectó el bloque y cuántos segundos dura.
    detected: Option<(Instant, u32)>,
    /// Desde cuándo está parada la salida (`None` = no hay pausa).
    paused_at: Option<Instant>,
    /// Posición de vídeo más avanzada a la que se ha visto congelado durante la pausa.
    stalled_pos: Option<f64>,
}

/// Estado compartido entre la tarea que lee a Streamlink y la interfaz.
pub type AdWatch = Arc<Mutex<AdState>>;

/// Reconoce las líneas de anuncios de Streamlink; si el texto cambia, no pasa nada.
pub fn parse_line(line: &str) -> Option<AdLine> {
    if line.contains("Waiting for pre-roll ads to finish") {
        return Some(AdLine::Preroll);
    }
    if line.contains("Filtering out segments and pausing stream output") {
        return Some(AdLine::Paused);
    }
    if line.contains("Resuming stream output") {
        return Some(AdLine::Resumed);
    }
    let (_, rest) = line.split_once("Detected advertisement break of ")?;
    let (number, unit) = rest.split_once(' ')?;
    if !unit.starts_with("second") {
        return None;
    }
    number.parse().ok().map(AdLine::Detected)
}

impl AdState {
    pub fn apply(&mut self, line: AdLine, now: Instant) {
        // Una pausa caducada (sin su reanudación) no contamina la siguiente.
        if self.paused_at.is_some() && self.expired(now) {
            *self = Self::default();
        }
        match line {
            AdLine::Detected(secs) => self.detected = Some((now, secs)),
            AdLine::Preroll | AdLine::Paused => {
                if self.paused_at.is_none() {
                    if self.expired(now) {
                        self.detected = None;
                    }
                    self.paused_at = Some(now);
                    self.stalled_pos = None;
                }
            }
            AdLine::Resumed => *self = Self::default(),
        }
    }

    /// Red de seguridad por si no llega la reanudación: si el vídeo, tras congelarse, avanza,
    /// la pausa ha terminado. `stalled` = mpv está esperando datos.
    pub fn observe_video(&mut self, stalled: bool, time_pos: Option<f64>) {
        let Some(pos) = time_pos.filter(|_| self.paused_at.is_some()) else {
            return;
        };
        if stalled {
            self.stalled_pos = Some(self.stalled_pos.map_or(pos, |seen| seen.max(pos)));
        } else if self
            .stalled_pos
            .is_some_and(|seen| pos > seen + RESUME_ADVANCE_SECS)
        {
            *self = Self::default();
        }
    }

    /// La cuenta atrás de la pausa en curso, o `None` si no hay (o ya caducó).
    pub fn countdown(&self, now: Instant) -> Option<Countdown> {
        self.paused_at?;
        if self.expired(now) {
            return None;
        }
        let Some((at, secs)) = self.detected else {
            return Some(Countdown::Unknown);
        };
        let rest = Duration::from_secs(secs.into()).saturating_sub(now.duration_since(at));
        if rest.is_zero() {
            return Some(Countdown::Soon);
        }
        let whole = rest.as_secs() + u64::from(rest.subsec_nanos() > 0);
        Some(Countdown::In {
            secs: u32::try_from(whole).unwrap_or(u32::MAX),
            next: rest - Duration::from_secs(whole - 1),
        })
    }

    /// ¿Ha pasado de largo lo que podía durar?
    fn expired(&self, now: Instant) -> bool {
        match (self.detected, self.paused_at) {
            (Some((at, secs)), _) => {
                now.duration_since(at) > Duration::from_secs(secs.into()) + EXPIRY_GRACE
            }
            (None, Some(at)) => now.duration_since(at) > UNKNOWN_LIMIT,
            (None, None) => false,
        }
    }
}

/// Texto del aviso. `preroll` = aún no se ha visto nada del directo.
pub fn notice_text(countdown: Countdown, preroll: bool) -> String {
    const PAUSE: &str = "Pausa publicitaria de Twitch";
    match countdown {
        Countdown::In { secs, .. } => format!("{PAUSE} · vuelve en ~{secs} s"),
        Countdown::Soon => format!("{PAUSE} · vuelve enseguida"),
        Countdown::Unknown if preroll => format!("{PAUSE} antes del directo…"),
        Countdown::Unknown => format!("{PAUSE}…"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn left(state: &AdState, now: Instant) -> Option<u32> {
        match state.countdown(now)? {
            Countdown::In { secs, .. } => Some(secs),
            Countdown::Soon => Some(0),
            Countdown::Unknown => None,
        }
    }

    /// Pausa a mitad de directo de `n` segundos, detectada en `start`.
    fn paused(start: Instant, n: u32) -> AdState {
        let mut state = AdState::default();
        state.apply(AdLine::Detected(n), start);
        state.apply(AdLine::Paused, start);
        state
    }

    #[test]
    fn recognizes_the_real_streamlink_lines() {
        for (line, want) in [
            (
                "[plugins.twitch][info] Waiting for pre-roll ads to finish, be patient",
                AdLine::Preroll,
            ),
            (
                "[plugins.twitch][info] Detected advertisement break of 30 seconds",
                AdLine::Detected(30),
            ),
            (
                "[plugins.twitch][info] Detected advertisement break of 1 second",
                AdLine::Detected(1),
            ),
            (
                "[stream.hls][info] Filtering out segments and pausing stream output",
                AdLine::Paused,
            ),
            ("[stream.hls][info] Resuming stream output", AdLine::Resumed),
        ] {
            assert_eq!(parse_line(line), Some(want), "{line}");
        }
    }

    #[test]
    fn ignores_lines_that_do_not_match() {
        for line in [
            "[cli][info] Starting server, access with one of:",
            "[plugins.twitch][info] Will skip ad segments",
            "[plugins.twitch][info] Detected advertisement break of  seconds",
            "[plugins.twitch][info] Detected advertisement break of many seconds",
            "",
        ] {
            assert_eq!(parse_line(line), None, "{line}");
        }
    }

    #[test]
    fn a_detected_break_shows_nothing_until_the_output_pauses() {
        let now = Instant::now();
        let mut state = AdState::default();
        state.apply(AdLine::Detected(30), now);
        assert_eq!(state.countdown(now), None);
    }

    #[test]
    fn counts_down_from_the_detection_and_never_below_zero() {
        let start = Instant::now();
        let mut state = AdState::default();
        state.apply(AdLine::Detected(30), start);
        state.apply(AdLine::Paused, start + secs(4));
        assert_eq!(left(&state, start + secs(4)), Some(26));
        assert_eq!(
            state.countdown(start + Duration::from_millis(10_400)),
            Some(Countdown::In {
                secs: 20,
                next: Duration::from_millis(600)
            })
        );
        assert_eq!(state.countdown(start + secs(30)), Some(Countdown::Soon));
        assert_eq!(state.countdown(start + secs(45)), Some(Countdown::Soon));
    }

    #[test]
    fn a_pause_without_duration_has_no_countdown() {
        let now = Instant::now();
        for line in [AdLine::Preroll, AdLine::Paused] {
            let mut state = AdState::default();
            state.apply(line, now);
            assert_eq!(state.countdown(now), Some(Countdown::Unknown), "{line:?}");
        }
    }

    #[test]
    fn the_duration_may_arrive_after_the_pause() {
        let start = Instant::now();
        let mut state = AdState::default();
        state.apply(AdLine::Preroll, start);
        state.apply(AdLine::Detected(15), start);
        assert_eq!(left(&state, start), Some(15));
    }

    #[test]
    fn resuming_removes_the_pause_and_its_duration() {
        let start = Instant::now();
        let mut state = paused(start, 30);
        state.apply(AdLine::Resumed, start + secs(30));
        assert_eq!(state.countdown(start + secs(30)), None);
        state.apply(AdLine::Paused, start + secs(60));
        assert_eq!(
            state.countdown(start + secs(60)),
            Some(Countdown::Unknown),
            "la duración anterior no vale para la pausa nueva"
        );
    }

    #[test]
    fn expires_thirty_seconds_after_the_announced_duration() {
        let start = Instant::now();
        let state = paused(start, 30);
        assert!(state.countdown(start + secs(59)).is_some());
        assert_eq!(state.countdown(start + secs(61)), None);
    }

    #[test]
    fn a_pause_of_unknown_length_also_expires() {
        let start = Instant::now();
        let mut state = AdState::default();
        state.apply(AdLine::Paused, start);
        assert!(state.countdown(start + secs(179)).is_some());
        assert_eq!(state.countdown(start + secs(181)), None);
    }

    #[test]
    fn a_new_break_after_a_missed_resume_starts_over() {
        let start = Instant::now();
        let mut state = paused(start, 30);
        let later = start + secs(600);
        state.apply(AdLine::Detected(20), later);
        assert_eq!(state.countdown(later), None);
        state.apply(AdLine::Paused, later);
        assert_eq!(left(&state, later), Some(20));
    }

    #[test]
    fn video_advancing_after_the_freeze_ends_the_pause() {
        let start = Instant::now();
        let mut state = paused(start, 30);
        // Aún suena lo que había en el búfer: no cuenta.
        state.observe_video(false, Some(95.0));
        state.observe_video(false, Some(99.0));
        assert!(state.countdown(start).is_some());
        state.observe_video(true, Some(100.0));
        state.observe_video(false, Some(101.0));
        assert!(
            state.countdown(start).is_some(),
            "un resto del búfer no basta"
        );
        state.observe_video(false, Some(104.0));
        assert_eq!(state.countdown(start), None);
    }

    #[test]
    fn rewinding_during_the_pause_does_not_end_it() {
        let start = Instant::now();
        let mut state = paused(start, 30);
        state.observe_video(true, Some(100.0));
        state.observe_video(false, Some(40.0));
        state.observe_video(false, Some(70.0));
        state.observe_video(true, Some(70.0));
        assert!(state.countdown(start).is_some());
    }

    #[test]
    fn writes_the_notice_in_spanish() {
        let in_12 = Countdown::In {
            secs: 12,
            next: secs(1),
        };
        for preroll in [true, false] {
            assert_eq!(
                notice_text(in_12, preroll),
                "Pausa publicitaria de Twitch · vuelve en ~12 s"
            );
            assert_eq!(
                notice_text(Countdown::Soon, preroll),
                "Pausa publicitaria de Twitch · vuelve enseguida"
            );
        }
        assert_eq!(
            notice_text(Countdown::Unknown, true),
            "Pausa publicitaria de Twitch antes del directo…"
        );
        assert_eq!(
            notice_text(Countdown::Unknown, false),
            "Pausa publicitaria de Twitch…"
        );
    }
}
