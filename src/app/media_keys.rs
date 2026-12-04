//! Teclas multimedia y panel de medios de Windows: una única sesión «Purpura» con el canal,
//! el título y el avatar. Las órdenes (pausa, siguiente…) llegan a la app, que las aplica
//! al reproductor enfocado. A mpv se le apaga su propia sesión para no duplicarla.

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};

use super::{App, Bridge, DesktopCmd, Event};
use crate::win::RawHwnd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCmd {
    Toggle,
    Play,
    Pause,
    Next,
    Previous,
    Raise,
}

/// Lo que se muestra en el panel de medios.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub cover: String,
    pub playing: bool,
}

pub struct MediaKeys {
    controls: MediaControls,
    shown: Option<NowPlaying>,
}

impl MediaKeys {
    pub fn new(hwnd: RawHwnd, bridge: Bridge) -> anyhow::Result<Self> {
        let config = PlatformConfig {
            display_name: "Purpura",
            dbus_name: "purpura",
            hwnd: Some(hwnd as *mut core::ffi::c_void),
        };
        let mut controls =
            MediaControls::new(config).map_err(|e| anyhow::anyhow!("controles de medios: {e}"))?;
        controls
            .attach(move |e| {
                if let Some(cmd) = map_event(&e) {
                    bridge.send(Event::Desktop(DesktopCmd::Media(cmd)));
                }
            })
            .map_err(|e| anyhow::anyhow!("controles de medios: {e}"))?;
        Ok(Self {
            controls,
            shown: None,
        })
    }

    /// Actualiza el panel sólo cuando algo cambia.
    pub fn update(&mut self, now: Option<NowPlaying>) {
        if now == self.shown {
            return;
        }
        let result = match &now {
            Some(n) => self
                .controls
                .set_metadata(MediaMetadata {
                    title: Some(&n.title),
                    artist: Some(&n.artist),
                    cover_url: (!n.cover.is_empty()).then_some(n.cover.as_str()),
                    ..Default::default()
                })
                .and_then(|()| {
                    self.controls.set_playback(if n.playing {
                        MediaPlayback::Playing { progress: None }
                    } else {
                        MediaPlayback::Paused { progress: None }
                    })
                }),
            None => self.controls.set_playback(MediaPlayback::Stopped),
        };
        if let Err(e) = result {
            log::warn!("panel de medios: {e}");
        }
        self.shown = now;
    }
}

pub fn map_event(e: &MediaControlEvent) -> Option<MediaCmd> {
    Some(match e {
        MediaControlEvent::Toggle => MediaCmd::Toggle,
        MediaControlEvent::Play => MediaCmd::Play,
        MediaControlEvent::Pause | MediaControlEvent::Stop => MediaCmd::Pause,
        MediaControlEvent::Next => MediaCmd::Next,
        MediaControlEvent::Previous => MediaCmd::Previous,
        MediaControlEvent::Raise => MediaCmd::Raise,
        _ => return None,
    })
}

impl App {
    /// Datos del reproductor enfocado para el panel de medios.
    pub(super) fn now_playing(&self) -> Option<NowPlaying> {
        let t = self.tiles.get(self.focused)?;
        let login = t.label();
        let key = login.to_lowercase();
        let info = self.stream_info.get(&key);
        let artist = info.map_or(login.clone(), |s| s.user_name.clone());
        let title = match &t.source {
            Some(super::player::Source::Vod { title, .. })
            | Some(super::player::Source::Clip { title, .. }) => title.clone(),
            _ => info.map(|s| s.title.clone()).unwrap_or_default(),
        };
        Some(NowPlaying {
            title: if title.is_empty() {
                artist.clone()
            } else {
                title
            },
            artist,
            cover: self.avatars.get(&key).cloned().unwrap_or_default(),
            playing: !t.props().pause,
        })
    }

    pub(super) fn media_tick(&mut self) {
        let now = self.now_playing();
        if let Some(m) = self.media.as_mut() {
            m.update(now);
        }
    }

    pub(super) fn apply_media(&mut self, cmd: MediaCmd, ctx: &eframe::egui::Context) {
        if self.tiles.is_empty() {
            if cmd == MediaCmd::Raise {
                self.pending_show = true;
            }
            return;
        }
        let idx = self.focused.min(self.tiles.len() - 1);
        let paused = self.tiles[idx].props().pause;
        match cmd {
            MediaCmd::Toggle => self.player_key(Some(idx), "space", ctx),
            MediaCmd::Play if paused => self.player_key(Some(idx), "space", ctx),
            MediaCmd::Pause if !paused => self.player_key(Some(idx), "space", ctx),
            MediaCmd::Play | MediaCmd::Pause => {}
            // En el mosaico, siguiente/anterior cambian el reproductor con sonido.
            // Con la ventana cerrada a la bandeja los demás están detenidos: no se cambia.
            MediaCmd::Next | MediaCmd::Previous if self.hidden => {}
            MediaCmd::Next => self.focus_tile((idx + 1) % self.tiles.len()),
            MediaCmd::Previous => self.focus_tile((idx + self.tiles.len() - 1) % self.tiles.len()),
            MediaCmd::Raise => self.pending_show = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_pauses_and_unknown_events_are_ignored() {
        assert_eq!(
            map_event(&MediaControlEvent::Toggle),
            Some(MediaCmd::Toggle)
        );
        assert_eq!(map_event(&MediaControlEvent::Stop), Some(MediaCmd::Pause));
        assert_eq!(map_event(&MediaControlEvent::Next), Some(MediaCmd::Next));
        assert_eq!(map_event(&MediaControlEvent::SetVolume(0.5)), None);
    }
}
