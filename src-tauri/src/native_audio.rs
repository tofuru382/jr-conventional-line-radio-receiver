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
                    .spawn(move || {
                        loop {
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
                        }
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
/// from the microphone) are raised toward a common loudness and loud ones are
/// left alone. Mirrors `Leveler` in ui/audio.mjs (the Web Audio path). The
/// speaker's level is that of their louder speech over the last 1.5 s (the
/// loudest fifth, so a short click or burst does not count): the gain holds
/// through a sentence instead of rising in every gap, and follows a new,
/// quieter speaker within 1.5 s. Only what stays well below the speaker for
/// more than 160 ms (background between phrases, not quiet syllables) is
/// turned down, by at most 6 dB. With noise reduction on, the network's
/// speech probability per 10 ms decides instead: only what it hears as
/// speech sets the level and turns up the gain, what it hears as no speech
/// for more than 160 ms is turned down by 8 dB, and speech is never turned
/// down for being quiet. Chimes (flagged per 10 ms by the voice decoder,
/// which plays them as the CELP core decodes them) do not count as the
/// speaker and are held at about −20 dBFS: turned down at once, and raised
/// by up to 12 dB as they fade (the decoded chimes fade and waver more than
/// the ones sent), never turned down as background.
/// Radio transmissions are short and each may be another speaker, so speech
/// after a pause is measured afresh from unity gain: from the loudest of its
/// first 200 ms of speech, and not raised before three blocks of it.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub mod leveler {
    use std::collections::VecDeque;

    /// Analysis block: 20 ms at 8 kHz.
    const BLOCK: usize = 160;
    /// The speaker's level after leveling, about −15 dBFS.
    const TARGET: f32 = 0.17;
    /// Below this the block is silence, hiss or the synthesis's murmur
    /// between words (about −40 dBFS).
    const GATE: f32 = 0.01;
    /// At most +9 dB, so a distant speaker comes up without the codec's
    /// artefacts in their speech becoming loud; loud speech may be halved.
    const MAX_GAIN: f32 = 2.8;
    /// With the network's speech probabilities only speech is raised, so a
    /// quiet speaker (often the driver, relayed from the train) may come up
    /// to +18 dB, level with the dispatcher.
    const MAX_GAIN_HEARD: f32 = 7.9;
    const MIN_GAIN: f32 = 0.5;
    /// Per block: turn down, and turn up at the start of speech.
    const RISE: f32 = 0.5;
    /// Per speech block: turn up.
    const UP: f32 = 0.25;
    /// The speaker's level: the last 1.5 s…
    const WINDOW_BLOCKS: usize = 75;
    /// …the loudest fifth of its speech blocks (at least 3).
    const LOUDEST: f32 = 0.2;
    /// Within 10 dB of the speaker's level: speech.
    const SPEECH: f32 = 0.316;
    /// 20 dB below the speaker…
    const EXPAND: f32 = 0.1;
    /// …for more than 160 ms: background,
    const HOLD_BLOCKS: u32 = 8;
    /// turned down by at most 6 dB,
    const DEPTH: f32 = 0.5;
    /// over about 130 ms, and back up at once.
    const CLOSE: f32 = 0.15;
    /// Speech probability: speech at or above…
    const HEARD: f32 = 0.5;
    /// …no speech below,
    const NOT_HEARD: f32 = 0.3;
    /// which is turned down by 8 dB.
    const NOT_HEARD_DEPTH: f32 = 0.4;
    /// Samples per speech probability and chime flag.
    const PER_PROBABILITY: usize = 80;
    /// Chimes are held at about −20 dBFS…
    const CHIME_LEVEL: f32 = 0.1;
    /// …raised by at most 12 dB as they fade,
    const CHIME_MAX_GAIN: f32 = 4.0;
    /// following their level by this much per block (about 30 ms),
    const CHIME_FOLLOW: f32 = 0.5;
    /// but not into a gap (below −60 dBFS).
    const CHIME_FLOOR: f32 = 0.001;
    /// 0.6 s without speech: the next speech is a new transmission.
    const PAUSE_BLOCKS: u32 = 30;
    /// It is measured quickly for its first 200 ms.
    const FRESH_BLOCKS: u32 = 10;

    pub struct Leveler {
        recent: VecDeque<f32>,
        level: f32,
        gain: f32,
        expand: f32,
        below: u32,
        chime_level: f32,
        quiet: u32,
        fresh: u32,
    }
    impl Default for Leveler {
        fn default() -> Self {
            Self {
                recent: VecDeque::with_capacity(WINDOW_BLOCKS + 1),
                level: TARGET,
                gain: 1.0,
                expand: 1.0,
                below: 0,
                chime_level: 0.0,
                quiet: PAUSE_BLOCKS,
                fresh: 0,
            }
        }
    }
    impl Leveler {
        pub fn gain(&self) -> f32 {
            self.gain
        }
        /// `speech`: the noise reduction's speech probability per 80
        /// samples, or empty; `tone`: the receiver's chime flags per 80
        /// samples, or empty.
        pub fn process(&mut self, pcm: &mut [i16], speech: &[f32], tone: &[bool]) {
            let heard = speech.len() == pcm.len().div_ceil(PER_PROBABILITY);
            let toned = tone.len() == pcm.len().div_ceil(PER_PROBABILITY);
            for (b, block) in pcm.chunks_mut(BLOCK).enumerate() {
                let probability = heard.then(|| {
                    let from = b * BLOCK / PER_PROBABILITY;
                    let to = (b * BLOCK + block.len()).div_ceil(PER_PROBABILITY);
                    speech[from..to].iter().copied().fold(0.0, f32::max)
                });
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
                        self.expand = 1.0;
                        self.below = 0;
                        self.chime_level = 0.0;
                        self.recent.clear();
                    }
                    self.quiet = 0;
                } else {
                    self.quiet = self.quiet.saturating_add(1);
                }
                let chime = toned && {
                    let from = b * BLOCK / PER_PROBABILITY;
                    let to = (b * BLOCK + block.len()).div_ceil(PER_PROBABILITY);
                    tone[from..to].iter().any(|&t| t)
                };
                if !chime {
                    self.chime_level = 0.0;
                } else if rms > CHIME_FLOOR {
                    self.chime_level = if self.chime_level == 0.0 {
                        rms
                    } else {
                        self.chime_level + (rms - self.chime_level) * CHIME_FOLLOW
                    };
                }
                let said = !chime && voiced && probability.is_none_or(|p| p >= HEARD);
                self.recent.push_back(if said { rms } else { 0.0 });
                if self.recent.len() > WINDOW_BLOCKS {
                    self.recent.pop_front();
                }
                let mut speaking: Vec<f32> =
                    self.recent.iter().copied().filter(|&v| v > 0.0).collect();
                if !speaking.is_empty() {
                    speaking.sort_unstable_by(|a, b| b.total_cmp(a));
                    let k = if self.fresh > 0 {
                        1
                    } else {
                        ((speaking.len() as f32 * LOUDEST).ceil() as usize).max(3)
                    };
                    self.level = speaking[k.min(speaking.len()) - 1];
                }
                let measured = speaking.len();
                let speaking = !chime
                    && match probability {
                        None => voiced && (self.fresh > 0 || rms > self.level * SPEECH),
                        Some(_) => said,
                    };
                // New speech: not raised before three blocks of it.
                let unity = self.fresh > 0 && measured < 3;
                let max = if unity {
                    1.0
                } else if heard {
                    MAX_GAIN_HEARD
                } else {
                    MAX_GAIN
                };
                let wanted = (TARGET / self.level.max(GATE)).clamp(MIN_GAIN, max);
                // Turn down fast, turn up only while the speaker speaks.
                let mut next = if wanted < self.gain {
                    self.gain + (wanted - self.gain) * RISE
                } else if speaking {
                    let up = if self.fresh > 0 { RISE } else { UP };
                    self.gain + (wanted - self.gain) * up
                } else {
                    self.gain
                };
                // A chime: held at CHIME_LEVEL, down at once, up as it fades.
                if chime && self.chime_level > 0.0 {
                    let held = (CHIME_LEVEL / self.chime_level).min(CHIME_MAX_GAIN);
                    next = if held < self.gain {
                        held
                    } else {
                        self.gain + (held - self.gain) * CHIME_FOLLOW
                    };
                }
                if voiced && !chime && self.fresh > 0 {
                    self.fresh -= 1;
                }
                // Background: well below the speaker for a while (or, with
                // the network, not speech), within a transmission; never
                // what it hears as speech.
                let target = match probability {
                    _ if chime => 1.0,
                    Some(p) if p >= HEARD => 1.0,
                    Some(p) if p < NOT_HEARD => NOT_HEARD_DEPTH,
                    _ if rms < self.level * EXPAND => {
                        (rms / (self.level * EXPAND)).clamp(DEPTH, 1.0)
                    }
                    _ => 1.0,
                };
                let low = target < 1.0 && self.quiet < PAUSE_BLOCKS;
                self.below = if low { self.below + 1 } else { 0 };
                let open = if self.below > HOLD_BLOCKS {
                    target
                } else {
                    1.0
                };
                let expand = if open > self.expand {
                    open
                } else {
                    self.expand + (open - self.expand) * CLOSE
                };
                let n = block.len() as f32;
                let step = (next - self.gain) / n;
                let expand_step = (expand - self.expand) / n;
                for (i, s) in block.iter_mut().enumerate() {
                    let k = (i + 1) as f32;
                    let g = (self.gain + step * k) * (self.expand + expand_step * k);
                    *s = soft_limit(*s as f32 * g);
                }
                self.gain = next;
                self.expand = expand;
            }
        }
    }
    /// Transparent at normal levels, approaches full scale smoothly.
    fn soft_limit(x: f32) -> i16 {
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

/// Playback-only DC rejection and gentle speech-presence emphasis. No
/// synthesized high frequencies; decoded/recorded PCM does not pass here.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Default)]
struct SpeechFilter {
    x: f32,
    dc: f32,
    low: f32,
    high: f32,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl SpeechFilter {
    fn process(&mut self, pcm: &mut [i16]) {
        for s in pcm {
            let x = *s as f32;
            // First-order high-pass near 90 Hz, then a broad presence band.
            self.dc = x - self.x + 0.932 * self.dc;
            self.x = x;
            self.low += 0.51 * (self.dc - self.low);
            self.high += 0.89 * (self.dc - self.high);
            let y = 0.86 * (self.dc + 0.35 * (self.high - self.low));
            *s = y.round().clamp(-32768.0, 32767.0) as i16;
        }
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
                // The noise reduction's speech probabilities, when every
                // frame has them.
                let speech_probability: Vec<f32> = if audio.iter().all(|f| !f.speech.is_empty()) {
                    audio
                        .iter()
                        .flat_map(|f| f.speech.iter().copied())
                        .collect()
                } else {
                    Vec::new()
                };
                let chimes: Vec<bool> = if audio.iter().all(|f| !f.tone.is_empty()) {
                    audio.iter().flat_map(|f| f.tone.iter().copied()).collect()
                } else {
                    Vec::new()
                };
                speech.process(&mut pcm);
                if current.level {
                    leveler.process(&mut pcm, &speech_probability, &chimes);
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
        l.process(&mut quiet, &[], &[]);
        let tail = &quiet[12_000..];
        assert!(rms(tail) > 0.03 * 0.707 * 2.5, "{}", rms(tail));
        let mut loud = tone_at(0.95, 16_000);
        let mut l = leveler::Leveler::default();
        l.process(&mut loud, &[], &[]);
        assert!(l.gain() <= 1.0);
        assert!(loud.iter().all(|&s| s > -32768 && s < 32767));
    }

    #[test]
    fn leveler_raises_a_quiet_transmission_within_a_quarter_second() {
        let mut quiet = tone_at(0.02, 8_000);
        leveler::Leveler::default().process(&mut quiet, &[], &[]);
        assert!(rms(&quiet[2_000..4_000]) > rms(&tone_at(0.02, 2_000)) * 2.5);
    }

    #[test]
    fn leveler_measures_each_transmission_afresh_after_a_pause() {
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.02, 16_000), &[], &[]);
        assert!(l.gain() > 2.5);
        l.process(&mut vec![0; 8_000], &[], &[]);
        let loud = tone_at(0.5, 800);
        let mut out = loud.clone();
        l.process(&mut out, &[], &[]);
        assert!(rms(&out[..160]) <= rms(&loud[..160]) * 1.05);
        assert!(l.gain() <= 1.0);
    }

    #[test]
    fn leveler_never_amplifies_silence_or_hiss() {
        let mut hiss = tone_at(0.002, 16_000);
        let before = hiss.clone();
        let mut l = leveler::Leveler::default();
        l.process(&mut hiss, &[], &[]);
        assert_eq!(l.gain(), 1.0);
        assert!(rms(&hiss) <= rms(&before));
        // After quiet speech raised the gain, a pause keeps it (no pumping).
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.03, 8_000), &[], &[]);
        let raised = l.gain();
        l.process(&mut vec![0; 8_000], &[], &[]);
        assert!((l.gain() - raised).abs() < raised * 0.01);
    }

    #[test]
    fn leveler_never_buries_a_quieter_speaker_who_follows_a_loud_one() {
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.4, 16_000), &[], &[]);
        let held = l.gain();
        // 18 dB quieter, straight after: it keeps the loud speaker's gain
        // (not turned down further), and within 1.5 s is raised.
        let quiet = tone_at(0.05, 24_000);
        let mut out = quiet.clone();
        l.process(&mut out, &[], &[]);
        for at in (0..out.len() - 1_600).step_by(1_600) {
            let (o, q) = (&out[at..at + 1_600], &quiet[at..at + 1_600]);
            assert!(rms(o) >= rms(q) * held * 0.95, "at {at}");
        }
        assert!(rms(&out[16_000..]) > rms(&quiet[16_000..]) * 2.5);
    }

    #[test]
    fn chimes_are_held_at_about_minus_20_dbfs_as_they_fade() {
        let per = |len: usize| len.div_ceil(80);
        let block = |x: &[i16], b: usize| rms(&x[b * 160..b * 160 + 160]);
        let db = |v: f32| 20.0 * v.log10();
        // A bell from about −9 dBFS fading by half every 0.2 s: turned down
        // at once, then held while it fades by up to 12 dB more.
        let bell: Vec<i16> = tone_at(0.5, 8_000)
            .iter()
            .enumerate()
            .map(|(i, &v)| (v as f32 * 0.5f32.powf(i as f32 / 1_600.0)) as i16)
            .collect();
        let mut l = leveler::Leveler::default();
        let mut out = bell.clone();
        l.process(&mut out, &vec![0.9; per(8_000)], &vec![true; per(8_000)]);
        for b in 2..30 {
            let level = db(block(&out, b));
            assert!((level + 20.0).abs() < 2.0, "block {b}: {level}");
        }
        // Quiet speech straight after (no longer a chime): leveled as speech.
        let speech = tone_at(0.03, 8_000);
        let mut out = speech.clone();
        l.process(&mut out, &vec![0.9; per(8_000)], &vec![false; per(8_000)]);
        assert!(rms(&out[4_000..]) > rms(&speech[4_000..]) * 2.5);
        // A quiet chime comes up toward the same level, by at most 12 dB.
        let faint = tone_at(0.005, 8_000);
        let mut out = faint.clone();
        let (p, t) = (vec![0.9; per(8_000)], vec![true; per(8_000)]);
        leveler::Leveler::default().process(&mut out, &p, &t);
        assert!(rms(&out[4_000..]) <= rms(&faint[4_000..]) * 4.01);
        assert!(rms(&out[4_000..]) > rms(&faint[4_000..]) * 3.9);
    }

    #[test]
    fn a_quiet_first_instant_does_not_blast_what_follows() {
        // A transmission opening with 20 ms at −40 dBFS, then loud.
        let mut pcm = tone_at(0.014, 160);
        pcm.extend(tone_at(0.3, 1_600));
        let input = pcm.clone();
        let mut l = leveler::Leveler::default();
        l.process(&mut pcm, &[], &[]);
        for at in (160..1_600).step_by(160) {
            let (o, i) = (&pcm[at..at + 160], &input[at..at + 160]);
            assert!(rms(o) <= rms(i) * 1.05, "at {at}: {} {}", rms(o), rms(i));
        }
    }

    #[test]
    fn a_very_quiet_speaker_heard_as_speech_comes_up_to_18_db() {
        let heard = |len: usize| vec![0.9; len.div_ceil(80)];
        // About −35 dBFS: +9 dB at most from loudness alone…
        let faint = tone_at(0.025, 16_000);
        let mut alone = faint.clone();
        let mut l = leveler::Leveler::default();
        l.process(&mut alone, &[], &[]);
        assert!(rms(&alone[8_000..]) < rms(&faint[8_000..]) * 2.9);
        // …up to +18 dB when the network hears it as speech.
        let mut out = faint.clone();
        let mut l = leveler::Leveler::default();
        l.process(&mut out, &heard(faint.len()), &[]);
        assert!(rms(&out[8_000..]) > rms(&faint[8_000..]) * 6.0);
    }

    #[test]
    fn with_speech_probabilities_only_speech_sets_the_level_and_noise_is_turned_down() {
        let heard = |len: usize, p: f32| vec![p; len.div_ceil(80)];
        // Loud noise the network hears as no speech: it neither sets the
        // speaker's level nor is raised, and after 160 ms it is turned down.
        let mut l = leveler::Leveler::default();
        let noise = tone_at(0.3, 8_000);
        let mut out = noise.clone();
        l.process(&mut out, &heard(noise.len(), 0.05), &[]);
        assert!(l.gain() <= 1.0);
        assert!(rms(&out[4_000..]) < rms(&noise[4_000..]) * 0.5);
        // A quiet speaker it hears as speech straight after: raised.
        let quiet = tone_at(0.03, 16_000);
        let mut out = quiet.clone();
        l.process(&mut out, &heard(quiet.len(), 0.9), &[]);
        assert!(rms(&out[8_000..]) > rms(&quiet[8_000..]) * 2.5);
        // Speech is never turned down for being far below the speaker.
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.3, 8_000), &heard(8_000, 0.9), &[]);
        let held = l.gain();
        let faint = tone_at(0.015, 4_000);
        let mut out = faint.clone();
        l.process(&mut out, &heard(faint.len(), 0.9), &[]);
        assert!(rms(&out) >= rms(&faint) * held * 0.95);
    }

    #[test]
    fn leveler_turns_down_the_background_between_words() {
        // A speaker, then 0.8 s of noise 22 dB below them (above the gate):
        // the noise keeps the speaker's gain (not raised toward the target)
        // and is turned down below it.
        let mut l = leveler::Leveler::default();
        l.process(&mut tone_at(0.2, 8_000), &[], &[]);
        let held = l.gain();
        let background = tone_at(0.015, 6_400);
        let mut out = background.clone();
        l.process(&mut out, &[], &[]);
        assert!((l.gain() - held).abs() < held * 0.05, "{} {held}", l.gain());
        assert!(rms(&out[3_200..]) < rms(&background[3_200..]) * held * 0.8);
        // Speech again plays at the speaker's gain at once.
        let mut again = tone_at(0.2, 800);
        l.process(&mut again, &[], &[]);
        assert!(rms(&again[160..]) > rms(&tone_at(0.2, 640)) * held * 0.9);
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
