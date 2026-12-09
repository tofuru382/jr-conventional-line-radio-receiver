//! A sound held behind the speaker in the middle of a call: on recorded D2
//! calls a chime-like warning (“fan-fan”: 789 Hz then 586 Hz, about 0.3 s
//! each, once a second, under the talk). It is in the transmitted speech
//! (every frame decodes without errors), so it is taken out of what plays:
//! notches at its tones and their harmonics.
//!
//! Each 40 ms the core's output (looked at over 128 ms) is searched for
//! peaks standing 8 dB over their surroundings (40–100 Hz away); a peak
//! that stays within one bin (8 Hz) for 0.2 s is a held tone. A voice
//! rarely holds a pitch that exactly, but a held vowel can, so a held tone
//! is taken for the warning only when it was held at the same pitch (±1.5
//! %) before, ending 0.4–2 s earlier, and at 400 Hz or above (voices'
//! fundamentals and low harmonics hold the longest) with nothing within 15
//! dB at a half or a third of it (a voice's harmonic; a flat-voiced
//! speaker's third harmonic did recur at 469 Hz). From then on that
//! tone is notched until 3 s after it was last held. The first one or two
//! notes of each warning play (they have not recurred yet).

use super::{Biquad, Pcm};
use crate::chime::{fft, twiddles};
use std::collections::VecDeque;

const SIZE: usize = 1024;
const BIN_HZ: f32 = 8000.0 / SIZE as f32;
/// A peak stands this far (dB) above the strongest bin 40–100 Hz away…
const STANDS_DB: f32 = 8.0;
const NEAR: usize = 5;
const FAR: usize = 13;
/// …within this of the frame's strongest bin.
const LOUD_DB: f32 = 25.0;
/// Held for 0.2 s (frames).
const HELD: u64 = 5;
const LOWEST_HZ: f32 = 400.0;
const HIGHEST_HZ: f32 = 3_800.0;
/// A peak with a half or a third of its frequency this close (dB) is a
/// voice's harmonic.
const SUBHARMONIC_DB: f32 = 15.0;
/// The same tone within this fraction.
const SAME: f32 = 0.015;
/// A recurrence: the earlier hold ended this many frames before (0.4–2 s:
/// the warning's notes come back after 0.7 s; a broadcast repeats its
/// opening chime after 2.8 s or more).
const GAP: (u64, u64) = (10, 50);
/// Notched until 3 s after last held.
const HOLD: u64 = 75;
/// Notch width (−3 dB), Hz (the codec wobbles a tone by about ±30 Hz).
const WIDTH: f64 = 70.0;

/// A peak followed from frame to frame.
struct Run {
    bin: usize,
    start: u64,
    last: u64,
}

pub(super) struct Background {
    past: VecDeque<f32>,
    window: Vec<f32>,
    twiddles: Vec<(f32, f32)>,
    re: Vec<f32>,
    im: Vec<f32>,
    runs: Vec<Run>,
    /// Holds that ended: frequency and last frame.
    ended: VecDeque<(f32, u64)>,
    /// Tones notched: frequency, first and last frame (key).
    tones: Vec<(f32, u64, u64)>,
    notches: Vec<Notch>,
}
struct Notch {
    hz: f32,
    filter: Biquad,
    on: bool,
    /// The notched share at the end of the last frame.
    share: f32,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            past: std::iter::repeat_n(0.0, SIZE).collect(),
            window: (0..SIZE)
                .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / SIZE as f32).cos())
                .collect(),
            twiddles: twiddles(SIZE),
            re: vec![0.0; SIZE],
            im: vec![0.0; SIZE],
            runs: Vec::new(),
            ended: VecDeque::new(),
            tones: Vec::new(),
            notches: Vec::new(),
        }
    }
}

impl Background {
    /// Looks at the core's frame `key`.
    pub(super) fn push(&mut self, pcm: &Pcm, key: u64) {
        for &s in pcm {
            self.past.pop_front();
            self.past.push_back(s as f32 / 32768.0);
        }
        for (i, &v) in self.past.iter().enumerate() {
            self.re[i] = v * self.window[i];
            self.im[i] = 0.0;
        }
        fft(&self.twiddles, &mut self.re, &mut self.im);
        let db: Vec<f32> = (0..SIZE / 2)
            .map(|k| 10.0 * (self.re[k] * self.re[k] + self.im[k] * self.im[k] + 1e-12).log10())
            .collect();
        let top = db.iter().copied().fold(f32::MIN, f32::max);
        let low = (LOWEST_HZ / BIN_HZ) as usize;
        let high = (HIGHEST_HZ / BIN_HZ) as usize;
        let peaks: Vec<usize> = (low..high)
            .filter(|&k| {
                let around = db[k - FAR..=k - NEAR]
                    .iter()
                    .chain(&db[k + NEAR..=k + FAR])
                    .copied()
                    .fold(f32::MIN, f32::max);
                db[k] >= db[k - 1]
                    && db[k] >= db[k + 1]
                    && db[k] > top - LOUD_DB
                    && db[k] - around > STANDS_DB
            })
            .collect();
        // Follow the runs; one that lost its peak has ended.
        let mut next = Vec::with_capacity(peaks.len());
        for &k in &peaks {
            let start = self
                .runs
                .iter()
                .find(|r| r.bin.abs_diff(k) <= 1)
                .map_or(key, |r| r.start);
            next.push(Run {
                bin: k,
                start,
                last: key,
            });
        }
        for r in &self.runs {
            if r.last + 1 - r.start >= HELD
                && !next
                    .iter()
                    .any(|n| n.start == r.start && n.bin.abs_diff(r.bin) <= 1)
            {
                self.ended.push_back((r.bin as f32 * BIN_HZ, r.last));
            }
        }
        self.runs = next;
        while self.ended.front().is_some_and(|e| e.1 + GAP.1 < key) {
            self.ended.pop_front();
        }
        for r in &self.runs {
            let hz = r.bin as f32 * BIN_HZ;
            let held = key + 1 - r.start;
            if let Some(t) = self
                .tones
                .iter_mut()
                .find(|t| (t.0 - hz).abs() <= SAME * t.0)
            {
                // A tone already notched: held again (even briefly).
                if held >= 2 {
                    t.2 = t.2.max(key + HOLD);
                }
                continue;
            }
            let recurred = self.ended.iter().any(|&(f, last)| {
                (f - hz).abs() <= SAME * hz && last + GAP.0 <= r.start && last + GAP.1 >= r.start
            });
            // A voice's harmonic has its fundamental below it (at a half or
            // a third, within 15 dB); the warning's tones stand alone.
            let harmonic = [2, 3].iter().any(|&d| {
                let c = (r.bin as f32 / d as f32).round() as usize;
                db[c - 1..=c + 1]
                    .iter()
                    .any(|&v| v > db[r.bin] - SUBHARMONIC_DB)
            });
            if held >= HELD && recurred && !harmonic {
                // From the frame before this hold began (still to play).
                self.tones.push((hz, r.start.saturating_sub(1), key + HOLD));
            }
        }
    }

    /// Whether a recurring tone is being notched (then held tones are the
    /// warning, not chimes).
    pub(super) fn notching(&self, key: u64) -> bool {
        self.tones.iter().any(|t| t.1 <= key && t.2 >= key)
    }

    /// Notches the tones out of frame `key` as it plays.
    pub(super) fn apply(&mut self, pcm: &mut Pcm, key: u64) {
        self.tones.retain(|t| t.2 >= key);
        for &(hz, from, _) in &self.tones {
            if from > key {
                continue;
            }
            let mut h = hz;
            while h < HIGHEST_HZ {
                if !self.notches.iter().any(|n| (n.hz - h).abs() < 1.0) {
                    self.notches.push(Notch {
                        hz: h,
                        filter: Biquad::new(notch(h as f64, WIDTH)),
                        on: true,
                        share: 0.0,
                    });
                }
                h += hz;
            }
        }
        for n in &mut self.notches {
            n.on = self.tones.iter().any(|&(hz, from, _)| {
                let k = (n.hz / hz).round();
                from <= key && k >= 1.0 && (n.hz - k * hz).abs() < 1.0
            });
        }
        if self.notches.is_empty() {
            return;
        }
        let len = pcm.len() as f32;
        for (i, v) in pcm.iter_mut().enumerate() {
            let mut x = *v as f64;
            for n in &mut self.notches {
                let target = if n.on { 1.0 } else { 0.0 };
                let share = n.share + (target - n.share) * (i + 1) as f32 / len;
                let y = n.filter.step(x);
                x += (y - x) * share as f64;
            }
            *v = x.round().clamp(-32768.0, 32767.0) as i16;
        }
        // Glided in or out over this frame.
        for n in &mut self.notches {
            n.share = if n.on { 1.0 } else { 0.0 };
        }
        self.notches.retain(|n| n.on);
    }

    #[cfg(test)]
    pub(super) fn notched(&self) -> Vec<f32> {
        self.tones.iter().map(|t| t.0).collect()
    }
}

/// A biquad notch at `hz` (8 kHz rate), `width` Hz wide at −3 dB, with
/// unity gain away from it.
fn notch(hz: f64, width: f64) -> [f64; 5] {
    let w = 2.0 * std::f64::consts::PI * hz / 8000.0;
    let r = 1.0 - std::f64::consts::PI * width / 8000.0;
    let (b1, a1, a2) = (-2.0 * w.cos(), -2.0 * r * w.cos(), r * r);
    // Normalised at 0 Hz, or at 4 kHz for a notch above 2 kHz.
    let g = if hz < 2000.0 {
        (1.0 + a1 + a2) / (2.0 + b1)
    } else {
        (1.0 - a1 + a2) / (2.0 - b1)
    };
    [g, g * b1, g, a1, a2]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 40 ms frames of `f(t)` (seconds), 8 kHz.
    fn frames(seconds: f64, f: impl Fn(f64) -> f64) -> Vec<Pcm> {
        (0..(seconds / 0.04) as usize)
            .map(|k| std::array::from_fn(|i| f((k * 320 + i) as f64 / 8000.0).round() as i16))
            .collect()
    }
    fn sine(hz: f64, t: f64) -> f64 {
        (2.0 * std::f64::consts::PI * hz * t).sin()
    }
    /// The warning: 789 Hz then 586 Hz, 0.3 s each, every second, under a
    /// gliding “voice”.
    fn warning(t: f64) -> f64 {
        let phase = t % 1.0;
        let tone = if phase < 0.3 {
            sine(789.0, t)
        } else if phase < 0.6 {
            sine(586.0, t)
        } else {
            0.0
        };
        let pitch = 140.0 + 40.0 * (t * 1.3).sin();
        let voice: f64 = (1..12)
            .map(|h| sine(pitch * h as f64 + 3.0 * (t * 7.0).sin() * h as f64, t) / h as f64)
            .sum();
        4000.0 * tone + 3000.0 * voice
    }
    fn level(x: &[i16], hz: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (n, &v) in x.iter().enumerate() {
            let p = 2.0 * std::f64::consts::PI * hz * n as f64 / 8000.0;
            re += v as f64 * p.cos();
            im += v as f64 * p.sin();
        }
        2.0 * (re * re + im * im).sqrt() / x.len() as f64
    }

    #[test]
    fn a_recurring_warning_is_notched_and_a_voice_is_not() {
        let mut b = Background::default();
        let mut out = Vec::new();
        for (key, f) in frames(6.0, warning).iter().enumerate() {
            b.push(f, key as u64);
            let mut pcm = *f;
            b.apply(&mut pcm, key as u64);
            out.extend(pcm);
        }
        let mut found = b.notched();
        found.sort_by(f32::total_cmp);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            (found[0] - 586.0).abs() < 8.0 && (found[1] - 789.0).abs() < 8.0,
            "{found:?}"
        );
        // The last 3 s: both tones 25 dB down or more.
        let input: Vec<i16> = frames(6.0, warning).concat();
        let tail = 3 * 8000..6 * 8000;
        for hz in [789.0, 586.0] {
            let (a, b) = (
                level(&input[tail.clone()], hz),
                level(&out[tail.clone()], hz),
            );
            assert!(b < a * 0.056, "{hz}: {a} {b}");
        }
        // A voice alone (gliding) holds nothing.
        let mut b = Background::default();
        let voice = frames(6.0, |t| {
            warning(t)
                - 4000.0 * {
                    let phase = t % 1.0;
                    if phase < 0.3 {
                        sine(789.0, t)
                    } else if phase < 0.6 {
                        sine(586.0, t)
                    } else {
                        0.0
                    }
                }
        });
        for (key, f) in voice.iter().enumerate() {
            b.push(f, key as u64);
        }
        assert!(b.notched().is_empty(), "{:?}", b.notched());
    }

    #[test]
    fn a_chime_repeated_after_a_pause_is_not_taken_for_the_warning() {
        // A melody (0.45 s notes), then again 4.6 s later.
        let melody = |t: f64| {
            let t = if t >= 4.6 { t - 4.6 } else { t };
            let hz = match (t / 0.45) as usize {
                0 => 440.0,
                1 => 494.0,
                2 => 659.0,
                3..=5 => 880.0,
                _ => return 0.0,
            };
            8000.0 * sine(hz, t)
        };
        let mut b = Background::default();
        for (key, f) in frames(8.0, melody).iter().enumerate() {
            b.push(f, key as u64);
        }
        assert!(b.notched().is_empty(), "{:?}", b.notched());
    }
}
