//! Chimes in the CELP core's output. Calls and passenger announcements open
//! with chimes: pure tones held at one pitch (a bell at 867 Hz, a melody
//! stepping 440 → 494 → 785 → 588 Hz). The learned resynthesis is made for
//! speech: it draws a held note down by 8–11 dB and, looking at the frames
//! around it, lets the neighbouring notes sound into it (an echo). So the
//! synthesis plays chimes as the CELP core decodes them (see
//! `synthesis::Pipeline`).
//!
//! Every 10 ms the strongest peak of the last 64 ms is located (to a
//! fraction of a bin); a step is steady when that peak carries a third of
//! the energy and moved less than 0.4 % (or carries 85 % of it with its
//! second harmonic under −21 dB: a two-tone chime). A frame is a chime when 8 of the
//! last 12 steps were steady (speech moves about 0.8 % per step) and the
//! peak has no fundamental below it (a held vowel's strongest harmonic does).

use std::collections::VecDeque;

const HOP: usize = 80;
const WINDOW: usize = 512;
const SIZE: usize = 1024;
const LOWEST_HZ: f32 = 160.0;
const PEAK_SHARE: f32 = 0.35;
const STEADY: f32 = 0.004;
const SPAN: usize = 12;
const NEEDED: usize = 8;
const QUIET: f32 = 0.005;
/// A peak with this much power (−15 dB) at a half or a third of its
/// frequency is a voice's harmonic, not a chime.
const SUBHARMONIC: f32 = 0.03;
/// A peak with this share of the energy is a pure tone even while it moves
/// (a two-tone chime alternating every 50 ms).
const PURE: f32 = 0.85;
/// …with its second harmonic under −21 dB (a voice's is at −12 to −20 dB).
const OVERTONE: f32 = 0.008;

pub(crate) struct ChimeDetector {
    window: Vec<f32>,
    past: VecDeque<f32>,
    previous: Option<f32>,
    steady: VecDeque<bool>,
    twiddles: Vec<(f32, f32)>,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Default for ChimeDetector {
    fn default() -> Self {
        let window = (0..WINDOW)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / WINDOW as f32).cos())
            .collect();
        let twiddles = twiddles(SIZE);
        Self {
            window,
            past: std::iter::repeat_n(0.0, WINDOW).collect(),
            previous: None,
            steady: VecDeque::with_capacity(SPAN + 1),
            twiddles,
            re: vec![0.0; SIZE],
            im: vec![0.0; SIZE],
        }
    }
}

impl ChimeDetector {
    /// Feeds one decoded frame; true when a chime sounds in it.
    pub(crate) fn push(&mut self, pcm: &[i16; 320]) -> bool {
        let mut chime = false;
        for hop in pcm.chunks(HOP) {
            let mut energy = 0.0;
            for &s in hop {
                let v = s as f32 / 32768.0;
                energy += v * v;
                self.past.pop_front();
                self.past.push_back(v);
            }
            let rms = (energy / HOP as f32).sqrt();
            let peak = if rms < QUIET { None } else { self.peak() };
            let steady = match (peak, self.previous) {
                (Some((_, true)), _) => true,
                (Some((f, _)), Some(p)) => (f - p).abs() <= STEADY * f,
                _ => false,
            };
            self.previous = peak.map(|(f, _)| f);
            self.steady.push_back(steady);
            if self.steady.len() > SPAN {
                self.steady.pop_front();
            }
            chime |= self.steady.iter().filter(|&&s| s).count() >= NEEDED;
        }
        chime
    }

    fn peak(&mut self) -> Option<(f32, bool)> {
        let mean = self.past.iter().sum::<f32>() / WINDOW as f32;
        for i in 0..SIZE {
            self.re[i] = if i < WINDOW {
                (self.past[i] - mean) * self.window[i]
            } else {
                0.0
            };
            self.im[i] = 0.0;
        }
        fft(&self.twiddles, &mut self.re, &mut self.im);
        let power: Vec<f32> = (0..SIZE / 2)
            .map(|k| self.re[k] * self.re[k] + self.im[k] * self.im[k])
            .collect();
        let total: f32 = power.iter().sum();
        if total <= 0.0 {
            return None;
        }
        let low = (LOWEST_HZ * SIZE as f32 / 8000.0) as usize;
        let k = (low..SIZE / 2 - 1).max_by(|&a, &b| power[a].total_cmp(&power[b]))?;
        // The peak: ±31 Hz (a windowed tone's main lobe and the codec's wobble).
        let lobe = 31 * SIZE / 8000;
        let share = power[k.saturating_sub(lobe)..(k + lobe + 1).min(SIZE / 2)]
            .iter()
            .sum::<f32>()
            / total;
        if share < PEAK_SHARE {
            return None;
        }
        // A voice's strongest harmonic has its fundamental below it (at a
        // half or a third); a chime's tone stands alone.
        for divisor in [2, 3] {
            let centre = k / divisor;
            let reach = (centre / 30).max(1);
            let below = power[centre - reach..=centre + reach]
                .iter()
                .copied()
                .fold(0.0, f32::max);
            if below > power[k] * SUBHARMONIC {
                return None;
            }
        }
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
        // A pure tone has next to nothing at twice its frequency; a voice
        // whose fundamental stands out still has its second harmonic.
        let second = power[(2 * k).min(SIZE / 2 - 3) - 2..=(2 * k).min(SIZE / 2 - 3) + 2]
            .iter()
            .copied()
            .fold(0.0, f32::max);
        let pure = share >= PURE && (2 * k + 3 >= SIZE / 2 || second < power[k] * OVERTONE);
        Some(((k as f32 + offset) * 8000.0 / SIZE as f32, pure))
    }
}

/// The twiddle factors of a radix-2 FFT of `size` points.
pub(crate) fn twiddles(size: usize) -> Vec<(f32, f32)> {
    (0..size / 2)
        .map(|k| {
            let a = -2.0 * std::f64::consts::PI * k as f64 / size as f64;
            (a.cos() as f32, a.sin() as f32)
        })
        .collect()
}

/// In-place iterative radix-2 FFT of `re`/`im` (their length: twice
/// `twiddles`).
pub(crate) fn fft(twiddles: &[(f32, f32)], re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = n / len;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = twiddles[k * step];
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * wr - im[b] * wi;
                let ti = re[b] * wi + im[b] * wr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(signal: impl Fn(usize) -> f32, n: usize) -> Vec<[i16; 320]> {
        (0..n)
            .map(|f| std::array::from_fn(|i| (signal(f * 320 + i) * 32767.0) as i16))
            .collect()
    }

    #[test]
    fn held_tones_are_chimes_speech_like_glides_and_silence_are_not() {
        let mut d = ChimeDetector::default();
        let tone = frames(
            |i| 0.2 * (2.0 * std::f32::consts::PI * 867.0 * i as f32 / 8000.0).sin(),
            25,
        );
        let flags: Vec<bool> = tone.iter().map(|f| d.push(f)).collect();
        assert!(flags[4..].iter().all(|&c| c), "{flags:?}");
        let mut d = ChimeDetector::default();
        // A voice: a gliding fundamental with its harmonics, the second the
        // strongest.
        let mut phase = 0.0f32;
        let mut glide = Vec::new();
        for f in 0..25 {
            glide.push(std::array::from_fn(|i| {
                let hz = 150.0 * 1.008f32.powf((f * 320 + i) as f32 / 80.0);
                phase += 2.0 * std::f32::consts::PI * hz / 8000.0;
                let v =
                    0.06 * phase.sin() + 0.15 * (2.0 * phase).sin() + 0.05 * (3.0 * phase).sin();
                (v * 32767.0) as i16
            }));
        }
        assert!(glide.iter().all(|f| !d.push(f)));
        assert!(!ChimeDetector::default().push(&[0; 320]));
    }
}
