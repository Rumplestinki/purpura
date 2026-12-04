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

fn build_now_playing(
    source: Option<&super::player::Source>,
    paused: bool,
    stream_info: &std::collections::HashMap<String, crate::helix::Stream>,
    avatars: &std::collections::HashMap<String, String>,
) -> NowPlaying {
    let login = source.map_or("—", super::player::Source::login);
    let key = login.to_lowercase();
    let info = stream_info.get(&key);
    let artist = info
        .map(|s| s.user_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| login.to_string());
    let title = match source {
        Some(super::player::Source::Vod { title, .. })
        | Some(super::player::Source::Clip { title, .. }) => title.clone(),
        _ => info.map(|s| s.title.clone()).unwrap_or_default(),
    };
    NowPlaying {
        title: if title.is_empty() {
            artist.clone()
        } else {
            title
        },
        artist,
        cover: avatars.get(&key).cloned().unwrap_or_default(),
        playing: !paused,
    }
}

impl App {
    /// Datos del reproductor enfocado para el panel de medios.
    pub(super) fn now_playing(&self) -> Option<NowPlaying> {
        let t = self.tiles.get(self.focused)?;
        Some(build_now_playing(
            t.source.as_ref(),
            t.props().pause,
            &self.stream_info,
            &self.avatars,
        ))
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

    #[test]
    fn vod_and_clip_resolve_artist_and_avatar_from_channel_login() {
        let mut stream_info = std::collections::HashMap::new();
        stream_info.insert(
            "ibai".to_string(),
            crate::helix::Stream {
                user_id: "1".into(),
                user_login: "ibai".into(),
                user_name: "Ibai".into(),
                game_id: String::new(),
                game_name: String::new(),
                title: "Directo actual".into(),
                viewer_count: 100,
                started_at: String::new(),
                thumbnail_url: String::new(),
            },
        );
        let mut avatars = std::collections::HashMap::new();
        avatars.insert("ibai".to_string(), "https://cdn.example/ibai.png".into());
        avatars.insert("xqc".to_string(), "https://cdn.example/xqc.png".into());

        // VOD con canal presente en stream_info y avatars.
        let vod = super::super::player::Source::Vod {
            id: "999".into(),
            login: "Ibai".into(),
            title: "Resumen del torneo".into(),
        };
        let np_vod = build_now_playing(Some(&vod), false, &stream_info, &avatars);
        assert_eq!(np_vod.title, "Resumen del torneo");
        assert_eq!(np_vod.artist, "Ibai");
        assert_eq!(np_vod.cover, "https://cdn.example/ibai.png");
        assert!(np_vod.playing);

        // Clip cuyo canal no está en directo (sin stream_info): usa el login, no el título.
        let clip = super::super::player::Source::Clip {
            url: "https://clips.twitch.tv/ejemplo".into(),
            login: "xQc".into(),
            title: "Jugada imposible".into(),
        };
        let np_clip = build_now_playing(Some(&clip), true, &stream_info, &avatars);
        assert_eq!(np_clip.title, "Jugada imposible");
        assert_eq!(np_clip.artist, "xQc");
        assert_eq!(np_clip.cover, "https://cdn.example/xqc.png");
        assert!(!np_clip.playing);
    }
}
