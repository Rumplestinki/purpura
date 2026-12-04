//! Cerrar la ventana a la bandeja con algo en marcha: el directo con el sonido sigue en sólo
//! audio y los demás del mosaico se detienen. Al abrirla otra vez vuelve todo como estaba
//! (los directos, otra vez en vivo).

use super::App;
use super::modes::AUDIO_ONLY;
use super::player::Source;

/// Lo que se cambió al ocultar la ventana, para deshacerlo al mostrarla (por identificador:
/// mientras tanto pueden cerrarse o cambiar de sitio).
#[derive(Debug, Default)]
pub(super) struct Parked {
    /// Pasó a sólo audio: al volver se le devuelve el vídeo.
    listening: Option<u64>,
    /// Directos detenidos: se vuelven a cargar en vivo.
    stopped: Vec<u64>,
    /// Vídeos grabados y clips en pausa.
    paused: Vec<u64>,
}

impl App {
    /// Al ocultar la ventana: el que suena pasa a sólo audio (si se puede; si no, se pausa) y
    /// los demás se detienen (directos) o se pausan (vídeos).
    pub(super) fn park_players(&mut self) {
        let mut parked = Parked::default();
        for idx in 0..self.tiles.len() {
            let t = &self.tiles[idx];
            let (id, live, listening, user_paused) = (
                t.id,
                matches!(t.source, Some(Source::Live { .. })),
                t.quality == AUDIO_ONLY,
                t.props().pause,
            );
            // Sólo audio para directos y vídeos (los clips no tienen esa versión).
            let can_listen = matches!(t.source, Some(Source::Live { .. } | Source::Vod { .. }))
                && self.can_listen(idx);
            if idx == self.focused && (listening || user_paused) {
                // Ya estaba en modo escucha o en pausa: sigue igual al volver.
            } else if idx == self.focused && can_listen {
                self.toggle_listen(idx);
                parked.listening = Some(id);
            } else if live {
                self.tiles[idx].stop_playback();
                parked.stopped.push(id);
            } else if !user_paused {
                self.tiles[idx].set_paused(true);
                parked.paused.push(id);
            }
        }
        self.parked = parked;
    }

    /// Al volver a mostrar la ventana: deshace lo de `park_players`. Los directos se cargan una
    /// sola vez, ya en la calidad de su papel (y con el tope de batería si toca).
    pub(super) fn unpark_players(&mut self) {
        let parked = std::mem::take(&mut self.parked);
        if let Some(idx) = parked.listening.and_then(|id| self.tile_index(id))
            && self.tiles[idx].quality == AUDIO_ONLY
        {
            match self.tiles[idx].source.clone() {
                Some(source @ Source::Live { .. }) => {
                    let quality = self.role_quality_of(idx);
                    self.start_capped(idx, source, quality, None);
                }
                _ => self.toggle_listen(idx),
            }
        }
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
