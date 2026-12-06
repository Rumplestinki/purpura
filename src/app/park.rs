//! Cerrar la ventana a la bandeja con algo en marcha: deja de sonar, salvo si el usuario puso
//! en sólo audio el reproductor con el sonido. Los directos se detienen (sin gastar red ni CPU
//! en la bandeja) y los vídeos y clips se pausan. Al abrir la ventana otra vez, los directos
//! vuelven en vivo y los vídeos siguen donde estaban.

use super::App;
use super::modes::AUDIO_ONLY;
use super::tile::Source;

/// Lo que se cambió al ocultar la ventana, para deshacerlo al mostrarla (por identificador:
/// mientras tanto pueden cerrarse o cambiar de sitio).
#[derive(Debug, Default)]
pub(super) struct Parked {
    /// Directos detenidos: se vuelven a cargar en vivo.
    stopped: Vec<u64>,
    /// Vídeos grabados y clips en pausa.
    paused: Vec<u64>,
}

/// Lo que cuenta de un reproductor para decidir qué hacer con él al cerrar la ventana.
#[derive(Debug, Clone, Copy)]
struct ParkInput {
    /// Es el reproductor con el sonido.
    focused: bool,
    /// Es un directo (si no, un vídeo grabado o un clip).
    live: bool,
    /// Está en sólo audio, que sólo se pone si lo elige el usuario.
    audio_only: bool,
    /// El usuario lo tenía en pausa.
    user_paused: bool,
}

/// Qué hacer con un reproductor al cerrar la ventana.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParkAction {
    /// Se deja como está: sigue sonando en sólo audio, o ya estaba en pausa.
    Keep,
    /// Directo: se detiene y al abrir la ventana se vuelve a cargar en vivo.
    Stop,
    /// Vídeo o clip: se pausa y al abrir la ventana se reanuda.
    Pause,
}

/// Lo que pasó con el reproductor con el sonido, para el aviso de la bandeja.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParkOutcome {
    /// No sonaba nada.
    Silent,
    LiveStopped,
    VideoPaused,
    /// Sigue sonando en sólo audio.
    Listening,
}

/// Al cerrar la ventana sólo sigue sonando el reproductor con el sonido si el usuario lo puso en
/// sólo audio. Los demás directos se detienen y los vídeos se pausan (si no lo estaban ya).
fn park_action(p: ParkInput) -> ParkAction {
    if p.focused && p.audio_only {
        ParkAction::Keep
    } else if p.live {
        ParkAction::Stop
    } else if p.user_paused {
        ParkAction::Keep
    } else {
        ParkAction::Pause
    }
}

/// Qué le pasó al reproductor con el sonido (`p` y `action` son los suyos).
fn park_outcome(p: ParkInput, action: ParkAction) -> ParkOutcome {
    match action {
        _ if p.user_paused => ParkOutcome::Silent,
        ParkAction::Keep => ParkOutcome::Listening,
        ParkAction::Stop => ParkOutcome::LiveStopped,
        ParkAction::Pause => ParkOutcome::VideoPaused,
    }
}

/// Texto del aviso de la primera vez que la ventana se cierra a la bandeja.
pub(super) fn tray_hint(outcome: ParkOutcome) -> String {
    let what = match outcome {
        ParkOutcome::Silent => "",
        ParkOutcome::LiveStopped => " El directo se ha pausado.",
        ParkOutcome::VideoPaused => " El vídeo se ha pausado.",
        ParkOutcome::Listening => " Sigue sonando en sólo audio.",
    };
    format!(
        "Te avisará de los directos.{what} Para cerrarla del todo: clic derecho en su icono → Salir."
    )
}

impl App {
    /// Al ocultar la ventana: detiene los directos y pausa los vídeos, salvo el reproductor con
    /// el sonido si el usuario lo puso en sólo audio. Devuelve qué le pasó a ese reproductor.
    pub(super) fn park_players(&mut self) -> ParkOutcome {
        let mut parked = Parked::default();
        let mut outcome = ParkOutcome::Silent;
        let focused = self.focused;
        for (idx, t) in self.tiles.iter_mut().enumerate() {
            let input = ParkInput {
                focused: idx == focused,
                live: matches!(t.source, Some(Source::Live { .. })),
                audio_only: t.quality == AUDIO_ONLY,
                user_paused: t.props().pause,
            };
            let action = park_action(input);
            match action {
                ParkAction::Keep => {}
                ParkAction::Stop => {
                    t.stop_playback();
                    parked.stopped.push(t.id);
                }
                ParkAction::Pause => {
                    t.set_paused(true);
                    parked.paused.push(t.id);
                }
            }
            if input.focused {
                outcome = park_outcome(input, action);
            }
        }
        self.parked = parked;
        outcome
    }

    /// Al volver a mostrar la ventana: deshace lo de `park_players`. Los directos se cargan una
    /// sola vez, ya en la calidad de su papel (y con el tope de batería si toca).
    pub(super) fn unpark_players(&mut self) {
        let parked = std::mem::take(&mut self.parked);
        for id in parked.stopped {
            if let Some(idx) = self.tile_index(id)
                && let Some(source) = self.tiles[idx].source.clone()
            {
                let quality = self.role_quality_of(idx);
                self.start_capped(idx, source, quality, None);
            }
        }
        for id in parked.paused {
            if let Some(idx) = self.tile_index(id) {
                self.tiles[idx].set_paused(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(focused: bool, live: bool, audio_only: bool, user_paused: bool) -> ParkInput {
        ParkInput {
            focused,
            live,
            audio_only,
            user_paused,
        }
    }

    #[test]
    fn focused_live_stops_instead_of_switching_to_audio_only() {
        let p = input(true, true, false, false);
        assert_eq!(park_action(p), ParkAction::Stop);
        assert_eq!(park_outcome(p, ParkAction::Stop), ParkOutcome::LiveStopped);
    }

    #[test]
    fn focused_player_in_audio_only_chosen_by_user_keeps_playing() {
        for live in [true, false] {
            let p = input(true, live, true, false);
            assert_eq!(park_action(p), ParkAction::Keep, "live={live}");
            assert_eq!(park_outcome(p, ParkAction::Keep), ParkOutcome::Listening);
        }
    }

    #[test]
    fn focused_video_or_clip_pauses_unless_user_already_paused_it() {
        let playing = input(true, false, false, false);
        assert_eq!(park_action(playing), ParkAction::Pause);
        assert_eq!(
            park_outcome(playing, ParkAction::Pause),
            ParkOutcome::VideoPaused
        );
        let paused = input(true, false, false, true);
        assert_eq!(park_action(paused), ParkAction::Keep);
        assert_eq!(park_outcome(paused, ParkAction::Keep), ParkOutcome::Silent);
    }

    #[test]
    fn focused_player_paused_by_user_was_already_silent() {
        // Un directo en pausa también se detiene (no descarga en la bandeja), pero no sonaba.
        let live = input(true, true, false, true);
        assert_eq!(park_action(live), ParkAction::Stop);
        assert_eq!(park_outcome(live, ParkAction::Stop), ParkOutcome::Silent);
        let listening = input(true, true, true, true);
        assert_eq!(park_action(listening), ParkAction::Keep);
        assert_eq!(
            park_outcome(listening, ParkAction::Keep),
            ParkOutcome::Silent
        );
    }

    #[test]
    fn other_players_in_mosaic_stop_or_pause_even_in_audio_only() {
        for audio_only in [true, false] {
            for user_paused in [true, false] {
                let case = format!("audio_only={audio_only}, user_paused={user_paused}");
                let live = input(false, true, audio_only, user_paused);
                assert_eq!(park_action(live), ParkAction::Stop, "directo, {case}");
                let video = input(false, false, audio_only, user_paused);
                let want = if user_paused {
                    ParkAction::Keep
                } else {
                    ParkAction::Pause
                };
                assert_eq!(park_action(video), want, "vídeo, {case}");
            }
        }
    }

    #[test]
    fn tray_hint_says_whether_it_keeps_playing() {
        let paused = tray_hint(ParkOutcome::LiveStopped);
        assert!(paused.contains("El directo se ha pausado."), "{paused}");
        let video = tray_hint(ParkOutcome::VideoPaused);
        assert!(video.contains("El vídeo se ha pausado."), "{video}");
        let listening = tray_hint(ParkOutcome::Listening);
        assert!(
            listening.contains("Sigue sonando en sólo audio."),
            "{listening}"
        );
        let silent = tray_hint(ParkOutcome::Silent);
        assert!(
            !silent.contains("pausado") && !silent.contains("sonando"),
            "{silent}"
        );
        for hint in [paused, video, listening, silent] {
            assert!(hint.contains("clic derecho en su icono → Salir."), "{hint}");
        }
    }
}
