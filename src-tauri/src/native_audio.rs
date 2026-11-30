//! Android monitor playback through AAudio.
//!
//! The WebView's timers are throttled once the app is in the background, so on
//! Android the selected channel is played here instead of through Web Audio.
//! The UI only reports what to play; a dedicated thread drains the session's
//! monitor queue and writes PCM to the device, with the screen on or off.
//!
//! The decoder produces 8 kHz PCM. Rather than asking the device for an 8 kHz
//! stream (some devices route such low-rate streams through paths that glitch),
//! the stream opens at the device's own rate and the PCM is resampled here.
use std::sync::{Arc, Mutex};

/// Sample rate of the decoder's PCM.
pub const INPUT_RATE: u32 = 8000;

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub struct Settings {
    /// "Listen" is on and a session is receiving.
    pub enabled: bool,
    pub selected: Option<String>,
    pub automatic: bool,
    /// Linear gain, 0.0–1.0 (the UI's volume slider / 100).
    pub volume: f32,
    /// The WebView's Web Audio player owns the monitor queue: do not drain it.
    #[serde(default)]
    pub inactive: bool,
    /// Even out loud and quiet speakers (live playback only).
    #[serde(default)]
    pub level: bool,
}

/// Playback health shown in the app (to tell choppy reception from choppy
/// playback).
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Stats {
    /// Times playback ran dry while a call was still arriving.
    pub underruns: u32,
    /// Current jitter buffer target in milliseconds (grows after underruns).
    pub buffer_ms: u32,
    /// Output sample rate of the open stream (0 when closed).
    pub rate: u32,
}

#[derive(Default, Clone)]
pub struct NativeMonitor {
    settings: Arc<Mutex<Settings>>,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    stats: Arc<Mutex<Stats>>,
    /// A test sound to play once, independent of reception and "Listen".
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    test: Arc<Mutex<Vec<i16>>>,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    started: Arc<std::sync::OnceLock<()>>,
}

impl NativeMonitor {
    /// What the page asked to play (the notification's band map marks it).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn settings(&self) -> Settings {
        self.settings.lock().map(|s| s.clone()).unwrap_or_default()
    }
    pub fn update(&self, settings: Settings, receiver: &crate::Receiver) -> Result<(), String> {
        *self.settings.lock().map_err(|e| e.to_string())? = settings;
        self.start(receiver)
    }

    pub fn stats(&self) -> Stats {
        self.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Plays [`test_tone`] through the same output path as received audio.
    pub fn play_test(&self, receiver: &crate::Receiver) -> Result<(), String> {
        *self.test.lock().map_err(|e| e.to_string())? = test_tone();
        self.start(receiver)
    }

    fn start(&self, receiver: &crate::Receiver) -> Result<(), String> {
        #[cfg(target_os = "android")]
        {
            let (settings, test, stats, receiver) = (
                self.settings.clone(),
                self.test.clone(),
                self.stats.clone(),
                receiver.clone(),
            );
            self.started.get_or_init(move || {
                std::thread::Builder::new()
                    .name("monitor-audio".into())
                    .spawn(move || loop {
                        // An audio-driver panic must not silence the app for
                        // the rest of the process; restart the player instead.
                        let (settings, test, stats, receiver) = (
                            settings.clone(),
                            test.clone(),
                            stats.clone(),
                            receiver.clone(),
                        );
                        let run = std::panic::AssertUnwindSafe(move || {
                            android::run(settings, test, stats, receiver)
                        });
                        let _ = std::panic::catch_unwind(run);
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    })
                    .expect("Unable to start the audio monitor thread");
            });
            Ok(())
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = receiver;
            Err("端末側の音声出力は Android 版のみ対応しています。".into())
        }
    }
}

/// Three rising tones ("pon, pon, pon"), 8 kHz. Heard cleanly and at the
/// right pitch, the output path itself is fine.
pub fn test_tone() -> Vec<i16> {
    let rate = INPUT_RATE as f32;
    let tone = (rate * 0.3) as usize;
    let gap = (rate * 0.1) as usize;
    let fade = (rate * 0.015) as usize;
    let mut pcm = Vec::with_capacity(3 * (tone + gap));
    for hz in [523.25f32, 659.25, 783.99] {
        for i in 0..tone {
            let edge = (i.min(tone - 1 - i) as f32 / fade as f32).min(1.0);
            let s = (std::f32::consts::TAU * hz * i as f32 / rate).sin();
            pcm.push((s * edge * 0.5 * 32767.0) as i16);
        }
        pcm.extend(std::iter::repeat_n(0, gap));
    }
    pcm
}

/// Streaming band-limited resampler (windowed sinc) for 8 kHz voice PCM.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct Resampler {
    input: u64,
    output: u64,
    /// Position of the next output: `history[base]` plus `phase / output`
    /// input samples (kept exact so chunking never changes the result).
    base: usize,
    phase: u64,
    history: Vec<f32>,
    kernels: Vec<[f32; TAPS]>,
    passthrough: bool,
}

/// 64-tap Blackman-windowed sinc, with four milliseconds of lookahead at 8 kHz.
const HALF: usize = 32;
const TAPS: usize = HALF * 2;
const PHASES: usize = 1024;

fn kernels(input: u32, output: u32) -> Vec<[f32; TAPS]> {
    let cutoff = 0.92 * (output as f64 / input as f64).min(1.0);
    (0..=PHASES)
        .map(|p| {
            let fraction = p as f64 / PHASES as f64;
            let mut taps: [f64; TAPS] = std::array::from_fn(|k| {
                let x = fraction + HALF as f64 - 1.0 - k as f64;
                if x.abs() >= HALF as f64 {
                    return 0.0;
                }
                let t = std::f64::consts::PI * cutoff * x;
                let sinc = if t == 0.0 { 1.0 } else { t.sin() / t };
                let angle = std::f64::consts::PI * x / HALF as f64;
                let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
                cutoff * sinc * window
            });
            let dc = taps.iter().sum::<f64>();
            taps.iter_mut().for_each(|v| *v /= dc);
            taps.map(|v| v as f32)
        })
        .collect()
}

fn resample_dot(samples: &[f32], taps: &[f32; TAPS]) -> f32 {
    debug_assert_eq!(samples.len(), TAPS);
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        // SAFETY: 64 samples and coefficients, all 4-wide loads in bounds.
        unsafe {
            let mut sum = vdupq_n_f32(0.0);
            for i in (0..TAPS).step_by(4) {
                sum = vfmaq_f32(
                    sum,
                    vld1q_f32(samples.as_ptr().add(i)),
                    vld1q_f32(taps.as_ptr().add(i)),
                );
            }
            vaddvq_f32(sum)
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        samples.iter().zip(taps).map(|(s, t)| s * t).sum()
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl Resampler {
    pub fn new(input: u32, output: u32) -> Self {
        assert!(input > 0 && output > 0);
        let mut r = Self {
            input: input as u64,
            output: output as u64,
            base: 0,
            phase: 0,
            history: Vec::new(),
            kernels: if input == output {
                Vec::new()
            } else {
                kernels(input, output)
            },
            passthrough: input == output,
        };
        r.reset();
        r
    }

    /// Forgets buffered input (call after a discontinuity).
    pub fn reset(&mut self) {
        self.history.clear();
        self.history.resize(HALF, 0.0);
        self.base = HALF;
        self.phase = 0;
    }

    /// Input received but not yet fully output.
    pub fn has_tail(&self) -> bool {
        !self.passthrough && self.history.len() > HALF
    }

    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        if self.passthrough {
            return input.to_vec();
        }
        self.history.extend(input.iter().map(|&s| s as f32));
        let mut out =
            Vec::with_capacity(input.len() * self.output as usize / self.input as usize + 2);
        while self.base + HALF < self.history.len() {
            let p = (self.phase * PHASES as u64 + self.output / 2) / self.output;
            let first = self.base + 1 - HALF;
            let sum = resample_dot(
                &self.history[first..first + TAPS],
                &self.kernels[p as usize],
            );
            out.push(sum.round().clamp(-32768.0, 32767.0) as i16);
            self.phase += self.input;
            self.base += (self.phase / self.output) as usize;
            self.phase %= self.output;
        }
        let consumed = (self.base + 1).saturating_sub(HALF).min(self.history.len());
        self.history.drain(..consumed);
        self.base -= consumed;
        out
    }

    /// Outputs the buffered tail (end of a talk spurt) and resets.
    pub fn flush(&mut self) -> Vec<i16> {
        if !self.has_tail() {
            self.reset();
            return Vec::new();
        }
        let out = self.process(&[0; HALF]);
        self.reset();
        out
    }
}

/// Automatic level control for live playback: quiet speakers (a driver far
/// from the microphone) are raised toward a common loudness, loud ones are
/// left alone, and silence or background hiss is never amplified. Mirrors
/// `Leveler` in ui/audio.mjs (the Web Audio path). Radio transmissions are
/// short and each may be another speaker, so speech after a pause is measured
/// afresh from unity gain instead of inheriting the last speaker's gain.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub mod leveler {
    /// Analysis block: 20 ms at 8 kHz.
    const BLOCK: usize = 160;
    /// Target speech loudness (RMS, full scale = 1.0), about −18 dBFS.
    const TARGET: f32 = 0.125;
    /// Below this the block is silence or hiss (about −50 dBFS): no boost.
    const GATE: f32 = 0.003;
    /// At most +18 dB; loud speech may be lowered to half.
    const MAX_GAIN: f32 = 8.0;
    const MIN_GAIN: f32 = 0.5;
    /// Per block: follow louder speech, and turn down.
    const RISE: f32 = 0.5;
    /// Per block: follow quieter speech.
    const FALL: f32 = 0.15;
    /// Per voiced block: turn up.
    const UP: f32 = 0.25;
    /// 0.6 s without speech: the next speech is a new transmission.
    const PAUSE_BLOCKS: u32 = 30;
    /// It is measured quickly for its first 200 ms.
    const FRESH_BLOCKS: u32 = 10;

    pub struct Leveler {
        envelope: f32,
        gain: f32,
        quiet: u32,
        fresh: u32,
    }
    impl Default for Leveler {
        fn default() -> Self {
            Self {
                envelope: TARGET,
                gain: 1.0,
                quiet: PAUSE_BLOCKS,
                fresh: 0,
            }
        }
    }
    impl Leveler {
        pub fn gain(&self) -> f32 {
            self.gain
        }
        pub fn process(&mut self, pcm: &mut [i16]) {
            for block in pcm.chunks_mut(BLOCK) {
                let rms = (block
                    .iter()
                    .map(|&s| (s as f32 / 32768.0).powi(2))
                    .sum::<f32>()
                    / block.len() as f32)
                    .sqrt();
                let voiced = rms > GATE;
                if voiced {
                    if self.quiet >= PAUSE_BLOCKS {
                        // The gain changes in silence, so no click.
                        self.fresh = FRESH_BLOCKS;
                        self.gain = 1.0;
                        self.envelope = TARGET;
                    }
                    self.quiet = 0;
                    let rate = if rms > self.envelope || self.fresh > 0 {
                        RISE
                    } else {
                        FALL
                    };
                    self.envelope += (rms - self.envelope) * rate;
                } else {
                    self.quiet = self.quiet.saturating_add(1);
                }
                let peak = block
                    .iter()
                    .map(|s| s.unsigned_abs() as f32 / 32768.0)
                    .fold(0.0_f32, f32::max);
                let headroom = 0.88 / peak.max(GATE);
                let wanted = (TARGET / self.envelope.max(GATE))
                    .min(headroom)
                    .clamp(MIN_GAIN, MAX_GAIN);
                // Turn down fast, turn up quickly but only while someone speaks.
                let next = if wanted < self.gain {
                    self.gain + (wanted - self.gain) * RISE
                } else if voiced {
                    let up = if self.fresh > 0 { RISE } else { UP };
                    self.gain + (wanted - self.gain) * up
                } else {
                    self.gain
                };
                if voiced && self.fresh > 0 {
                    self.fresh -= 1;
                }
                let step = (next - self.gain) / block.len() as f32;
                for (i, s) in block.iter_mut().enumerate() {
                    let g = self.gain + step * (i + 1) as f32;
                    *s = soft_limit(*s as f32 * if voiced { g } else { g.min(1.0) });
                }
                self.gain = next;
            }
        }
    }
    /// Transparent at normal levels, approaches full scale smoothly.
    pub(super) fn soft_limit(x: f32) -> i16 {
        let a = x.abs();
        let knee = 24576.0;
        let room = 8190.0;
        let limited = if a <= knee {
            a
        } else {
            let excess = a - knee;
            knee + room * excess / (room + excess)
        };
        (limited.copysign(x)).round() as i16
    }
}

/// Playback-only clarity: a high-pass at 220 Hz (rumble and the codec's
/// boom) and +7 dB around 2.4 kHz, where consonants are and where decoded
/// speech is weakest; no synthesized high frequencies. Peaks the boost would
/// push past full scale are rounded off. Decoded and recorded PCM does not
/// pass here.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct SpeechFilter {
    stages: [Biquad; 2],
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl Default for SpeechFilter {
    fn default() -> Self {
        Self {
            stages: [
                Biquad::high_pass(220.0, 0.707),
                Biquad::peaking(2400.0, 7.0, 0.8),
            ],
        }
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl SpeechFilter {
    fn process(&mut self, pcm: &mut [i16]) {
        for s in pcm {
            let mut y = *s as f32;
            for stage in &mut self.stages {
                y = stage.process(y);
            }
            *s = leveler::soft_limit(y);
        }
    }
}

/// A second-order section at the 8 kHz input rate (RBJ cookbook).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: b.map(|v| (v / a[0]) as f32),
            a: [(a[1] / a[0]) as f32, (a[2] / a[0]) as f32],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }
    fn angle(hz: f64) -> (f64, f64) {
        let w = 2.0 * std::f64::consts::PI * hz / INPUT_RATE as f64;
        (w.sin(), w.cos())
    }
    fn high_pass(hz: f64, q: f64) -> Self {
        let (sin, cos) = Self::angle(hz);
        let alpha = sin / (2.0 * q);
        Self::new(
            [(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }
    fn peaking(hz: f64, db: f64, q: f64) -> Self {
        let (sin, cos) = Self::angle(hz);
        let alpha = sin / (2.0 * q);
        let a = 10f64.powf(db / 40.0);
        Self::new(
            [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        )
    }
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

/// Jitter buffer for live playback, independent of the audio device so it can
/// be tested. Decoded PCM (8 kHz) arrives in bursts: RTL-TCP delivers ~0.5 s at
/// once, synthesis looks ahead, and busy DSP threads fall behind for a moment.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub mod playout {
    use std::{
        collections::VecDeque,
        time::{Duration, Instant},
    };
    const MS: usize = (super::INPUT_RATE as usize) / 1000;
    /// Initial amount collected before (re)starting playback.
    pub const START: usize = 400 * MS;
    /// Added after each underrun in the middle of a call, up to `MAX`.
    pub const STEP: usize = 300 * MS;
    pub const MAX: usize = 1600 * MS;
    /// After this long without an underrun, the buffer gives back one `STEP`
    /// (down to `START`): a stretch of bad reception must not leave the
    /// latency raised for the rest of the session.
    pub const SHRINK_AFTER: Duration = Duration::from_secs(60);
    /// Start anyway once input has paused this long: the end of a short
    /// call. Longer than the gap between RTL-TCP bursts (~0.5 s), so a burst
    /// gap does not start playback before the buffer target is reached.
    pub const WAIT: Duration = Duration::from_millis(700);
    /// Audio resuming this soon after playback ran dry belongs to the same
    /// call: the buffer was too small.
    pub const RESUME: Duration = Duration::from_millis(1500);
    /// Written per turn (100 ms), so mute and channel changes apply soon.
    pub const CHUNK: usize = 100 * MS;
    /// A burst this short, with at least `QUIET` of silence before it and
    /// nothing after it, is a noise frame accepted as voice ("ブツ").
    pub const NOISE_BURST: usize = 160 * MS;
    pub const QUIET: Duration = Duration::from_secs(1);

    #[derive(Debug, PartialEq)]
    pub enum Step {
        /// Nothing to do yet.
        Wait,
        /// Write this PCM (8 kHz) to the device.
        Play(Vec<i16>),
        /// Input ended a while ago and everything was handed to the device.
        Idle,
    }
    pub struct Playout {
        pending: VecDeque<i16>,
        playing: bool,
        target: usize,
        last_audio: Option<Instant>,
        /// Last time audio arrived or the device was still playing.
        last_active: Option<Instant>,
        /// When playback last ran dry.
        dry_at: Option<Instant>,
        /// The PCM waiting to start follows a quiet second (may be noise).
        isolated: bool,
        /// When the target last grew or shrank.
        resized_at: Option<Instant>,
        pub underruns: u32,
    }
    impl Default for Playout {
        fn default() -> Self {
            Self {
                pending: VecDeque::new(),
                playing: false,
                target: START,
                last_audio: None,
                last_active: None,
                dry_at: None,
                isolated: false,
                resized_at: None,
                underruns: 0,
            }
        }
    }
    impl Playout {
        pub fn target_ms(&self) -> u32 {
            (self.target / MS) as u32
        }
        pub fn push(&mut self, pcm: impl IntoIterator<Item = i16>, now: Instant) {
            let before = self.pending.len();
            self.pending.extend(pcm);
            if self.pending.len() == before {
                return;
            }
            if let Some(dry) = self.dry_at.take() {
                if now.duration_since(dry) < RESUME {
                    // Starved in the middle of a call: buffer more next time.
                    self.underruns += 1;
                    self.target = (self.target + STEP).min(MAX);
                    self.resized_at = Some(now);
                }
            }
            if before == 0 && !self.playing {
                self.isolated = self
                    .last_active
                    .is_none_or(|t| now.duration_since(t) >= QUIET);
            }
            self.last_audio = Some(now);
            self.last_active = Some(now);
        }
        /// Muted or switched away: drop everything at once.
        pub fn clear(&mut self) {
            self.pending.clear();
            self.playing = false;
            self.dry_at = None;
        }
        /// `queued` and `low_water` are in device frames; `low_water` is the
        /// level below which the device has effectively run dry.
        pub fn step(&mut self, now: Instant, queued: i64, low_water: i64) -> Step {
            if self.playing || queued > 0 {
                self.last_active = Some(now);
            }
            if self.target > START
                && self
                    .resized_at
                    .is_some_and(|t| now.duration_since(t) >= SHRINK_AFTER)
            {
                self.target = (self.target - STEP).max(START);
                self.resized_at = Some(now);
            }
            let paused = self
                .last_audio
                .is_none_or(|t| now.duration_since(t) >= WAIT);
            if self.playing && self.pending.is_empty() && queued < low_water {
                self.playing = false;
                self.dry_at = Some(now);
            }
            if !self.playing
                && self.isolated
                && paused
                && !self.pending.is_empty()
                && self.pending.len() < NOISE_BURST
            {
                self.pending.clear();
            }
            if !self.playing
                && !self.pending.is_empty()
                && (self.pending.len() >= self.target || paused)
            {
                self.playing = true;
                self.isolated = false;
            }
            if self.playing && !self.pending.is_empty() {
                let n = self.pending.len().min(CHUNK);
                return Step::Play(self.pending.drain(..n).collect());
            }
            if self.pending.is_empty() && paused {
                Step::Idle
            } else {
                Step::Wait
            }
        }
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        playout::{Playout, Step},
        Resampler, Settings, Stats, INPUT_RATE,
    };
    use ndk::audio::{
        AudioDirection, AudioFormat, AudioPerformanceMode, AudioSharingMode, AudioStream,
        AudioStreamBuilder,
    };
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    const IDLE_CLOSE: Duration = Duration::from_secs(10);
    /// Requested device buffer (about 300 ms at 48 kHz). The whole capacity
    /// is used: some devices only start a stream once its buffer is full, so
    /// a buffer size below the capacity could keep playback from starting.
    const DEVICE_CAPACITY: i32 = 14_400;
    /// No device progress for this long with audio queued: the device waits
    /// for a full buffer before starting, so top it up with silence.
    const START_KICK: Duration = Duration::from_millis(250);

    struct Output {
        stream: AudioStream,
        resampler: Resampler,
        /// Device frames below which playback has effectively run dry (40 ms).
        low_water: i64,
    }

    fn open() -> Result<Output, String> {
        // No sample rate: the device's native rate, converted by `Resampler`.
        let stream = AudioStreamBuilder::new()
            .and_then(|b| {
                b.direction(AudioDirection::Output)
                    .sharing_mode(AudioSharingMode::Shared)
                    // The playout buffers 400 ms or more anyway: let the
                    // device batch its work to save battery.
                    .performance_mode(AudioPerformanceMode::PowerSaving)
                    .channel_count(1)
                    .format(AudioFormat::PCM_I16)
                    .buffer_capacity_in_frames(DEVICE_CAPACITY)
                    // Usage/content type need API 28; the default is media.
                    .open_stream()
            })
            .map_err(|e| format!("{e:?}"))?;
        let rate = stream.sample_rate();
        if rate <= 0 || stream.channel_count() != 1 || stream.format() != AudioFormat::PCM_I16 {
            return Err(format!(
                "unexpected stream: {rate} Hz, {} ch, {:?}",
                stream.channel_count(),
                stream.format()
            ));
        }
        let _ = stream.set_buffer_size_in_frames(stream.buffer_capacity_in_frames());
        stream.request_start().map_err(|e| format!("{e:?}"))?;
        Ok(Output {
            stream,
            resampler: Resampler::new(INPUT_RATE, rate as u32),
            low_water: rate as i64 * 40 / 1000,
        })
    }

    /// Frames written to the device but not yet played.
    fn queued(stream: &AudioStream) -> i64 {
        (stream.frames_written() - stream.frames_read()).max(0)
    }

    /// Blocking write; the device's consumption paces the loop.
    fn write(stream: &AudioStream, pcm: &[i16]) -> Result<(), String> {
        let mut offset = 0;
        while offset < pcm.len() {
            let rest = &pcm[offset..];
            // SAFETY: `rest` is a valid i16 mono buffer of `rest.len()` frames,
            // matching the stream's PCM_I16 / 1-channel format.
            let written =
                unsafe { stream.write(rest.as_ptr().cast(), rest.len() as i32, 500_000_000) }
                    .map_err(|e| format!("{e:?}"))? as usize;
            if written == 0 {
                return Err("audio device stalled".into());
            }
            offset += written;
        }
        Ok(())
    }

    pub fn run(
        settings: Arc<Mutex<Settings>>,
        test: Arc<Mutex<Vec<i16>>>,
        stats: Arc<Mutex<Stats>>,
        receiver: crate::Receiver,
    ) {
        // Audio priority (Android's THREAD_PRIORITY_AUDIO), so the busy DSP
        // threads do not starve playback. Best effort.
        // SAFETY: plain syscall on this thread's id.
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, -16);
        }
        let mut output: Option<Output> = None;
        let mut playout = Playout::default();
        let mut leveler = super::leveler::Leveler::default();
        let mut speech = super::SpeechFilter::default();
        let mut previous_channel = None;
        let mut last_audio: Option<Instant> = None;
        let mut listening = false;
        let mut idle_since: Option<Instant> = None;
        // Device progress, to notice a stream that has not started playing.
        let mut last_read = (0i64, Instant::now());
        loop {
            let current = settings.lock().map(|s| s.clone()).unwrap_or_default();
            // Drain the queue unless Web Audio owns it, so unheard PCM never
            // piles up and replays later.
            let (channel, audio) = if current.inactive {
                (None, Vec::new())
            } else {
                receiver
                    .current()
                    .map(|s| {
                        s.take_monitor_audio_chosen(current.selected.as_deref(), current.automatic)
                    })
                    .unwrap_or_default()
            };
            let now_listening = current.enabled && !current.inactive;
            if listening && !now_listening {
                // Muted or switched to Web Audio: stop at once.
                playout.clear();
                speech = super::SpeechFilter::default();
                leveler = super::leveler::Leveler::default();
                last_audio = None;
                if let Some(o) = output.as_mut() {
                    o.resampler.reset();
                }
            }
            listening = now_listening;
            let now = Instant::now();
            if listening && !audio.is_empty() {
                if previous_channel != channel
                    || last_audio.is_some_and(|t| now.duration_since(t) > Duration::from_secs(1))
                {
                    speech = super::SpeechFilter::default();
                    leveler = super::leveler::Leveler::default();
                }
                previous_channel = channel;
                last_audio = Some(now);
                let gain = current.volume.clamp(0.0, 1.0);
                let mut pcm: Vec<i16> = audio.iter().flat_map(|f| f.pcm.iter().copied()).collect();
                speech.process(&mut pcm);
                if current.level {
                    leveler.process(&mut pcm);
                }
                playout.push(pcm.into_iter().map(|s| (s as f32 * gain) as i16), now);
            }
            let tone = test
                .lock()
                .map(|mut t| std::mem::take(&mut *t))
                .unwrap_or_default();
            playout.push(tone, now);
            let (queued, low_water) = output
                .as_ref()
                .map_or((0, 1), |o| (queued(&o.stream), o.low_water));
            if let Some(o) = output.as_ref() {
                let read = o.stream.frames_read();
                if read != last_read.0 {
                    last_read = (read, now);
                } else if queued > 0 && now.duration_since(last_read.1) >= START_KICK {
                    // Queued audio is not being played: fill the rest of the
                    // buffer with silence so the device starts.
                    let room = (o.stream.buffer_size_in_frames() as i64 - queued).max(0);
                    if room > 0 {
                        let _ = write(&o.stream, &vec![0; room as usize]);
                    }
                    last_read = (read, now);
                }
            }
            let step = playout.step(now, queued, low_water);
            if let Ok(mut s) = stats.lock() {
                s.underruns = playout.underruns;
                s.buffer_ms = playout.target_ms();
                s.rate = output.as_ref().map_or(0, |o| o.stream.sample_rate() as u32);
            }
            let pcm = match step {
                Step::Play(pcm) => {
                    idle_since = None;
                    pcm
                }
                Step::Idle => {
                    if let Some(o) = output.as_mut() {
                        // The talk spurt ended: play the resampler's remaining tail.
                        if o.resampler.has_tail() {
                            let tail = o.resampler.flush();
                            if write(&o.stream, &tail).is_err() {
                                output = None;
                            }
                        } else if idle_since.get_or_insert(now).elapsed() > IDLE_CLOSE {
                            output = None;
                            idle_since = None;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Step::Wait => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            };
            if output.is_none() {
                match open() {
                    Ok(o) => {
                        last_read = (o.stream.frames_read(), now);
                        output = Some(o);
                    }
                    Err(e) => {
                        eprintln!("audio monitor: cannot open output: {e}");
                        playout.clear();
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
            }
            let o = output.as_mut().unwrap();
            let pcm = o.resampler.process(&pcm);
            if let Err(e) = write(&o.stream, &pcm) {
                // e.g. headphones unplugged: reopen on the next audio.
                eprintln!("audio monitor: {e}");
                output = None;
                playout.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, rate: f64, n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| ((std::f64::consts::TAU * hz * i as f64 / rate).sin() * 16000.0) as i16)
            .collect()
    }

    fn crossings(pcm: &[i16]) -> usize {
        pcm.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count()
    }

    #[test]
    fn resampling_keeps_pitch_length_and_level() {
        for rate in [44_100u32, 48_000] {
            let input = tone(1000.0, 8000.0, 8000);
            let mut r = Resampler::new(8000, rate);
            let mut out = r.process(&input);
            out.extend(r.flush());
            let expected = rate as usize;
            assert!(out.len().abs_diff(expected) <= 2, "{rate}: {}", out.len());
            // One second of 1 kHz: about 2000 zero crossings at any rate.
            let middle = &out[rate as usize / 10..rate as usize * 9 / 10];
            assert!(
                crossings(middle).abs_diff(1600) <= 4,
                "{}",
                crossings(middle)
            );
            let peak = middle.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!((15_000..=17_000).contains(&peak), "{rate}: peak {peak}");
        }
    }

    #[test]
    fn chunked_input_matches_one_pass() {
        let input = tone(700.0, 8000.0, 4000);
        let mut whole = Resampler::new(8000, 48_000);
        let expected = whole.process(&input);
        let mut parts = Resampler::new(8000, 48_000);
        let mut out = Vec::new();
        for chunk in input.chunks(320) {
            out.extend(parts.process(chunk));
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn resampler_has_unity_dc_gain_and_suppresses_downsampling_aliases() {
        let mut up = Resampler::new(8000, 48_000);
        let out = up.process(&[1000; 1000]);
        assert!(out[400..out.len() - 400]
            .iter()
            .all(|&x| (x - 1000).abs() <= 1));
        let mut down = Resampler::new(48_000, 8000);
        let out = down.process(&tone(10_000.0, 48_000.0, 4800));
        assert!(out[100..out.len() - 100].iter().all(|&x| x.abs() < 250));
    }

    #[test]
    fn resampler_dot_matches_the_plain_sum() {
        // On AArch64 this is the NEON path (run by the arm64 CI job); four
        // lanes sum in another order, so equal to float rounding.
        let samples: [f32; TAPS] = std::array::from_fn(|i| ((i * 37 % 64) as f32 - 31.5) * 517.0);
        let kernels = kernels(8000, 48_000);
        for taps in [&kernels[0], &kernels[PHASES / 3], &kernels[PHASES]] {
            let plain: f64 = samples
                .iter()
                .zip(taps)
                .map(|(&s, &t)| s as f64 * t as f64)
                .sum();
            let fast = resample_dot(&samples, taps) as f64;
            assert!(
                (fast - plain).abs() <= 1e-3 * plain.abs().max(1.0),
                "{fast} vs {plain}"
            );
        }
    }

    #[test]
    fn speech_filter_rejects_dc_and_is_chunk_invariant() {
        let mut whole = [1000; 320];
        let mut chunked = whole;
        SpeechFilter::default().process(&mut whole);
        let mut f = SpeechFilter::default();
        for chunk in chunked.chunks_mut(47) {
            f.process(chunk);
        }
        assert_eq!(whole, chunked);
        assert!(whole[300..].iter().all(|&x| x.abs() <= 1));
    }

    #[test]
    fn speech_filter_lifts_consonants_and_cuts_rumble() {
        let level = |hz: f64| {
            let mut pcm = tone(hz, 8000.0, 4000);
            for s in &mut pcm {
                *s /= 4;
            }
            let rms = |p: &[i16]| {
                (p.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / p.len() as f64).sqrt()
            };
            let before = rms(&pcm[2000..]);
            SpeechFilter::default().process(&mut pcm);
            20.0 * (rms(&pcm[2000..]) / before).log10()
        };
        assert!(level(2400.0) > 6.0, "{}", level(2400.0));
        assert!(level(500.0).abs() < 1.5, "{}", level(500.0));
        assert!(level(80.0) < -12.0, "{}", level(80.0));
        // A full-scale peak in the boosted band is rounded off, not wrapped.
        let mut loud = tone(2400.0, 8000.0, 800);
        SpeechFilter::default().process(&mut loud);
        assert!(loud.iter().all(|&s| s.unsigned_abs() <= 32767));
        assert!(loud[400..].iter().any(|&s| s > 28000));
    }

    #[test]
    fn equal_rates_pass_through() {
        let input = tone(440.0, 8000.0, 100);
        let mut r = Resampler::new(8000, 8000);
        assert_eq!(r.process(&input), input);
        assert!(r.flush().is_empty());
    }

    /// Simulates a real-time device consuming 8 kHz PCM in 10 ms ticks.
    /// `arrivals` are (time in ms, samples); returns (underruns, samples
    /// played, ticks during a call when the device was empty).
    fn simulate(
        playout: &mut playout::Playout,
        arrivals: &[(u64, usize)],
        end_ms: u64,
    ) -> (u32, usize, u32) {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut queued: i64 = 0;
        let (mut played, mut gaps) = (0usize, 0u32);
        let mut started = false;
        for ms in (0..end_ms).step_by(10) {
            let now = start + Duration::from_millis(ms);
            for &(_, n) in arrivals.iter().filter(|(t, _)| *t == ms) {
                playout.push(std::iter::repeat_n(1000i16, n), now);
            }
            if let playout::Step::Play(pcm) = playout.step(now, queued, 320) {
                queued += pcm.len() as i64;
                played += pcm.len();
                started = true;
            }
            let last = arrivals.last().unwrap().0;
            if started && queued == 0 && ms < last {
                gaps += 1;
            }
            queued = (queued - 80).max(0);
        }
        (playout.underruns, played, gaps)
    }

    #[test]
    fn late_bursts_grow_the_buffer_until_playback_is_continuous() {
        // A 20 s call delivered in 0.6 s bursts; every third burst is 0.5 s late
        // (busy DSP threads), so a fixed 0.4 s buffer keeps running dry.
        let mut arrivals = Vec::new();
        for k in 0..33u64 {
            let late = if k % 3 == 2 { 500 } else { 0 };
            arrivals.push((k * 600 + late, 4800));
        }
        let mut p = playout::Playout::default();
        let (underruns, played, _) = simulate(&mut p, &arrivals, 25_000);
        assert!((1..=3).contains(&underruns), "{underruns}");
        assert!(p.target_ms() > 400 && p.target_ms() <= 1600);
        assert_eq!(played, 33 * 4800, "nothing may be lost");
        // Once adapted, the same pattern plays without running dry.
        let mut again = Vec::new();
        for k in 0..33u64 {
            let late = if k % 3 == 2 { 500 } else { 0 };
            again.push((30_000 + k * 600 + late, 4800));
        }
        let before = p.underruns;
        let (after, _, _) = simulate(&mut p, &again, 55_000);
        assert_eq!(after, before);
    }

    #[test]
    fn a_grown_buffer_shrinks_back_after_a_quiet_minute() {
        let mut arrivals = Vec::new();
        for k in 0..33u64 {
            let late = if k % 3 == 2 { 500 } else { 0 };
            arrivals.push((k * 600 + late, 4800));
        }
        let mut p = playout::Playout::default();
        simulate(&mut p, &arrivals, 25_000);
        let grown = p.target_ms();
        assert!(grown > 400);
        // Three minutes of steady delivery: one step back per minute.
        let steady: Vec<(u64, usize)> = (0..300u64).map(|k| (30_000 + k * 600, 4800)).collect();
        simulate(&mut p, &steady, 215_000);
        assert_eq!(p.target_ms(), 400, "grown to {grown} ms");
    }

    #[test]
    fn isolated_noise_is_dropped_but_a_tail_after_speech_is_played() {
        // 80 ms alone after silence: a falsely accepted noise frame.
        let mut p = playout::Playout::default();
        let (_, played, _) = simulate(&mut p, &[(1000, 640)], 3000);
        assert_eq!(played, 0);
        // The same 80 ms 0.3 s after a sentence: the end of speech.
        let mut p = playout::Playout::default();
        let (_, played, _) = simulate(&mut p, &[(0, 8000), (1300, 640)], 4000);
        assert_eq!(played, 8640);
    }

    fn tone_at(amplitude: f32, n: usize) -> Vec<i16> {
        (0..n)
            .map(|i| ((i as f32 * 0.3).sin() * amplitude * 32767.0) as i16)
            .collect()
    }
    fn rms(pcm: &[i16]) -> f32 {
        (pcm.iter()
            .map(|&s| (s as f32 / 32768.0).powi(2))
            .sum::<f32>()
            / pcm.len() as f32)
            .sqrt()
    }

    #[test]
    fn leveler_raises_quiet_speech_and_leaves_loud_speech_unclipped() {
        let mut quiet = tone_at(0.03, 16_000);
        let mut l = leveler::Leveler::default();
        l.process(&mut quiet);
        let tail = &quiet[12_000..];
        assert!(rms(tail) > 0.03 * 0.707 * 3.0, "{}", rms(tail));
        let mut loud = tone_at(0.95, 16_000);
        let mut l = leveler::Leveler::default();
        l.process(&mut loud);
        assert!(l.gain() <= 1.0);
        assert!(loud.iter().all(|&s| s > -32768 && s < 32767));
    }

    #[test]
    fn leveler_raises_a_quiet_transmission_within_a_quarter_second() {
        let mut quiet = tone_at(0.02, 8_000);
        leveler::Leveler::default().process(&mut quiet);
        assert!(rms(&quiet[2_000..4_000]) > rms(&tone_at(0.02, 2_000)) * 4.0);
    }

    #[test]
    fn leveler_measures_each_transmission_afresh_after_a_pause() {
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.02, 16_000));
        assert!(l.gain() > 4.0);
        l.process(&mut vec![0; 8_000]);
        let loud = tone_at(0.5, 800);
        let mut out = loud.clone();
        l.process(&mut out);
        assert!(rms(&out[..160]) <= rms(&loud[..160]) * 1.05);
        assert!(l.gain() <= 1.0);
    }

    #[test]
    fn leveler_never_amplifies_silence_or_hiss() {
        let mut hiss = tone_at(0.002, 16_000);
        let before = hiss.clone();
        let mut l = leveler::Leveler::default();
        l.process(&mut hiss);
        assert_eq!(l.gain(), 1.0);
        assert_eq!(hiss, before);
        // After quiet speech raised the gain, a pause keeps it (no pumping).
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.03, 8_000));
        let raised = l.gain();
        l.process(&mut vec![0; 8_000]);
        assert!((l.gain() - raised).abs() < raised * 0.01);
    }

    #[test]
    fn test_tone_is_three_audible_notes() {
        let pcm = test_tone();
        assert_eq!(pcm.len(), 8000 * 6 / 5);
        let loud = pcm.iter().filter(|s| s.unsigned_abs() > 8000).count();
        assert!(loud > 8000 / 2, "{loud}");
        assert_eq!(pcm[0], 0);
    }
}
