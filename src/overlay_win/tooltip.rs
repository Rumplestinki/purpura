use super::TRACK_PAD_X;
use super::layout::format_seek_preview;
use super::model::ControlHit;
use super::state::OverlayInner;
use crate::config::REWIND_OFF_HINT;

impl OverlayInner {
    pub(super) fn active_tooltip(&self) -> Option<(String, f32)> {
        if let Some(drag) = self.dragging {
            return match drag {
                ControlHit::SeekBar if self.timeline.hi > self.timeline.lo => {
                    let sr = self.layout.seek_rect;
                    let pad = TRACK_PAD_X * self.layout.ppp;
                    let left = sr.left + pad;
                    let right = (sr.right - pad).max(left + 1.0);
                    let px = left + (right - left) * self.timeline.pos_frac.clamp(0.0, 1.0);
                    Some((
                        format_seek_preview(&self.timeline, self.timeline.pos_frac),
                        px,
                    ))
                }
                ControlHit::VolumeSlider => {
                    self.layout.rect_of(ControlHit::VolumeSlider).map(|r| {
                        (
                            format!("Volumen {:.0} %", self.state.volume),
                            (r.left + r.right) * 0.5,
                        )
                    })
                }
                _ => None,
            };
        }
        if !self.tooltip_visible || self.state.popup_open() {
            return None;
        }
        let hit = self.hovered?;
        if hit == ControlHit::SeekBar {
            if self.timeline.hi <= self.timeline.lo {
                return None;
            }
            let sr = self.layout.seek_rect;
            let pad = TRACK_PAD_X * self.layout.ppp;
            let left = sr.left + pad;
            let right = (sr.right - pad).max(left + 1.0);
            let frac = ((self.hover_x - left) / (right - left)).clamp(0.0, 1.0);
            let px = self.hover_x.clamp(left, right);
            return Some((format_seek_preview(&self.timeline, frac), px));
        }
        let r = self.layout.rect_of(hit)?;
        let cx = (r.left + r.right) * 0.5;
        let text = match hit {
            ControlHit::PlayPause => {
                if self.state.paused {
                    "Reanudar (Espacio)".to_string()
                } else {
                    "Pausa (Espacio)".to_string()
                }
            }
            ControlHit::SkipBack => "-10 s (←)".to_string(),
            ControlHit::SkipFwd => "+10 s (→)".to_string(),
            ControlHit::Mute => {
                if self.state.muted || self.state.volume <= 0.0 {
                    "Activar sonido (M)".to_string()
                } else {
                    "Silenciar (M)".to_string()
                }
            }
            ControlHit::VolumeSlider => format!("Volumen {:.0} %", self.state.volume),
            ControlHit::LiveBadge => {
                if self.timeline.at_live {
                    "Estás al día con el directo".to_string()
                } else {
                    "Vas por detrás: pulsa para ir al directo (L)".to_string()
                }
            }
            ControlHit::QualityMenu => format!("Calidad: {}", self.state.quality_label),
            ControlHit::Speed => {
                "Velocidad: clic para cambiar, clic derecho para volver a 1×".to_string()
            }
            ControlHit::Clip if self.state.clip_enabled => "Guardar clip local (C)".to_string(),
            ControlHit::Clip => REWIND_OFF_HINT.to_string(),
            ControlHit::Pip => "Ventana flotante siempre visible (P)".to_string(),
            ControlHit::Listen => {
                if self.state.listening {
                    "Volver al vídeo (A)".to_string()
                } else {
                    "Sólo audio: escuchar con el chat, gasta menos datos y CPU (A)".to_string()
                }
            }
            ControlHit::Chat => {
                if !self.state.chat_fits {
                    "La ventana es demasiado pequeña para el chat".to_string()
                } else if self.state.chat_shown {
                    "Ocultar chat (H)".to_string()
                } else {
                    "Mostrar chat (H)".to_string()
                }
            }
            ControlHit::Theater => {
                if self.state.theater {
                    "Salir del modo cine (T o Esc)".to_string()
                } else {
                    "Modo cine: sólo vídeo y chat (T)".to_string()
                }
            }
            ControlHit::MoreMenu => "Más controles".to_string(),
            ControlHit::Fullscreen => {
                if self.state.fullscreen {
                    "Salir de pantalla completa (F)".to_string()
                } else {
                    "Pantalla completa (F)".to_string()
                }
            }
            ControlHit::SeekBar => return None,
        };
        Some((text, cx))
    }
}
