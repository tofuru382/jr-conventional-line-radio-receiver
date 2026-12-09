//! AI noise reduction for the monitor audio, second version (recordings keep
//! the decoder's output). RNNoise (nnnoiseless, a small recurrent network
//! trained on speech and noise) works at 48 kHz, so the 8 kHz speech is
//! resampled up, cleaned in 10 ms frames and resampled back.
//!
//! The first version (2864536, reverted in e71e9e3) made voices robotic and
//! muffled, made the volume pump and changed the chimes' sound. RNNoise was
//! trained on full-band speech: on band-limited, vocoded speech its cleaning
//! takes parts of the voice, and it treats a chime's pure tones as noise.
//! This version therefore never replaces the voice: the original passes
//! through unchanged whenever the network hears speech, the audio is loud
//! (within 15 dB of the speaker) or it is tonal (a chime, an alarm, a held
//! vowel). Only the gaps between words take the network's cleaned audio,
//! with a fifth of the original kept so nothing is cut to silence. The page's
//! level control is not involved (that made the volume pump).
//!
//! 15 ms of delay; about 1 % of one desktop core per listened channel.

use nnnoiseless::DenoiseState;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// 8 kHz to 48 kHz.
const RATIO: usize = 6;
/// 8 kHz samples per network frame (10 ms).
pub const CHUNK: usize = DenoiseState::FRAME_SIZE / RATIO;
/// Interpolation and decimation low-pass at 48 kHz.
const TAPS: usize = 241;
/// 8 kHz input samples each 48 kHz output depends on.
const SPAN: usize = TAPS.div_ceil(RATIO);
/// The cleaned audio lags the input by both filters' group delay and one
/// network frame (8 kHz samples).
pub const DELAY: usize = (TAPS - 1) / RATIO + CHUNK;
/// Share of the original kept in the gaps between words (about −14 dB).
const FLOOR: f32 = 0.2;
/// The network's speech probability from which the original passes alone.
const SPEECH: f32 = 0.5;
/// Within this of the speaker's recent level (15 dB, as power): loud enough
/// to be speech whatever the network says.
const LOUD: f32 = 0.0316;
/// The speaker's level follows louder frames at once and falls by 0.05 dB
/// per 10 ms frame (5 dB a second), so it outlasts the gaps between words
/// instead of sinking to the background it is compared with.
const LEVEL_FALL: f32 = 0.9886;
/// Share of one spectral peak in the band's power from which a frame is a
/// tone (a chime or an alarm), left as it is.
const TONAL: f32 = 0.35;
/// Per 10 ms frame, how far the mix may move towards cleaning (it moves
/// back to the original at once): about 60 ms from original to cleaned.
const RELEASE: f32 = 0.15;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether the monitor audio is cleaned (set by the page).
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Windowed-sinc (Blackman) low-pass, cut-off 3.7 kHz at 48 kHz.
fn low_pass() -> &'static [f32; TAPS] {
    static TAPS_: OnceLock<[f32; TAPS]> = OnceLock::new();
    TAPS_.get_or_init(|| {
        let fc = 3700.0 / 48_000.0;
        let mid = (TAPS - 1) as f64 / 2.0;
        let mut h = [0.0f32; TAPS];
        let mut sum = 0.0;
        for (i, tap) in h.iter_mut().enumerate() {
            let m = i as f64 - mid;
            let sinc = if m == 0.0 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * m).sin() / (std::f64::consts::PI * m)
            };
            let w = 2.0 * std::f64::consts::PI * i as f64 / (TAPS - 1) as f64;
            let v = sinc * (0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos());
            *tap = v as f32;
            sum += v;
        }
        // Unity gain at DC.
        for tap in &mut h {
            *tap /= sum as f32;
        }
        h
    })
}

/// Share of the strongest spectral peak (three DFT bins, 300–3400 Hz) in the
/// band's power over the last 256 samples (32 ms): near 1 for a pure tone,
/// small for noise and for speech with several harmonics.
fn tonality(history: &VecDeque<f32>) -> f32 {
    const N: usize = 256;
    if history.len() < N {
        return 0.0;
    }
    let x: Vec<f32> = history.iter().skip(history.len() - N).copied().collect();
    // Bins 10..=109 at 31.25 Hz: 312–3406 Hz.
    let power: Vec<f32> = (10..=109)
        .map(|k| {
            let (mut re, mut im) = (0.0f32, 0.0f32);
            for (n, &v) in x.iter().enumerate() {
                let w = 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / N as f32).cos();
                let phase = std::f32::consts::TAU * (k * n) as f32 / N as f32;
                re += w * v * phase.cos();
                im -= w * v * phase.sin();
            }
            re * re + im * im
        })
        .collect();
    let total: f32 = power.iter().sum();
    if total <= 0.0 {
        return 0.0;
    }
    let peak = power
        .windows(3)
        .map(|w| w.iter().sum::<f32>())
        .fold(0.0, f32::max);
    peak / total
}

/// One stream (one channel's call); a new call starts a new one.
pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    /// The last [`SPAN`] input samples, newest last.
    low: VecDeque<f32>,
    /// The input, delayed to line up with the cleaned audio.
    dry: VecDeque<f32>,
    /// The last 256 input samples, for the tone check.
    recent: VecDeque<f32>,
    /// Share of the original at the end of the last frame (1 = untouched).
    mix: f32,
    /// The speaker's recent level (mean square of a loud 10 ms frame).
    level: f32,
    /// The last `TAPS - 1` cleaned 48 kHz samples, newest last.
    high: Vec<f32>,
    pending: Vec<f32>,
    out: VecDeque<i16>,
    up: [f32; DenoiseState::FRAME_SIZE],
    clean: [f32; DenoiseState::FRAME_SIZE],
    /// Samples cleaned by this stream.
    samples: u64,
}

impl Default for Denoiser {
    fn default() -> Self {
        Self {
            state: DenoiseState::new(),
            low: std::iter::repeat_n(0.0, SPAN).collect(),
            dry: std::iter::repeat_n(0.0, DELAY).collect(),
            recent: VecDeque::with_capacity(257),
            // A call starts untouched until the network has heard it.
            mix: 1.0,
            level: 0.0,
            high: vec![0.0; TAPS - 1],
            pending: Vec::with_capacity(CHUNK),
            out: VecDeque::new(),
            up: [0.0; DenoiseState::FRAME_SIZE],
            clean: [0.0; DenoiseState::FRAME_SIZE],
            samples: 0,
        }
    }
}

impl Denoiser {
    /// Cleans `pcm` in place (same length, delayed by [`DELAY`] samples).
    pub fn process(&mut self, pcm: &mut [i16]) {
        self.samples += pcm.len() as u64;
        for &s in pcm.iter() {
            self.pending.push(s as f32);
            if self.pending.len() == CHUNK {
                self.frame();
            }
        }
        // Only a frame that is not whole 10 ms chunks can find too little
        // ready; the shortfall is silence before it.
        while self.out.len() < pcm.len() {
            self.out.push_front(0);
        }
        for s in pcm.iter_mut() {
            *s = self.out.pop_front().unwrap_or_default();
        }
    }

    /// Samples cleaned by this stream so far.
    pub fn samples(&self) -> u64 {
        self.samples
    }

    fn frame(&mut self) {
        let h = low_pass();
        let power = self.pending.iter().map(|x| x * x).sum::<f32>() / CHUNK as f32;
        // Interpolate: each input sample makes RATIO outputs (polyphase).
        for (n, &x) in self.pending.iter().enumerate() {
            self.low.pop_front();
            self.low.push_back(x);
            self.dry.push_back(x);
            if self.recent.len() == 256 {
                self.recent.pop_front();
            }
            self.recent.push_back(x);
            for p in 0..RATIO {
                let mut acc = 0.0;
                let mut k = p;
                let mut j = 0;
                while k < TAPS {
                    acc += h[k] * self.low[SPAN - 1 - j];
                    k += RATIO;
                    j += 1;
                }
                self.up[n * RATIO + p] = acc * RATIO as f32;
            }
        }
        self.pending.clear();
        let speech = self.state.process_frame(&mut self.clean, &self.up);
        // What this frame is: speech, loud or tonal frames pass untouched.
        self.level = (self.level * LEVEL_FALL).max(power);
        let keep = speech >= SPEECH
            || (power > 0.0 && power >= self.level * LOUD && self.level > 1e4)
            || tonality(&self.recent) >= TONAL;
        let target = if keep { 1.0 } else { FLOOR };
        // Back to the original at once; towards cleaning gradually.
        let mix = if target >= self.mix {
            target
        } else {
            (self.mix - RELEASE).max(target)
        };
        // Decimate (low-pass, then every RATIO-th sample) and cross-fade
        // between the cleaned audio and the original across the frame.
        let base = self.high.len();
        self.high.extend_from_slice(&self.clean);
        for i in 0..CHUNK {
            let at = base + i * RATIO;
            let mut wet = 0.0;
            for (k, c) in h.iter().enumerate() {
                wet += c * self.high[at - k];
            }
            let dry = self.dry.pop_front().unwrap_or(0.0);
            let share = self.mix + (mix - self.mix) * (i + 1) as f32 / CHUNK as f32;
            let v = share * dry + (1.0 - share) * wet;
            self.out
                .push_back(v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
        }
        self.mix = mix;
        let used = self.high.len() - (TAPS - 1);
        self.high.drain(..used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt()
    }
    /// Deterministic white noise.
    fn noise(n: usize, amplitude: f64, seed: u32) -> Vec<i16> {
        let mut seed = seed;
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                ((seed as f64 / u32::MAX as f64 * 2.0 - 1.0) * amplitude) as i16
            })
            .collect()
    }
    fn run(input: &[i16]) -> Vec<i16> {
        let mut d = Denoiser::default();
        let mut out = Vec::new();
        for frame in input.chunks(320) {
            let mut pcm = frame.to_vec();
            d.process(&mut pcm);
            assert_eq!(pcm.len(), frame.len());
            out.extend(pcm);
        }
        out
    }

    #[test]
    fn quiet_noise_between_words_is_turned_down_but_not_cut() {
        // Loud "words" (a vowel-like harmonic mix in noise) with quiet noise
        // between them, 1 s each.
        let background = noise(8_000 * 6, 300.0, 7);
        let words = noise(8_000 * 6, 3_000.0, 11);
        let input: Vec<i16> = (0..8_000 * 6)
            .map(|i| {
                if (i / 8_000) % 2 == 1 {
                    let t = i as f64 / 8_000.0;
                    let vowel = (1..6)
                        .map(|h| (std::f64::consts::TAU * 140.0 * h as f64 * t).sin() / h as f64)
                        .sum::<f64>();
                    (vowel * 4_000.0 + words[i] as f64 * 0.2) as i16
                } else {
                    background[i]
                }
            })
            .collect();
        let out = run(&input);
        // The last gap (4–5 s), after the stream has heard a speaker; the
        // output lags by DELAY.
        let (from, to) = (4 * 8_000 + 2_000, 5 * 8_000 - 200);
        let before = rms(&input[from..to]);
        let after = rms(&out[from + DELAY..to + DELAY]);
        assert!(after < before * 0.5, "{before} {after}");
        assert!(after > before * 0.1, "{before} {after}");
    }

    #[test]
    fn loud_speech_and_tones_pass_unchanged() {
        // A loud vowel-like sound and a pure 789 Hz tone (an alarm or chime
        // note), each after a quiet lead-in: the output is the input, delayed.
        for tone in [false, true] {
            let input: Vec<i16> = (0..8_000 * 2)
                .map(|i| {
                    let t = i as f64 / 8_000.0;
                    let v = if tone {
                        (std::f64::consts::TAU * 789.0 * t).sin() * 6_000.0
                    } else {
                        (1..8)
                            .map(|h| {
                                (std::f64::consts::TAU * 120.0 * h as f64 * t).sin() / h as f64
                            })
                            .sum::<f64>()
                            * 5_000.0
                    };
                    if i < 4_000 {
                        (v * 0.05) as i16
                    } else {
                        v as i16
                    }
                })
                .collect();
            let out = run(&input);
            // Well into the loud part: sample for sample the original.
            let span = 8_000 + DELAY..8_000 * 2;
            let error: Vec<i16> = span
                .clone()
                .map(|i| out[i].saturating_sub(input[i - DELAY]))
                .collect();
            assert!(
                rms(&error) < rms(&out[span]) * 0.02,
                "tone {tone}: {}",
                rms(&error)
            );
        }
    }

    #[test]
    fn odd_frame_lengths_come_back_whole() {
        let mut d = Denoiser::default();
        for len in [100, 320, 37, 80, 400] {
            let mut pcm = noise(len, 1_000.0, 3);
            d.process(&mut pcm);
            assert_eq!(pcm.len(), len);
        }
    }

    #[test]
    fn the_resampling_alone_passes_speech_frequencies() {
        let h = low_pass();
        let gain_at = |f: f64| {
            let (mut re, mut im) = (0.0, 0.0);
            for (k, &c) in h.iter().enumerate() {
                let w = 2.0 * std::f64::consts::PI * f / 48_000.0 * k as f64;
                re += c as f64 * w.cos();
                im -= c as f64 * w.sin();
            }
            (re * re + im * im).sqrt()
        };
        assert!((gain_at(1_000.0) - 1.0).abs() < 0.01);
        assert!((gain_at(3_000.0) - 1.0).abs() < 0.05);
        assert!(gain_at(4_600.0) < 0.01);
    }
}
