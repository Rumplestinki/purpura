//! Cola de los cambios de calidad sin negro: como mucho `MAX_CONCURRENT_SWAPS` a la vez y uno
//! por recuadro; el resto espera por orden de llegada. Es pura: no toca ventanas ni procesos.

use std::collections::VecDeque;

use super::player_swap::TileSwapSnapshot;
use super::tile::Source;

/// Máximo de cambios de calidad ejecutándose a la vez en el mosaico.
pub(super) const MAX_CONCURRENT_SWAPS: usize = 2;

/// Solicitud de cambio de calidad de un directo (en cola o activa).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct SwapRequest {
    pub tile_id: u64,
    pub source: Source,
    /// Calidad que sonará al conmutar.
    pub quality: String,
    /// Calidad que sonaba antes del primer cambio pendiente.
    pub prev_quality: String,
    /// Elección del usuario antes del primer cambio pendiente (se restaura si falla).
    pub prev: TileSwapSnapshot,
    pub start: Option<f64>,
    pub keep_probe: bool,
    /// Recarga a la calidad que ya suena (volver al directo): no se descarta por ser la misma.
    pub reload: bool,
}

impl SwapRequest {
    /// Conserva el estado de antes del primer cambio cuando una solicitud sustituye a otra.
    fn merge_from_previous(&mut self, prev: &SwapRequest) {
        self.prev_quality = prev.prev_quality.clone();
        self.prev = prev.prev.clone();
    }
}

/// Decisión de la cola al recibir una solicitud nueva.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum QueueDecision {
    /// Arrancar ya (cancelando, si lo había, el cambio activo de ese recuadro).
    StartNow {
        replaced_active: Option<u64>,
        req: Box<SwapRequest>,
    },
    /// En cola (o actualizada en ella) porque ya hay `MAX_CONCURRENT_SWAPS` en curso.
    Queued,
    /// Esa calidad ya está en curso, en cola o sonando: nada que hacer.
    Deduplicated,
    /// Se pidió la calidad que suena: se descarta el cambio activo o en cola.
    CancelledToCurrent { cancelled_active: Option<u64> },
}

/// Cola de concurrencia acotada.
#[derive(Debug, Default)]
pub(super) struct SwapScheduler {
    active: Vec<SwapRequest>,
    queued: VecDeque<SwapRequest>,
}

impl SwapScheduler {
    pub(super) fn enqueue(&mut self, req: SwapRequest) -> QueueDecision {
        if let Some(pos) = self.active.iter().position(|a| a.tile_id == req.tile_id) {
            return self.enqueue_over_active(pos, req);
        }
        if let Some(pos) = self.queued.iter().position(|q| q.tile_id == req.tile_id) {
            return self.enqueue_over_queued(pos, req);
        }
        if req.quality == req.prev_quality && !req.reload {
            return QueueDecision::Deduplicated;
        }
        if self.active.len() < MAX_CONCURRENT_SWAPS {
            self.active.push(req.clone());
            QueueDecision::StartNow {
                replaced_active: None,
                req: Box::new(req),
            }
        } else {
            self.queued.push_back(req);
            QueueDecision::Queued
        }
    }

    fn enqueue_over_active(&mut self, pos: usize, mut req: SwapRequest) -> QueueDecision {
        let prev = &self.active[pos];
        if req.quality == prev.quality {
            return QueueDecision::Deduplicated;
        }
        if req.quality == prev.prev_quality {
            self.active.remove(pos);
            return QueueDecision::CancelledToCurrent {
                cancelled_active: Some(req.tile_id),
            };
        }
        req.merge_from_previous(prev);
        self.active[pos] = req.clone();
        QueueDecision::StartNow {
            replaced_active: Some(req.tile_id),
            req: Box::new(req),
        }
    }

    fn enqueue_over_queued(&mut self, pos: usize, mut req: SwapRequest) -> QueueDecision {
        let prev = &self.queued[pos];
        if req.quality == prev.quality {
            return QueueDecision::Deduplicated;
        }
        if req.quality == prev.prev_quality {
            self.queued.remove(pos);
            return QueueDecision::CancelledToCurrent {
                cancelled_active: None,
            };
        }
        req.merge_from_previous(prev);
        self.queued[pos] = req;
        QueueDecision::Queued
    }

    pub(super) fn finish_active(&mut self, tile_id: u64) -> Option<SwapRequest> {
        let pos = self.active.iter().position(|a| a.tile_id == tile_id)?;
        self.active.remove(pos);
        self.promote_next()
    }

    pub(super) fn promote_next(&mut self) -> Option<SwapRequest> {
        if self.active.len() >= MAX_CONCURRENT_SWAPS {
            return None;
        }
        let next = self.queued.pop_front()?;
        self.active.push(next.clone());
        Some(next)
    }

    pub(super) fn cancel_tile(&mut self, tile_id: u64) -> (bool, Option<SwapRequest>) {
        self.queued.retain(|q| q.tile_id != tile_id);
        let Some(pos) = self.active.iter().position(|a| a.tile_id == tile_id) else {
            return (false, None);
        };
        self.active.remove(pos);
        (true, self.promote_next())
    }

    pub(super) fn clear(&mut self) {
        self.active.clear();
        self.queued.clear();
    }

    /// Solicitud pendiente del recuadro, activa o en cola (como mucho hay una).
    pub(super) fn pending(&self, tile_id: u64) -> Option<&SwapRequest> {
        self.active
            .iter()
            .find(|a| a.tile_id == tile_id)
            .or_else(|| self.queued_request(tile_id))
    }

    pub(super) fn queued_request(&self, tile_id: u64) -> Option<&SwapRequest> {
        self.queued.iter().find(|q| q.tile_id == tile_id)
    }

    #[cfg(test)]
    pub(super) fn active_len(&self) -> usize {
        self.active.len()
    }

    pub(super) fn queued_len(&self) -> usize {
        self.queued.len()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::app) fn req(tile_id: u64, prev: &str, quality: &str) -> SwapRequest {
        SwapRequest {
            tile_id,
            source: Source::Live {
                login: format!("canal{tile_id}"),
            },
            quality: quality.into(),
            prev_quality: prev.into(),
            prev: TileSwapSnapshot::default(),
            start: None,
            keep_probe: true,
            reload: false,
        }
    }

    #[test]
    fn scheduler_caps_at_two_and_promotes_dedup_replaces_and_cancels() {
        let mut sched = SwapScheduler::default();

        // 1.º y 2.º arrancan al momento.
        assert!(matches!(
            sched.enqueue(req(1, "best", "480p")),
            QueueDecision::StartNow {
                replaced_active: None,
                ..
            }
        ));
        assert!(matches!(
            sched.enqueue(req(2, "best", "480p")),
            QueueDecision::StartNow {
                replaced_active: None,
                ..
            }
        ));
        assert_eq!(sched.active_len(), 2);
        assert_eq!(sched.queued_len(), 0);

        // 3.º y 4.º se encolan.
        assert_eq!(sched.enqueue(req(3, "best", "480p")), QueueDecision::Queued);
        assert_eq!(
            sched.enqueue(req(4, "best", "720p60")),
            QueueDecision::Queued
        );
        assert_eq!(sched.queued_len(), 2);

        // Deduplicación de activo y de encolado con la misma calidad.
        assert_eq!(
            sched.enqueue(req(1, "best", "480p")),
            QueueDecision::Deduplicated
        );
        assert_eq!(
            sched.enqueue(req(3, "best", "480p")),
            QueueDecision::Deduplicated
        );
        assert_eq!(sched.queued_len(), 2);

        // Reemplazo en cola si cambia la calidad pedida para el tile 3.
        assert_eq!(sched.enqueue(req(3, "best", "360p")), QueueDecision::Queued);
        assert_eq!(sched.queued_len(), 2);
        assert_eq!(sched.pending(3).map(|r| r.quality.as_str()), Some("360p"));

        // Si el tile 3 vuelve a pedir su calidad actual ("best"), se saca de la cola.
        assert_eq!(
            sched.enqueue(req(3, "best", "best")),
            QueueDecision::CancelledToCurrent {
                cancelled_active: None
            }
        );
        assert_eq!(sched.queued_len(), 1);
        assert_eq!(sched.pending(3), None);

        // Reemplazo de un activo (tile 2 cambia de 480p a 360p).
        assert!(matches!(
            sched.enqueue(req(2, "best", "360p")),
            QueueDecision::StartNow {
                replaced_active: Some(2),
                ..
            }
        ));
        assert_eq!(sched.active_len(), 2);
        assert_eq!(sched.pending(2).map(|r| r.quality.as_str()), Some("360p"));

        // Al terminar el tile 1, se promociona el tile 4 de la cola.
        let promoted = sched.finish_active(1).expect("debe promocionar tile 4");
        assert_eq!(promoted.tile_id, 4);
        assert_eq!(sched.active_len(), 2);
        assert_eq!(sched.queued_len(), 0);

        // Si un activo vuelve a su calidad actual, se cancela.
        assert_eq!(
            sched.enqueue(req(2, "best", "best")),
            QueueDecision::CancelledToCurrent {
                cancelled_active: Some(2)
            }
        );
        assert_eq!(sched.active_len(), 1);

        // Cancelación directa de un tile activo y limpieza total.
        let (was_active, _) = sched.cancel_tile(4);
        assert!(was_active);
        assert_eq!(sched.active_len(), 0);
        sched.clear();
        assert_eq!(sched.queued_len(), 0);
    }

    #[test]
    fn reload_at_the_playing_quality_is_not_deduplicated() {
        let mut sched = SwapScheduler::default();
        assert_eq!(
            sched.enqueue(req(1, "best", "best")),
            QueueDecision::Deduplicated
        );
        let reload = SwapRequest {
            reload: true,
            ..req(1, "best", "best")
        };
        assert!(matches!(
            sched.enqueue(reload),
            QueueDecision::StartNow {
                replaced_active: None,
                ..
            }
        ));
    }

    #[test]
    fn replacing_a_pending_request_keeps_the_state_from_before_the_first_change() {
        let mut sched = SwapScheduler::default();
        let mut first = req(1, "1080p60", "720p60");
        first.prev.manual_quality = Some("1080p60".into());
        sched.enqueue(first);

        let mut second = req(1, "1080p60", "480p");
        second.prev.manual_quality = Some("720p60".into());
        sched.enqueue(second);

        let pending = sched.pending(1).expect("sigue pendiente");
        assert_eq!(pending.quality, "480p");
        assert_eq!(pending.prev_quality, "1080p60");
        assert_eq!(pending.prev.manual_quality.as_deref(), Some("1080p60"));
    }
}
