//! Mélange de la soundboard, indépendant de Windows (testable partout).
//! Format interne unique : 48 kHz, stéréo, f32 entrelacé.

use std::collections::VecDeque;
use std::sync::Arc;

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

/// Un son en cours de lecture.
pub struct Voice {
    /// Identifiant du son (touche) : un second appui l'arrête.
    pub id: String,
    pub samples: Arc<Vec<f32>>,
    /// Position et fin, en images (1 image = 2 échantillons).
    pub pos: usize,
    pub end: usize,
    pub start: usize,
    pub gain: f32,
    /// Envoyé dans l'appel (sinon seulement dans le casque : écoute depuis le Studio).
    pub to_call: bool,
}

impl Voice {
    pub fn new(id: String, samples: Arc<Vec<f32>>, start_s: f64, end_s: f64, gain: f32, to_call: bool) -> Voice {
        let frames = samples.len() / CHANNELS;
        let at = |s: f64| ((s.max(0.0) * RATE as f64) as usize).min(frames);
        let start = at(start_s);
        let end = if end_s > 0.0 { at(end_s).max(start) } else { frames };
        Voice { id, samples, pos: start, end, start, gain: gain.clamp(0.0, 2.0), to_call }
    }

    pub fn done(&self) -> bool {
        self.pos >= self.end
    }

    /// Progression (secondes jouées, durée totale).
    pub fn progress(&self) -> (f64, f64) {
        ((self.pos - self.start) as f64 / RATE as f64, (self.end - self.start) as f64 / RATE as f64)
    }
}

/// Mélange `frames` images des sons en cours : `call` reçoit ceux destinés à l'appel, `monitor` tous.
/// Les sons terminés sont retirés.
pub fn mix_voices(voices: &mut Vec<Voice>, frames: usize, call: &mut [f32], monitor: &mut [f32]) {
    call[..frames * CHANNELS].fill(0.0);
    monitor[..frames * CHANNELS].fill(0.0);
    for v in voices.iter_mut() {
        let n = frames.min(v.end.saturating_sub(v.pos));
        let src = &v.samples[v.pos * CHANNELS..(v.pos + n) * CHANNELS];
        for (i, s) in src.iter().enumerate() {
            let x = s * v.gain;
            monitor[i] += x;
            if v.to_call {
                call[i] += x;
            }
        }
        v.pos += n;
    }
    voices.retain(|v| !v.done());
}

/// Limiteur : attaque immédiate, relâchement doux ; évite la saturation quand voix et sons s'additionnent.
pub struct Limiter {
    env: f32,
    release: f32,
    ceiling: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        // Relâchement ≈ 150 ms à 48 kHz.
        Limiter { env: 0.0, release: (-1.0 / (0.15 * RATE as f32)).exp(), ceiling: 0.97 }
    }
}

impl Limiter {
    pub fn process(&mut self, buf: &mut [f32]) {
        for frame in buf.chunks_mut(CHANNELS) {
            let peak = frame.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            self.env = if peak > self.env { peak } else { self.env * self.release + peak * (1.0 - self.release) };
            if self.env > self.ceiling {
                let g = self.ceiling / self.env;
                for s in frame.iter_mut() {
                    *s *= g;
                }
            }
            for s in frame.iter_mut() {
                *s = s.clamp(-1.0, 1.0);
            }
        }
    }
}

/// Tampon d'échantillons entre deux horloges (micro → câble, mélange → casque).
/// Garde une latence bornée : au-delà de `max_frames`, les plus anciens sont jetés.
pub struct Ring {
    buf: VecDeque<f32>,
    max: usize,
}

impl Ring {
    pub fn new(max_frames: usize) -> Ring {
        Ring { buf: VecDeque::with_capacity(max_frames * CHANNELS * 2), max: max_frames * CHANNELS }
    }

    pub fn push(&mut self, s: &[f32]) {
        self.buf.extend(s.iter().copied());
        if self.buf.len() > self.max {
            let extra = (self.buf.len() - self.max) / CHANNELS * CHANNELS;
            self.buf.drain(..extra);
        }
    }

    /// Ajoute `gain × tampon` à `out` ; complète par du silence s'il manque des échantillons.
    pub fn add_into(&mut self, out: &mut [f32], gain: f32) {
        for o in out.iter_mut() {
            match self.buf.pop_front() {
                Some(s) => *o += s * gain,
                None => break,
            }
        }
    }

    pub fn frames(&self) -> usize {
        self.buf.len() / CHANNELS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, v: f32) -> Arc<Vec<f32>> {
        Arc::new(vec![v; frames * CHANNELS])
    }

    #[test]
    fn voices_overlap_and_finish() {
        let mut voices = vec![
            Voice::new("a".into(), tone(100, 0.25), 0.0, 0.0, 1.0, true),
            Voice::new("b".into(), tone(50, 0.25), 0.0, 0.0, 1.0, false),
        ];
        let (mut call, mut mon) = (vec![0.0; 80 * 2], vec![0.0; 80 * 2]);
        mix_voices(&mut voices, 80, &mut call, &mut mon);
        assert_eq!(mon[0], 0.5); // les deux sons
        assert_eq!(call[0], 0.25); // seulement celui envoyé dans l'appel
        assert_eq!(mon[60 * 2], 0.25); // b est fini après 50 images
        assert_eq!(voices.len(), 1);
        mix_voices(&mut voices, 80, &mut call, &mut mon);
        assert_eq!(call[19 * 2], 0.25);
        assert_eq!(call[20 * 2], 0.0);
        assert!(voices.is_empty());
    }

    #[test]
    fn trim_and_gain() {
        let v = Voice::new("a".into(), tone(RATE as usize * 2, 0.5), 0.5, 1.5, 0.5, true);
        assert_eq!(v.start, RATE as usize / 2);
        assert_eq!(v.end, RATE as usize * 3 / 2);
        assert_eq!(v.progress(), (0.0, 1.0));
        let mut voices = vec![v];
        let (mut call, mut mon) = (vec![0.0; 4], vec![0.0; 4]);
        mix_voices(&mut voices, 2, &mut call, &mut mon);
        assert_eq!(call[0], 0.25);
        // fin au-delà du fichier : bornée à la durée réelle
        let w = Voice::new("b".into(), tone(10, 0.1), 0.0, 99.0, 1.0, true);
        assert_eq!(w.end, 10);
    }

    #[test]
    fn limiter_never_clips() {
        let mut l = Limiter::default();
        let mut buf = vec![1.8f32; 2000];
        l.process(&mut buf);
        assert!(buf.iter().all(|s| s.abs() <= 0.97 + 1e-6));
        let mut quiet = vec![0.2f32; 2000];
        Limiter::default().process(&mut quiet);
        assert!(quiet.iter().all(|s| (*s - 0.2).abs() < 1e-6));
    }

    #[test]
    fn ring_bounds_latency() {
        let mut r = Ring::new(10);
        r.push(&[1.0; 30 * 2]);
        assert_eq!(r.frames(), 10);
        let mut out = vec![0.0; 12 * 2];
        r.add_into(&mut out, 0.5);
        assert_eq!(out[19], 0.5);
        assert_eq!(out[20], 0.0); // silence quand le tampon est vide
    }
}
