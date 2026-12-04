//! Detector de "momentos": picos de actividad del chat (risas, jugadas, sustos…).
//!
//! Cuenta mensajes en ventanas de 10 s y compara cada ventana con la media y la desviación
//! recientes. Un pico claro genera un momento con las palabras/emotes más repetidos, al que
//! luego se puede volver gracias a la caché de retroceso del reproductor.

use std::collections::{HashMap, VecDeque};

pub const BUCKET_SECS: f64 = 10.0;
/// Ventanas que se usan como referencia (5 minutos).
const HISTORY: usize = 30;
/// Ventanas mínimas antes de empezar a detectar.
const WARMUP: usize = 6;
/// Tiempo mínimo entre dos momentos.
const COOLDOWN_SECS: f64 = 45.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Moment {
    /// Inicio de la ventana del pico (segundos en el reloj del detector).
    pub start: f64,
    pub messages: u32,
    /// Cuántas veces supera a la media.
    pub ratio: f32,
    pub top_words: Vec<String>,
}

#[derive(Debug)]
pub struct MomentDetector {
    sensitivity: f32,
    bucket_start: Option<f64>,
    count: u32,
    words: HashMap<String, u32>,
    history: VecDeque<u32>,
    last_moment: Option<f64>,
}

impl MomentDetector {
    /// `sensitivity`: 1.0 normal; valores mayores detectan más momentos.
    pub fn new(sensitivity: f32) -> Self {
        Self {
            sensitivity: sensitivity.clamp(0.3, 3.0),
            bucket_start: None,
            count: 0,
            words: HashMap::new(),
            history: VecDeque::with_capacity(HISTORY + 1),
            last_moment: None,
        }
    }

    pub fn set_sensitivity(&mut self, s: f32) {
        self.sensitivity = s.clamp(0.3, 3.0);
    }

    /// Registra un mensaje en el instante `t` (segundos). Puede cerrar ventanas pendientes.
    pub fn push<'a>(&mut self, t: f64, words: impl Iterator<Item = &'a str>) -> Option<Moment> {
        let moment = self.advance(t);
        self.count += 1;
        // Cada palabra cuenta una vez por mensaje, para que un spam largo no domine.
        let mut seen = std::collections::HashSet::new();
        for w in words {
            if seen.insert(w) {
                *self.words.entry(w.to_string()).or_insert(0) += 1;
            }
        }
        moment
    }

    /// Avanza el reloj sin mensajes nuevos (llamar periódicamente).
    pub fn tick(&mut self, now: f64) -> Option<Moment> {
        self.advance(now)
    }

    fn advance(&mut self, now: f64) -> Option<Moment> {
        let start = *self.bucket_start.get_or_insert(now);
        if now - start < BUCKET_SECS {
            return None;
        }
        // Cierra la ventana actual y, si hubo un hueco largo, añade ventanas vacías.
        let moment = self.close_bucket(start);
        let mut next = start + BUCKET_SECS;
        while now - next >= BUCKET_SECS {
            self.record(0);
            next += BUCKET_SECS;
        }
        self.bucket_start = Some(next);
        moment
    }

    fn close_bucket(&mut self, start: f64) -> Option<Moment> {
        let count = self.count;
        let words = std::mem::take(&mut self.words);
        self.count = 0;

        let moment = self.evaluate(start, count, &words);
        // Los picos se recortan antes de entrar en la media para que no la inflen.
        let mean = self.mean();
        let capped = if self.history.len() >= WARMUP && mean > 0.0 {
            count.min((mean * 2.0).ceil() as u32)
        } else {
            count
        };
        self.record(capped);
        moment
    }

    fn record(&mut self, count: u32) {
        self.history.push_back(count);
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
    }

    fn mean(&self) -> f32 {
        if self.history.is_empty() {
            return 0.0;
        }
        self.history.iter().sum::<u32>() as f32 / self.history.len() as f32
    }

    fn std_dev(&self, mean: f32) -> f32 {
        if self.history.len() < 2 {
            return 0.0;
        }
        let var = self
            .history
            .iter()
            .map(|&c| (c as f32 - mean).powi(2))
            .sum::<f32>()
            / (self.history.len() - 1) as f32;
        var.sqrt()
    }

    fn evaluate(&mut self, start: f64, count: u32, words: &HashMap<String, u32>) -> Option<Moment> {
        if self.history.len() < WARMUP {
            return None;
        }
        if let Some(last) = self.last_moment
            && start - last < COOLDOWN_SECS
        {
            return None;
        }
        let mean = self.mean();
        let sd = self.std_dev(mean);
        let s = self.sensitivity;
        let min_count = (8.0 / s).max(3.0);
        let ratio_needed = 1.0 + 1.6 / s;
        let sigma_needed = 2.5 / s;
        let c = count as f32;
        let is_peak = c >= min_count
            && c >= mean.max(1.0) * ratio_needed
            && c >= mean + sigma_needed * sd.max(1.0);
        if !is_peak {
            return None;
        }
        self.last_moment = Some(start);
        let mut top: Vec<(&String, &u32)> = words.iter().filter(|(_, n)| **n >= 2).collect();
        top.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        Some(Moment {
            start,
            messages: count,
            ratio: c / mean.max(1.0),
            top_words: top.into_iter().take(3).map(|(w, _)| w.clone()).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simula `per_bucket[i]` mensajes en la ventana i.
    fn run(det: &mut MomentDetector, per_bucket: &[u32], word: &str) -> Vec<Moment> {
        let mut out = Vec::new();
        for (i, &n) in per_bucket.iter().enumerate() {
            let base = i as f64 * BUCKET_SECS;
            for k in 0..n {
                let t = base + (k as f64 / n.max(1) as f64) * (BUCKET_SECS - 0.1);
                if let Some(m) = det.push(t, [word, "hola"].into_iter()) {
                    out.push(m);
                }
            }
            if n == 0
                && let Some(m) = det.tick(base + 0.5)
            {
                out.push(m);
            }
        }
        if let Some(m) = det.tick(per_bucket.len() as f64 * BUCKET_SECS + 0.1) {
            out.push(m);
        }
        out
    }

    #[test]
    fn steady_chat_has_no_moments() {
        let mut d = MomentDetector::new(1.0);
        let moments = run(&mut d, &[10; 40], "x");
        assert!(moments.is_empty(), "{moments:?}");
    }

    #[test]
    fn clear_spike_is_detected_once() {
        let mut d = MomentDetector::new(1.0);
        let mut buckets = vec![6; 12];
        buckets.push(40);
        buckets.extend([6; 6]);
        let moments = run(&mut d, &buckets, "KEKW");
        assert_eq!(moments.len(), 1, "{moments:?}");
        assert_eq!(moments[0].messages, 40);
        assert!((moments[0].start - 120.0).abs() < 1e-6);
        assert_eq!(
            moments[0].top_words.first().map(String::as_str),
            Some("KEKW")
        );
    }

    #[test]
    fn no_detection_during_warmup() {
        let mut d = MomentDetector::new(1.0);
        let moments = run(&mut d, &[5, 5, 60, 5], "x");
        assert!(moments.is_empty());
    }

    #[test]
    fn cooldown_merges_consecutive_peaks() {
        let mut d = MomentDetector::new(1.0);
        let mut buckets = vec![5; 10];
        buckets.extend([40, 45, 42]);
        let moments = run(&mut d, &buckets, "x");
        assert_eq!(moments.len(), 1);
    }

    #[test]
    fn sensitivity_changes_threshold() {
        let mut buckets = vec![8; 12];
        buckets.push(16);
        let mut low = MomentDetector::new(0.5);
        assert!(run(&mut low, &buckets, "x").is_empty());
        let mut high = MomentDetector::new(2.5);
        assert_eq!(run(&mut high, &buckets, "x").len(), 1);
    }

    #[test]
    fn gaps_insert_empty_buckets() {
        let mut d = MomentDetector::new(1.0);
        d.push(0.0, std::iter::empty());
        d.tick(100.0);
        assert!(d.history.len() >= 9);
    }

    #[test]
    fn detector_tick_emits_moment_when_spike_window_closes_in_silence() {
        let mut detector = MomentDetector::new(1.0);
        // 8 ventanas tranquilas para completar el calentamiento (WARMUP = 6).
        for bucket in 0..8 {
            let base = bucket as f64 * BUCKET_SECS;
            for k in 0..5 {
                let t = base + k as f64;
                assert!(detector.push(t, ["hola"].into_iter()).is_none());
            }
        }
        // Pico claro en la ventana 8 sin mensajes posteriores.
        let spike_base = 8.0 * BUCKET_SECS;
        for k in 0..35 {
            let t = spike_base + (k as f64) * 0.2;
            assert!(detector.push(t, ["GOLAZO"].into_iter()).is_none());
        }
        // Al pasar el tiempo sin mensajes nuevos, tick cierra la ventana y devuelve el momento.
        let moment = detector
            .tick(spike_base + BUCKET_SECS + 0.5)
            .expect("tick debe devolver el momento cuando la ventana del pico cierra en silencio");
        assert_eq!(moment.messages, 35);
        assert!((moment.start - spike_base).abs() < 1e-6);
        assert_eq!(moment.top_words.first().map(String::as_str), Some("GOLAZO"));
    }
}
