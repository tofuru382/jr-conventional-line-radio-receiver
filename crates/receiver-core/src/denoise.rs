//! AI noise reduction for the monitor audio (the channel being listened to;
//! recordings keep the decoder's output). RNNoise (nnnoiseless, a small
//! recurrent network trained on speech and noise) works on 48 kHz, so the
//! 8 kHz speech is resampled up, cleaned in 10 ms frames and resampled back.
//! The cleaned audio is mixed half and half with the original (a little more
//! of the original while the network hears speech): fully cleaned (10–13 dB
//! less noise between words) voices sounded processed, and half and half was
//! picked by ear as the least so. The noise between words is a few dB lower,
//! and quiet syllables the network would take are not lost. Each 10 ms also gets the network's probability that it is
//! speech, which the page's level control uses to tell the speaker from the
//! background.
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
const DELAY: usize = (TAPS - 1) / RATIO + CHUNK;
/// The cleaned audio's share: half (fully cleaned, voices sounded
/// processed; with half of the original they did not, in listening tests).
const WET: f32 = 0.5;
/// The original mixed back: this much always…
const DRY: f32 = 0.55;
/// …and this much more in proportion to the speech probability.
const DRY_SPEECH: f32 = 0.125;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether voice plays as the CELP core decodes it, without the learned
/// resynthesis (live audio and recordings alike; chimes always do). The
/// resynthesis is smoother, but it shapes each frame from those around it,
/// which some voices hear as an echo.
pub fn set_plain_voice(on: bool) {
    jr_conventional_voice::rendering::set_plain(on);
}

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

/// One stream (one channel's call); a new call starts a new one.
pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    /// The last [`SPAN`] input samples, newest last.
    low: VecDeque<f32>,
    /// The input, delayed to line up with the cleaned audio.
    dry: VecDeque<f32>,
    /// The mix of the original at the end of the last frame, and of the
    /// network's output.
    mix: f32,
    wet: f32,
    /// The current frame passes as it is.
    passing: bool,
    /// The last `TAPS - 1` cleaned 48 kHz samples, newest last.
    high: Vec<f32>,
    pending: Vec<f32>,
    /// Cleaned 8 kHz samples with the speech probability of their frame.
    out: VecDeque<(i16, f32)>,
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
            mix: DRY,
            wet: WET,
            passing: false,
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
    /// Cleans `pcm` in place (same length, delayed by the filters) and
    /// returns the speech probability of each [`CHUNK`] samples of it. A
    /// `chime` frame passes as it is (only delayed like the rest): the
    /// network takes a held tone for noise and fades it out.
    pub fn process(&mut self, pcm: &mut [i16], chime: bool) -> Vec<f32> {
        self.samples += pcm.len() as u64;
        self.passing = chime;
        for &s in pcm.iter() {
            self.pending.push(s as f32);
            if self.pending.len() == CHUNK {
                self.frame();
            }
        }
        // Only a frame that is not whole 10 ms chunks can find too little
        // ready; the shortfall is silence before it.
        while self.out.len() < pcm.len() {
            self.out.push_front((0, 0.0));
        }
        let mut speech = Vec::with_capacity(pcm.len().div_ceil(CHUNK));
        for (i, s) in pcm.iter_mut().enumerate() {
            let (v, p) = self.out.pop_front().unwrap_or_default();
            *s = v;
            if i % CHUNK == 0 {
                speech.push(p);
            }
        }
        speech
    }

    /// Samples cleaned by this stream so far.
    pub fn samples(&self) -> u64 {
        self.samples
    }

    fn frame(&mut self) {
        let h = low_pass();
        // Interpolate: each input sample makes RATIO outputs (polyphase).
        for (n, &x) in self.pending.iter().enumerate() {
            self.low.pop_front();
            self.low.push_back(x);
            self.dry.push_back(x);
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
        // Decimate (low-pass, then every RATIO-th sample) and mix back some
        // of the original, gliding to this frame's share.
        let (mix, wet) = if self.passing {
            (1.0, 0.0)
        } else {
            (DRY + DRY_SPEECH * speech, WET)
        };
        let base = self.high.len();
        self.high.extend_from_slice(&self.clean);
        for i in 0..CHUNK {
            let at = base + i * RATIO;
            let mut acc = 0.0;
            for (k, c) in h.iter().enumerate() {
                acc += c * self.high[at - k];
            }
            let along = (i + 1) as f32 / CHUNK as f32;
            acc *= self.wet + (wet - self.wet) * along;
            let share = self.mix + (mix - self.mix) * along;
            acc += share * self.dry.pop_front().unwrap_or(0.0);
            let v = acc.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            self.out.push_back((v, speech));
        }
        self.mix = mix;
        self.wet = wet;
        let keep = self.high.len() - (TAPS - 1);
        self.high.drain(..keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }
    /// Deterministic white noise.
    fn noise(n: usize, amplitude: f64) -> Vec<i16> {
        let mut seed = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                ((seed as f64 / u32::MAX as f64 * 2.0 - 1.0) * amplitude) as i16
            })
            .collect()
    }

    #[test]
    fn noise_alone_is_turned_down_and_frames_keep_their_length() {
        let mut d = Denoiser::default();
        let input = noise(8_000 * 3, 3_000.0);
        let mut out = Vec::new();
        let mut speech = Vec::new();
        for frame in input.chunks(320) {
            let mut pcm = frame.to_vec();
            speech.extend(d.process(&mut pcm, false));
            assert_eq!(pcm.len(), frame.len());
            out.extend(pcm);
        }
        assert_eq!(speech.len(), input.len() / CHUNK);
        // After the network has settled (the last 2 s).
        let (a, b) = (rms(&input[8_000..]), rms(&out[8_000..]));
        assert!(b < a * 0.85, "{a} {b}");
        // The original mixed back keeps a floor (about −5 dB).
        assert!(b > a * 0.5, "{a} {b}");
        assert!(speech[100..].iter().all(|&p| p < 0.5));
    }

    #[test]
    fn odd_frame_lengths_come_back_whole() {
        let mut d = Denoiser::default();
        for len in [100, 320, 37, 80, 400] {
            let mut pcm = noise(len, 1_000.0);
            let speech = d.process(&mut pcm, false);
            assert_eq!(pcm.len(), len);
            assert_eq!(speech.len(), len.div_ceil(CHUNK));
        }
    }

    #[test]
    fn the_original_mixed_back_lines_up_with_the_cleaned_audio() {
        // An impulse comes out once, DELAY samples later (the network's own
        // part and the mixed-back original at the same place).
        let mut d = Denoiser::default();
        let mut pcm = vec![0i16; 1_600];
        pcm[800] = 20_000;
        d.process(&mut pcm, false);
        let peak = (0..pcm.len())
            .max_by_key(|&i| pcm[i].unsigned_abs())
            .unwrap();
        assert!((peak as i64 - (800 + DELAY) as i64).abs() <= 1, "{peak}");
    }

    #[test]
    fn a_chime_passes_as_it_is_only_delayed() {
        // A held tone the network would fade out as noise.
        let tone: Vec<i16> = (0..8_000)
            .map(|i| {
                (8_000.0 * (2.0 * std::f32::consts::PI * 867.0 * i as f32 / 8000.0).sin()) as i16
            })
            .collect();
        let mut d = Denoiser::default();
        let mut out = Vec::new();
        for f in tone.chunks(320) {
            let mut pcm = f.to_vec();
            d.process(&mut pcm, true);
            out.extend(pcm);
        }
        // After the first frame's glide: the input, DELAY samples later.
        for i in 640..out.len() {
            assert!((out[i] as i32 - tone[i - DELAY] as i32).abs() <= 1, "{i}");
        }
    }

    #[test]
    fn the_resampling_alone_passes_speech_frequencies() {
        // The filters (not the network): a 1 kHz tone through interpolation
        // and decimation keeps its level.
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
