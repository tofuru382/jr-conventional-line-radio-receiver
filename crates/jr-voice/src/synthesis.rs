//! Bounded common synthesis pipeline with four frames of parameter lookahead.
use crate::celp::Native;
use crate::excitation::{geometry, pcm_descriptor, periodicity, Sources};
use crate::numeric::{round_even, PI};
use crate::planner::{Input as PlannedInput, Output as PlannedOutput, Planner};
use crate::predictor::{Controls, Payload};
use crate::source_features::SourceFeatures;
use crate::synthesis_models::models;
use crate::synthesis_parameters as parameters;
use crate::vocoder::{Pcm, Vocoder};
use std::collections::VecDeque;

#[derive(Clone)]
pub struct Input {
    pub key: u64,
    pub payload: Payload,
    pub controls: Controls,
    pub fade_in: bool,
    pub fade_out: bool,
}
pub struct Output {
    pub index: u64,
    pub pcm: Pcm,
    /// Played from the CELP core as (part of) a chime.
    pub chime: bool,
}
struct SourceFrame {
    input: Input,
    changed: Controls,
    source: [f32; 320],
    strength: f64,
    features: [[f32; 633]; 2],
    native_descriptor: [[f32; 22]; 2],
    gain_features: [[f32; 24]; 2],
    age: usize,
}
struct SelectedFrame {
    input: Input,
    features: [[f32; 633]; 2],
    native_descriptor: [[f32; 22]; 2],
    gain_features: [[f32; 24]; 2],
    age: usize,
}
#[derive(Clone)]
struct TemporalFrame {
    input: Input,
    source: [f32; 320],
    delta: [f32; 4],
    embedding: [[f32; 128]; 2],
}
struct GainFrame {
    input: Input,
    source: [f32; 320],
    gain: [f64; 4],
}

fn fade(pcm: &mut Pcm, input: &Input) {
    for (begin, enabled, inverse) in [(0, input.fade_in, false), (240, input.fade_out, true)] {
        if enabled {
            for n in 0..80 {
                let gain = 0.5 - 0.5 * (PI * n as f32 / 79.0).cos();
                pcm[begin + n] =
                    round_even(pcm[begin + n] as f32 * if inverse { 1.0 - gain } else { gain })
                        as i16;
            }
        }
    }
}
fn planned(input: &Input, source: [f32; 320]) -> PlannedInput {
    PlannedInput {
        key: input.key,
        payload: input.payload,
        controls: input.controls,
        source,
        weight: [1.0; 320],
        offset: [0.0; 320],
        fade_in: input.fade_in,
        fade_out: input.fade_out,
    }
}
fn synth(
    vocoder: &mut Vocoder,
    input: &Input,
    source: &[f32; 320],
    curve: Option<&[f32; 320]>,
    restore: bool,
) -> Result<Pcm, ()> {
    let mut pcm =
        vocoder.process_explicit(&input.controls, Some(4), Some(source), curve, restore)?;
    fade(&mut pcm, input);
    Ok(pcm)
}

/// The CELP core's output for one frame, and whether a chime sounds in it.
struct NativeFrame {
    key: u64,
    pcm: Pcm,
    chime: bool,
}
/// A chime flag covers the 120 ms before it (the steady span)…
const CHIME_BEFORE: usize = 3;
/// …and the frames played from the core run from 3 frames before a chime
/// (the synthesis looks ahead that far) to 7 after it (280 ms: the gaps
/// between a melody's notes).
const CHIME_AHEAD: u64 = 3;
const CHIME_AFTER: u64 = 7;
/// The core's frames kept for output.
const NATIVE_KEEP: usize = 16;
/// Frames in a row a tone must hold to be a chime (120 ms).
const CHIME_CONFIRM: usize = 3;
/// Chimes come before the talk: once [`SPOKEN`] of sound that is not a
/// held tone has played in a stream, held tones are a sound behind the
/// speaker (a held vowel taken for a tone, or a warning repeating under the
/// talk, which [`background::Background`] notches out), not chimes. (A
/// broadcast may chime twice before it speaks.)
mod background;
/// 1.5 s (frames) of sound…
const SPOKEN: usize = 38;
/// …louder than this (RMS, about −45 dBFS; a quiet channel decodes near
/// −80 dBFS).
const SOUND: f64 = 180.0;

/// One biquad section (b0, b1, b2, a1, a2) and its state.
#[derive(Clone, Copy, Default)]
struct Biquad {
    c: [f64; 5],
    z: [f64; 2],
}
impl Biquad {
    const fn new(c: [f64; 5]) -> Self {
        Self { c, z: [0.0; 2] }
    }
    fn step(&mut self, x: f64) -> f64 {
        let [b0, b1, b2, a1, a2] = self.c;
        let y = b0 * x + self.z[0];
        self.z[0] = b1 * x - a1 * y + self.z[1];
        self.z[1] = b2 * x - a2 * y;
        y
    }
}
/// The resynthesis rolls off above about 2.8 kHz (on some speakers 10–20
/// dB down at 3.4–3.8 kHz against the core's output, which sounds
/// muffled); this puts the core's band above 2.7 kHz back:
/// `learned + HP(g · core − learned)`, so below the crossover the learned
/// output is untouched (no phase sum). `g` matches the core to the learned
/// level in 1–2 kHz, over about 2 s: matched frame by frame, it fell on
/// fricatives (little 1–2 kHz in the resynthesis) and took their highs too.
#[derive(Clone, Copy)]
struct HighBand {
    /// 4th-order Butterworth high-pass at 2.7 kHz (8 kHz rate).
    high: [Biquad; 2],
    /// Band-pass 1–2 kHz for the learned output and the core's.
    learned_mid: [Biquad; 2],
    core_mid: [Biquad; 2],
    /// Smoothed mid-band power of each.
    power: (f64, f64),
}
const HIGH_PASS: [[f64; 5]; 2] = [
    [
        0.024040687484659623,
        -0.048081374969319246,
        0.024040687484659623,
        0.5845363431074543,
        0.11873291637696994,
    ],
    [1.0, -2.0, 1.0, 0.7879092302504073, 0.5079643915935854],
];
const MID_PASS: [[f64; 5]; 2] = [
    [
        0.09763107293781749,
        0.19526214587563498,
        0.09763107293781749,
        -0.16652395733582223,
        0.5348424251148557,
    ],
    [1.0, -2.0, 1.0, -1.0524274591616383, 0.6232365229099976],
];
impl Default for HighBand {
    fn default() -> Self {
        let pair = |c: [[f64; 5]; 2]| [Biquad::new(c[0]), Biquad::new(c[1])];
        Self {
            high: pair(HIGH_PASS),
            learned_mid: pair(MID_PASS),
            core_mid: pair(MID_PASS),
            power: (1e-6, 1e-6),
        }
    }
}
impl HighBand {
    fn chain(sections: &mut [Biquad; 2], x: f64) -> f64 {
        let y = sections[0].step(x);
        sections[1].step(y)
    }
    /// The learned frame with the core's high band (both 40 ms).
    fn restore(&mut self, learned: &Pcm, core: &Pcm) -> Pcm {
        let (mut pl, mut pc) = (0.0, 0.0);
        for (&l, &c) in learned.iter().zip(core) {
            pl += Self::chain(&mut self.learned_mid, l as f64).powi(2);
            pc += Self::chain(&mut self.core_mid, c as f64).powi(2);
        }
        let n = learned.len() as f64;
        self.power.0 = 0.98 * self.power.0 + 0.02 * pl / n + 1e-3;
        self.power.1 = 0.98 * self.power.1 + 0.02 * pc / n + 1e-3;
        let g = (self.power.0 / self.power.1).sqrt().min(2.0);
        let mut out = [0i16; 320];
        for ((o, &l), &c) in out.iter_mut().zip(learned).zip(core) {
            let d = Self::chain(&mut self.high, g * c as f64 - l as f64);
            *o = (l as f64 + d).round().clamp(-32768.0, 32767.0) as i16;
        }
        out
    }
}

#[derive(Default)]
pub struct Pipeline {
    native: Native,
    /// Frames in a row with a held tone.
    tone_frames: usize,
    /// Frames of sound that was not a held tone (see [`SPOKEN`]).
    spoken: usize,
    high_band: HighBand,
    natives: VecDeque<NativeFrame>,
    chimes: crate::chime::ChimeDetector,
    background: background::Background,
    /// Whether the last frame out was the core's.
    plain: bool,
    features: SourceFeatures,
    sources: Sources,
    base_synthesis: Vocoder,
    candidate_synthesis: Vocoder,
    original: Planner,
    selected: Planner,
    source_queue: VecDeque<SourceFrame>,
    selected_queue: VecDeque<SelectedFrame>,
    guard_trial: Vocoder,
    gain_baseline: Vocoder,
    final_synthesis: Vocoder,
    temporal: VecDeque<TemporalFrame>,
    temporal_begin: usize,
    temporal_count: usize,
    temporal_next: usize,
    pending_gain: Option<GainFrame>,
    previous_gain: Option<f64>,
    output: VecDeque<Output>,
    received: usize,
    returned: usize,
    last: Option<u64>,
    finished: bool,
}
impl Pipeline {
    pub fn has_pending(&self) -> bool {
        self.received != self.returned
    }
    fn read(&mut self) -> Option<Output> {
        let out = self.output.pop_front();
        self.returned += usize::from(out.is_some());
        out
    }
    pub fn push(&mut self, input: Input) -> Result<Option<Output>, ()> {
        if self.finished
            || !self.output.is_empty()
            || self
                .last
                .is_some_and(|last| last.checked_add(1) != Some(input.key))
        {
            return Err(());
        }
        let observed = self.native.decode(&input.payload)?;
        let held = self.chimes.push(&observed.pcm);
        self.background.push(&observed.pcm, input.key);
        // A held vowel can pass for a tone for a frame or two; a chime's
        // note holds on (the frames before are marked when it is sure).
        self.tone_frames = if held { self.tone_frames + 1 } else { 0 };
        let chime = self.tone_frames >= CHIME_CONFIRM
            && self.spoken < SPOKEN
            && !self.background.notching(input.key);
        let rms = (observed
            .pcm
            .iter()
            .map(|&v| (v as f64).powi(2))
            .sum::<f64>()
            / 320.0)
            .sqrt();
        let in_chime = self.natives.back().is_some_and(|f| f.chime);
        if !held && !in_chime && rms > SOUND {
            self.spoken += 1;
        }
        if chime {
            for f in self
                .natives
                .iter_mut()
                .rev()
                .take(CHIME_BEFORE + CHIME_CONFIRM - 1)
            {
                f.chime = true;
            }
        }
        self.natives.push_back(NativeFrame {
            key: input.key,
            pcm: observed.pcm,
            chime,
        });
        while self.natives.len() > NATIVE_KEEP {
            self.natives.pop_front();
        }
        let base = self.features.process(&input.payload, &input.controls)?;
        let components = self
            .sources
            .components(&observed.excitation, &input.controls);
        let pcm = synth(
            &mut self.base_synthesis,
            &input,
            &components.native,
            None,
            true,
        )?;
        let x = parameters::source_features(
            &base,
            &input.controls,
            &pcm,
            &observed.excitation,
            &components.white64,
        );
        let extra = geometry(&components);
        let mut features = [[0.0; 633]; 2];
        for h in 0..2 {
            features[h][..621].copy_from_slice(&x[h]);
            features[h][621..].copy_from_slice(&extra[h]);
        }
        let raw: [[f32; 40]; 2] =
            std::array::from_fn(|h| models().source.forward(&features[h]).try_into().unwrap());
        let source = self.sources.mix(&input.controls, &raw, &components);
        let spectral = std::array::from_fn(|h| raw[h][..34].try_into().unwrap());
        let changed = parameters::correct(&input.controls, &spectral, 0.5);
        let candidate_input = Input {
            controls: changed,
            ..input.clone()
        };
        let candidate = synth(
            &mut self.candidate_synthesis,
            &candidate_input,
            &source,
            None,
            true,
        )?;
        self.source_queue.push_back(SourceFrame {
            input: input.clone(),
            changed,
            source,
            strength: periodicity(&candidate),
            features,
            native_descriptor: pcm_descriptor(&observed.pcm),
            gain_features: parameters::gain_features(&observed.gain),
            age: self.received,
        });
        self.received += 1;
        self.last = Some(input.key);
        if let Some(out) = self.original.push(planned(&input, [0.0; 320]))? {
            self.choose(out)?;
        }
        if self.source_queue.len() > 1
            || self.selected_queue.len() > 1
            || self.temporal.len() > 3
            || self.output.len() > 1
        {
            return Err(());
        }
        Ok(self.read())
    }
    fn choose(&mut self, original: PlannedOutput) -> Result<(), ()> {
        let frame = self.source_queue.pop_front().ok_or(())?;
        if original.index != frame.input.key {
            return Err(());
        }
        let strength = periodicity(&original.pcm);
        let fallback = !frame.strength.is_finite()
            || (frame.strength < 0.5 && strength >= 0.65 && strength - frame.strength >= 0.15);
        let mut input = frame.input;
        let source = if fallback {
            [0.0; 320]
        } else {
            input.controls = frame.changed;
            frame.source
        };
        self.selected_queue.push_back(SelectedFrame {
            input: input.clone(),
            features: frame.features,
            native_descriptor: frame.native_descriptor,
            gain_features: frame.gain_features,
            age: frame.age,
        });
        if let Some(out) = self.selected.push(planned(&input, source))? {
            self.resynthesize(out)?;
        }
        Ok(())
    }
    fn resynthesize(&mut self, selected: PlannedOutput) -> Result<(), ()> {
        let frame = self.selected_queue.pop_front().ok_or(())?;
        if frame.input.key != selected.index {
            return Err(());
        }
        let descriptor = pcm_descriptor(&selected.pcm);
        let mut x = [[0.0; 679]; 2];
        for h in 0..2 {
            x[h][..633].copy_from_slice(&frame.features[h]);
            x[h][633..655].copy_from_slice(&descriptor[h]);
            x[h][655..677].copy_from_slice(&frame.native_descriptor[h]);
            x[h][677] = (frame.age as f32).ln_1p();
            x[h][678] = if frame.age == 0 { 1.0 } else { 0.0 };
        }
        let raw: [[f32; 34]; 2] =
            std::array::from_fn(|h| models().spectrum.forward(&x[h]).try_into().unwrap());
        let mut controls = parameters::correct(&frame.input.controls, &raw, 1.0);
        controls[..4].copy_from_slice(&frame.input.controls[..4]);
        let trial_input = Input {
            controls,
            ..frame.input.clone()
        };
        let trial = synth(
            &mut self.guard_trial,
            &trial_input,
            &selected.source,
            None,
            true,
        )?;
        if periodicity(&trial) < 0.5 && periodicity(&selected.pcm) >= 0.5 {
            controls = frame.input.controls;
        }
        let input = Input {
            controls,
            ..frame.input
        };
        let baseline = synth(
            &mut self.gain_baseline,
            &input,
            &selected.source,
            None,
            false,
        )?;
        let mut features = [[0.0; 707]; 2];
        let mut delta = [0.0; 4];
        for h in 0..2 {
            features[h][..679].copy_from_slice(&x[h]);
            for b in 0..2 {
                let at = (h * 2 + b) * 80;
                let energy = baseline[at..at + 80]
                    .iter()
                    .map(|&v| (v as f64 / 32768.0).powi(2))
                    .sum::<f64>()
                    / 80.0;
                features[h][679 + b] =
                    (10.0 * energy.max(1e-12).log10() - controls[h * 2 + b] as f64) as f32;
                features[h][681 + b] = controls[h * 2 + b];
            }
            features[h][683..].copy_from_slice(&frame.gain_features[h]);
            let observed = features[h][570..].try_into().unwrap();
            let gain = models().gain.predict(observed);
            for b in 0..2 {
                delta[h * 2 + b] = gain[b] * 0.5;
            }
        }
        let embedding = std::array::from_fn(|h| models().temporal.temporal_embedding(&features[h]));
        self.temporal.push_back(TemporalFrame {
            input,
            source: selected.source,
            delta,
            embedding,
        });
        self.temporal_count += 1;
        self.advance_temporal(false)
    }
    fn advance_temporal(&mut self, end: bool) -> Result<(), ()> {
        while self.temporal_next < self.temporal_count
            && (end || self.temporal_next + 1 < self.temporal_count)
        {
            let at = self.temporal_next;
            let frame = self.temporal[at - self.temporal_begin].clone();
            let raw: [[f32; 34]; 2] = std::array::from_fn(|h| {
                let context = std::array::from_fn(|j| {
                    let half = (2 * at as i64 + h as i64 + j as i64 - 4)
                        .clamp(0, 2 * self.temporal_count as i64 - 1)
                        as usize;
                    self.temporal[half / 2 - self.temporal_begin].embedding[half % 2]
                });
                models().temporal.temporal_finish(&context)
            });
            let (controls, gain) = parameters::temporal(&frame.input.controls, &frame.delta, &raw);
            let current = GainFrame {
                input: Input {
                    controls,
                    ..frame.input
                },
                source: frame.source,
                gain,
            };
            if let Some(previous) = self.pending_gain.take() {
                self.emit(previous, Some(current.gain[0]))?;
            }
            self.pending_gain = Some(current);
            self.temporal_next += 1;
            while self.temporal_begin < self.temporal_next.saturating_sub(2) {
                self.temporal.pop_front();
                self.temporal_begin += 1;
            }
        }
        Ok(())
    }
    fn emit(&mut self, frame: GainFrame, following: Option<f64>) -> Result<(), ()> {
        let curve = parameters::gain_curve(&frame.gain, self.previous_gain, following);
        let checkpoint = self.final_synthesis.clone();
        let pcm = match synth(
            &mut self.final_synthesis,
            &frame.input,
            &frame.source,
            Some(&curve),
            false,
        ) {
            Ok(pcm) => pcm,
            Err(()) => {
                self.final_synthesis = checkpoint;
                let mut fallback = frame.input.clone();
                for value in &mut fallback.controls[..4] {
                    *value = value.clamp(-90.0, -18.0);
                }
                match synth(
                    &mut self.final_synthesis,
                    &fallback,
                    &[0.0; 320],
                    None,
                    true,
                ) {
                    Ok(pcm) => pcm,
                    Err(()) => {
                        self.final_synthesis.reset();
                        [0; 320]
                    }
                }
            }
        };
        self.previous_gain = Some(frame.gain[3]);
        let (pcm, chime) = self.play(&frame.input, pcm);
        self.output.push_back(Output {
            index: frame.input.key,
            pcm,
            chime,
        });
        Ok(())
    }
    /// The frame to play: the learned resynthesis (with the core's band
    /// above 2.7 kHz, see [`HighBand`]), or the CELP core's own
    /// output around chimes (which the resynthesis, made for speech, draws
    /// down and smears) and throughout when [`crate::rendering::plain`].
    /// A switch crossfades over the first 10 ms. Also whether it is a chime.
    fn play(&mut self, input: &Input, learned: Pcm) -> (Pcm, bool) {
        let key = input.key;
        let Some(mut native) = self.natives.iter().find(|f| f.key == key).map(|f| f.pcm) else {
            self.plain = false;
            return (learned, false);
        };
        fade(&mut native, input);
        // (Run every frame, so its filters are settled when a chime ends.)
        let learned = self.high_band.restore(&learned, &native);
        let chime = self
            .natives
            .iter()
            .any(|f| f.chime && f.key + CHIME_AFTER >= key && f.key <= key + CHIME_AHEAD);
        let plain = crate::rendering::plain() || chime;
        let (mut chosen, other) = if plain {
            (native, learned)
        } else {
            (learned, native)
        };
        // (Only what plays is notched; the 10 ms crossfade below mixes in
        // the other as it is.)
        self.background.apply(&mut chosen, key);
        if plain != self.plain {
            for n in 0..80 {
                let w = (n + 1) as f32 / 81.0;
                chosen[n] = round_even(chosen[n] as f32 * w + other[n] as f32 * (1.0 - w)) as i16;
            }
        }
        self.plain = plain;
        (chosen, chime)
    }
    pub fn finish(&mut self) -> Result<Option<Output>, ()> {
        if !self.finished {
            if let Some(frame) = self.original.finish()? {
                self.choose(frame)?;
            }
            if let Some(frame) = self.selected.finish()? {
                self.resynthesize(frame)?;
            }
            self.advance_temporal(true)?;
            if let Some(frame) = self.pending_gain.take() {
                self.emit(frame, None)?;
            }
            self.temporal.clear();
            self.finished = true;
            if !self.source_queue.is_empty()
                || !self.selected_queue.is_empty()
                || self.output.len() > 4
            {
                return Err(());
            }
        }
        Ok(self.read())
    }
}

#[cfg(test)]
mod high_band_tests {
    use super::*;

    /// Amplitude of `hz` in `x` (8 kHz).
    fn amplitude(x: &[i16], hz: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (n, &v) in x.iter().enumerate() {
            let p = 2.0 * std::f64::consts::PI * hz * n as f64 / 8000.0;
            re += v as f64 * p.cos();
            im += v as f64 * p.sin();
        }
        2.0 * (re * re + im * im).sqrt() / x.len() as f64
    }

    #[test]
    fn the_core_band_above_the_crossover_comes_back() {
        let tone = |n: usize, hz: f64, a: f64| {
            a * (2.0 * std::f64::consts::PI * hz * n as f64 / 8000.0).sin()
        };
        let mut band = HighBand::default();
        let mut out = Vec::new();
        for frame in 0..250 {
            let mut learned = [0i16; 320];
            let mut core = [0i16; 320];
            for i in 0..320 {
                let n = frame * 320 + i;
                // The learned output: speech band only, 6 dB under the core.
                learned[i] = (tone(n, 1400.0, 2000.0) + tone(n, 3500.0, 100.0)) as i16;
                core[i] = (tone(n, 1400.0, 4000.0) + tone(n, 3500.0, 1600.0)) as i16;
            }
            out.extend(band.restore(&learned, &core));
        }
        let settled = &out[out.len() - 3200..];
        let (mid, high) = (amplitude(settled, 1400.0), amplitude(settled, 3500.0));
        // 1.4 kHz stays the learned output's; 3.5 kHz is the core's, at
        // the learned level (half).
        assert!((mid / 2000.0 - 1.0).abs() < 0.05, "{mid}");
        assert!((high / 800.0 - 1.0).abs() < 0.1, "{high}");
    }
}
