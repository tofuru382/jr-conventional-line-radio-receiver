//! Chime detection for the monitor audio's level control. Calls and
//! passenger announcements open with chimes: pure tones that hold their
//! pitch (a bell at 867 Hz, a melody stepping 440 → 494 → 785 → 588 Hz).
//! Speech never holds one frequency so exactly: its strongest harmonic moves
//! with the intonation by about 0.8 % per 10 ms, a chime's by under 0.2 %.
//!
//! Every 10 ms the strongest peak of the last 64 ms is located (to a
//! fraction of a bin); a step is steady when that peak carries a third of
//! the energy and moved less than 0.4 %. When 8 of the last 12 steps were
//! steady, those 120 ms are flagged. On decoded calls this flags all of a
//! bell chime, about 60 % of a melody chime (between its notes it is not
//! steady) and 0–7 % of speech; the level control therefore holds for a
//! while after each flag rather than acting on single flags.

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::Arc;

/// Samples per decision (10 ms at 8 kHz).
pub const HOP: usize = 80;
const WINDOW: usize = 512;
const FFT: usize = 2048;
/// Lowest peak considered (Hz): below are hum and the speech's pitch.
const LOWEST_HZ: f32 = 160.0;
/// Share of the energy in the peak (±16 bins) for a step to count.
const PEAK_SHARE: f32 = 0.35;
/// Largest relative move of the peak in one step.
const STEADY: f32 = 0.004;
/// Steps looked back over, and how many must be steady.
const SPAN: usize = 12;
const NEEDED: usize = 8;
/// Below this RMS (full scale 1) the step is silence.
const QUIET: f32 = 0.005;

pub struct ToneDetector {
    fft: Arc<dyn Fft<f32>>,
    window: [f32; WINDOW],
    /// The last [`WINDOW`] samples.
    past: VecDeque<f32>,
    pending: Vec<f32>,
    previous: Option<f32>,
    /// Steady flags of the last [`SPAN`] steps, and the decisions not yet
    /// returned (a decision may still be flagged by a later one).
    steady: VecDeque<bool>,
    flags: VecDeque<bool>,
    buffer: Vec<Complex32>,
}

impl Default for ToneDetector {
    fn default() -> Self {
        let window = std::array::from_fn(|i| {
            0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / WINDOW as f32).cos()
        });
        Self {
            fft: FftPlanner::new().plan_fft_forward(FFT),
            window,
            past: std::iter::repeat_n(0.0, WINDOW).collect(),
            pending: Vec::with_capacity(HOP),
            previous: None,
            steady: VecDeque::with_capacity(SPAN + 1),
            flags: VecDeque::new(),
            buffer: vec![Complex32::default(); FFT],
        }
    }
}

impl ToneDetector {
    /// Feeds decoded audio; returns one flag per [`HOP`] samples of it
    /// (rounded up), true where a chime is sounding.
    pub fn push(&mut self, pcm: &[i16]) -> Vec<bool> {
        for &s in pcm {
            self.pending.push(s as f32 / 32768.0);
            if self.pending.len() == HOP {
                self.step();
            }
        }
        let want = pcm.len().div_ceil(HOP);
        while self.flags.len() < want {
            // A frame that is not whole steps: the rest is undecided.
            self.flags.push_front(false);
        }
        // Decisions may be up to SPAN steps late in being flagged, but the
        // caller needs them now: return the oldest, keep none back.
        let out: Vec<bool> = self.flags.drain(..want).collect();
        out
    }

    fn step(&mut self) {
        let rms = (self.pending.iter().map(|v| v * v).sum::<f32>() / HOP as f32).sqrt();
        for &s in &self.pending {
            self.past.pop_front();
            self.past.push_back(s);
        }
        self.pending.clear();
        let peak = if rms < QUIET { None } else { self.peak() };
        let steady = match (peak, self.previous) {
            (Some(f), Some(p)) => (f - p).abs() <= STEADY * f,
            _ => false,
        };
        self.previous = peak;
        self.steady.push_back(steady);
        if self.steady.len() > SPAN {
            self.steady.pop_front();
        }
        self.flags.push_back(false);
        if self.steady.iter().filter(|&&s| s).count() >= NEEDED {
            // Flag the steps of the span still waiting to be returned.
            let n = self.flags.len().min(SPAN);
            let len = self.flags.len();
            for f in self.flags.range_mut(len - n..) {
                *f = true;
            }
        }
    }

    /// The strongest peak (Hz) when it carries [`PEAK_SHARE`] of the energy.
    fn peak(&mut self) -> Option<f32> {
        let mean = self.past.iter().sum::<f32>() / WINDOW as f32;
        for (i, b) in self.buffer.iter_mut().enumerate() {
            *b = if i < WINDOW {
                Complex32::new((self.past[i] - mean) * self.window[i], 0.0)
            } else {
                Complex32::default()
            };
        }
        self.fft.process(&mut self.buffer);
        let power: Vec<f32> = self.buffer[..FFT / 2]
            .iter()
            .map(|c| c.norm_sqr())
            .collect();
        let total: f32 = power.iter().sum();
        if total <= 0.0 {
            return None;
        }
        let low = (LOWEST_HZ * FFT as f32 / 8000.0) as usize;
        let k = (low..FFT / 2 - 1).max_by(|&a, &b| power[a].total_cmp(&power[b]))?;
        let share = power[k.saturating_sub(16)..(k + 17).min(FFT / 2)]
            .iter()
            .sum::<f32>()
            / total;
        if share < PEAK_SHARE {
            return None;
        }
        // Parabola through the log powers: the peak between bins.
        let (a, b, c) = (
            (power[k - 1] + 1e-30).ln(),
            (power[k] + 1e-30).ln(),
            (power[k + 1] + 1e-30).ln(),
        );
        let curve = a - 2.0 * b + c;
        let offset = if curve < 0.0 {
            (0.5 * (a - c) / curve).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        Some((k as f32 + offset) * 8000.0 / FFT as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, n: usize, amplitude: f32, from: usize) -> Vec<i16> {
        (from..from + n)
            .map(|i| {
                (amplitude * 32767.0 * (2.0 * std::f32::consts::PI * hz * i as f32 / 8000.0).sin())
                    as i16
            })
            .collect()
    }

    fn flags(pcm: &[i16]) -> Vec<bool> {
        let mut d = ToneDetector::default();
        pcm.chunks(320).flat_map(|f| d.push(f)).collect()
    }

    #[test]
    fn a_held_tone_is_a_chime_and_frames_keep_their_flag_count() {
        let mut pcm = tone(867.0, 8_000, 0.2, 0);
        pcm.extend(tone(440.0, 2_400, 0.2, 8_000));
        let f = flags(&pcm);
        assert_eq!(f.len(), pcm.len() / HOP);
        // After the first 120 ms, all of it.
        assert!(f[12..].iter().all(|&x| x), "{f:?}");
        let mut d = ToneDetector::default();
        for len in [100, 320, 37] {
            assert_eq!(d.push(&tone(500.0, len, 0.1, 0)).len(), len.div_ceil(HOP));
        }
    }

    #[test]
    fn a_gliding_voice_and_silence_are_not() {
        // A harmonic gliding like intonation (0.8 % per 10 ms), and silence.
        let mut phase = 0.0f32;
        let glide: Vec<i16> = (0..8_000)
            .map(|i| {
                let hz = 250.0 * 1.008f32.powf(i as f32 / 80.0);
                phase += 2.0 * std::f32::consts::PI * hz / 8000.0;
                (0.2 * 32767.0 * phase.sin()) as i16
            })
            .collect();
        assert!(flags(&glide).iter().all(|&x| !x));
        assert!(flags(&vec![0; 8_000]).iter().all(|&x| !x));
    }
}
