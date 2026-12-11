//! Automatic gain optimisation (自動ゲインの「雑音から最適化」): picks the
//! tuner gain from how the noise floor responds to it, instead of the highest
//! gain that does not clip (the sources' own automatic gain).
//!
//! At low gain the ADC's own noise dominates: more gain lifts the signals but
//! not the floor, so reception improves. Further up the tuner's noise
//! dominates and floor and signals rise together: more gain buys nothing but
//! less headroom for strong signals. Once strong stations (in or out of the
//! band) overload the tuner, intermodulation lifts the floor faster than the
//! gain, even before the ADC clips. A sweep therefore measures the floor (in
//! channelizer bins away from every receive channel) at a few gains and picks
//! the lowest gain whose floor stands [`FLOOR_RISE_DB`] above the ADC's (the
//! ADC noise then costs well under 1 dB of S/N), lower if the floor already
//! rises faster than the gain there or the samples clip or come close to it.
//!
//! What decides in the end is what the channels decode: each sweep point
//! also counts the frames decoded as voice or data (all channels, from the
//! IQ of that point). When any were, the choice is among the gains within
//! 10 % of the most frames, the one nearest the noise floor's choice; a
//! tuner overloaded by stations the floor does not show then still loses.
//! Without frames (nothing on the air) the floor alone decides.
//!
//! One pass compares gains measured at different moments, and what is on
//! the air changes meanwhile (a call starts, a train passes). So the gains
//! that came close to the best (the lowest, the highest and the pass's own
//! choice among them) are then measured again in turns, [`ROUNDS`] times
//! each in a rotating order, and the frames of those turns decide: a change
//! on the air then falls on every candidate alike. A pass stops early at a
//! gain that clips heavily; higher gains would only clip more.
//!
//! A sweep swings the gain over 40 dB for half a minute, which disturbs
//! whatever is being received. So it runs only while nothing decodes
//! (fewer than [`MIN_GOOD_FRAMES`] good frames over [`QUIET_WINDOWS`]
//! windows) and no call is active, and a call starting calls it off at once
//! (back to the gain it set out from). Reception starts at the gain the app
//! remembered from last time, or [`START_DB`]: when something decodes there,
//! no sweep runs at all.
//!
//! Clipping steps the gain down at once, and the gain follows what is on the
//! air in small steps: while no call is active, it tries a gain one or two
//! steps up or down for a second (up and down in turn, one step and then
//! two) and compares the frames decoded there with those at its own gain
//! just before and after; it moves there when clearly more decode
//! ([`NUDGE_MARGIN`]). A call starting or clipping ends the trial at once.
//! Trials come every [`FAST_NUDGE_EVERY_S`] for the first
//! [`FAST_NUDGES_S`], then every [`NUDGE_EVERY_S`]. While nothing decodes,
//! the full sweep is repeated when the floor has moved for a while (another
//! place, another interference) and every half hour.

use std::collections::VecDeque;

/// Gains (dB) the sweep measures; the nearest table entries are used.
const SWEEP_DB: [f64; 11] = [
    7.7, 12.5, 16.6, 20.7, 25.4, 29.7, 33.8, 37.2, 40.2, 43.9, 49.6,
];
/// The chosen gain's floor stands this far above the ADC's (lowest gain's).
pub const FLOOR_RISE_DB: f64 = 8.0;
/// A floor rising faster than this many dB per dB of gain is
/// intermodulation (the tuner's own noise rises 1:1).
const IMD_SLOPE: f64 = 1.5;
/// Largest sample (share of full scale) a chosen gain may produce.
const PEAK_LIMIT: f32 = 0.7;
/// Clipped I/Q components per 1000 samples that step the gain down at once,
/// and windows of lighter clipping that do.
const HEAVY_CLIPPING: u64 = 10;
const LIGHT_CLIPPING_WINDOWS: u32 = 10;
/// The floor moving this far for this long starts a new sweep (when idle
/// and not within [`RESWEEP_MIN_S`] of the last).
const DRIFT_DB: f64 = 4.0;
const DRIFT_S: f64 = 30.0;
const RESWEEP_MIN_S: f64 = 300.0;
const RESWEEP_EVERY_S: f64 = 1800.0;
/// Fewer good frames than this at every sweep point: the floor decides.
const MIN_GOOD_FRAMES: u64 = 5;
/// How long the sweep waits for the channels to decode its last point.
const COUNT_WAIT_S: f64 = 5.0;
/// Where reception starts without a remembered gain (dB; the nearest table
/// entry): about where sweeps end for an RTL-SDR at 350 MHz, and low
/// enough that a strong station only steps it down.
pub const START_DB: f64 = 33.8;
/// Measurement windows (0.5 s each) whose frames tell whether anything
/// decodes; until they are in, no trial starts.
const QUIET_WINDOWS: usize = 6;
/// While tracking, a neighbouring gain is tried this often (s)…
const NUDGE_EVERY_S: f64 = 20.0;
/// …and this often for the first this many seconds of a start.
const FAST_NUDGE_EVERY_S: f64 = 3.0;
const FAST_NUDGES_S: f64 = 60.0;
/// The farthest a trial goes (table steps).
const NUDGE_REACH: usize = 2;
/// …over this many measurement windows (as many at its own gain before
/// and after)…
const NUDGE_WINDOWS: usize = 2;
/// …and taken when its frames a second exceed those at its own gain by
/// this share and by [`NUDGE_MIN_FRAMES`].
const NUDGE_MARGIN: f64 = 0.05;
const NUDGE_MIN_FRAMES: f64 = 3.0;
/// Gains with at least this share of the most frames are measured again…
const CANDIDATE_SHARE: f64 = 0.6;
/// …at most this many (spread over them),
const CANDIDATES: usize = 3;
/// …this many times each, in turns.
const ROUNDS: usize = 3;

/// Good frames (decoded as voice or data, all channels) whose IQ lies in
/// `[from, to)` µs of the session, once every channel has decoded past
/// `to`; `None` until then.
pub type FrameCount<'a> = &'a mut dyn FnMut(u64, u64) -> Option<u64>;

/// One block's measurements.
#[derive(Clone, Copy, Debug, Default)]
pub struct Window {
    /// Noise floor (dB, any fixed reference), when it could be measured.
    pub floor_db: Option<f64>,
    /// Clipped I/Q components, samples, and the largest component (0–1).
    pub clipped: u64,
    pub samples: u64,
    pub peak: f32,
    /// Session time (µs of IQ) at the end of the block.
    pub end_us: u64,
}

/// For the app's display.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct GainStatus {
    /// "sweeping", "tracking" or "unavailable".
    pub phase: &'static str,
    pub gain_db: Option<f64>,
    /// What happened last, in words.
    pub note: Option<String>,
    /// Noise floor above the ADC's, at the chosen gain (dB).
    pub floor_rise_db: Option<f64>,
}
impl GainStatus {
    pub fn unavailable(note: &str) -> Self {
        Self {
            phase: "unavailable",
            gain_db: None,
            note: Some(note.into()),
            floor_rise_db: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Point {
    index: usize,
    floor_db: f64,
    clipping: u64,
    peak: f32,
    /// The IQ measured (µs) and the good frames decoded from it.
    span: (u64, u64),
    good: Option<u64>,
    /// How long (µs) the frames were counted over.
    measured: u64,
}

#[derive(Default)]
struct Accumulator {
    samples: u64,
    clipped: u64,
    peak: f32,
    floor: f64,
    floors: u64,
    span: Option<(u64, u64)>,
}
impl Accumulator {
    fn add(&mut self, w: &Window, rate: f64) {
        let from = w
            .end_us
            .saturating_sub((w.samples as f64 / rate * 1e6) as u64);
        self.span = Some((self.span.map_or(from, |s| s.0), w.end_us));
        self.samples += w.samples;
        self.clipped += w.clipped;
        self.peak = self.peak.max(w.peak);
        if let Some(f) = w.floor_db {
            self.floor += 10f64.powf(f / 10.0);
            self.floors += 1;
        }
    }
    fn floor_db(&self) -> Option<f64> {
        (self.floors > 0).then(|| 10.0 * (self.floor / self.floors as f64).log10())
    }
    /// Clipped components per 1000 samples.
    fn clipping(&self) -> u64 {
        self.clipped * 1000 / self.samples.max(1)
    }
}

enum Phase {
    Sweep {
        /// Tuner indices to measure, in order; `next` is the one after the
        /// current.
        plan: Vec<usize>,
        next: usize,
        points: Vec<Point>,
        /// During the second stage (the candidates in turns): the first.
        first: Option<Vec<Point>>,
    },
    /// All points measured; waiting for the channels to decode the last.
    Count {
        points: Vec<Point>,
        waited: u64,
        first: Option<Vec<Point>>,
    },
    Track,
}

/// A neighbouring gain being tried while tracking.
struct Trial {
    home: usize,
    other: usize,
    /// The windows (IQ µs) at the own gain before, at the other gain, and
    /// at the own gain after.
    before: Vec<(u64, u64)>,
    at_other: Vec<(u64, u64)>,
    after: Vec<(u64, u64)>,
    /// Waiting for the frames: samples waited.
    waited: Option<u64>,
}

pub struct GainOptimizer {
    /// Gain (dB) at each tuner index.
    table: Vec<f64>,
    rate: f64,
    /// Samples to ignore after a change (the new gain reaches the stream
    /// only after the dongle's and the network's buffers), and to measure.
    settle: u64,
    measure: u64,
    skip: u64,
    index: usize,
    phase: Phase,
    acc: Accumulator,
    /// The floor after the last sweep (at the chosen gain), its rise above
    /// the ADC's, and how long it has been off by more than [`DRIFT_DB`].
    baseline: Option<f64>,
    rise: Option<f64>,
    drift: u64,
    strikes: u32,
    since_sweep: u64,
    note: Option<String>,
    /// Small steps while tracking: the trial under way, samples since the
    /// last, which way to try next, and the latest windows at this gain.
    trial: Option<Trial>,
    since_nudge: u64,
    upward: bool,
    /// How far the next trial goes (1 or [`NUDGE_REACH`] steps).
    reach: usize,
    recent: VecDeque<(u64, u64)>,
    /// The gain a sweep set out from (a call returns there), whether a
    /// sweep has finished, and samples since the start.
    home: usize,
    swept: bool,
    since_start: u64,
    /// Windows whose frames are not decided yet, and the good frames of the
    /// latest [`QUIET_WINDOWS`] decided ones.
    pending: VecDeque<(u64, u64)>,
    heard: VecDeque<u64>,
}

/// The table entry nearest `db`.
fn nearest(table: &[f64], db: f64) -> usize {
    (0..table.len())
        .min_by(|&a, &b| (table[a] - db).abs().total_cmp(&(table[b] - db).abs()))
        .unwrap_or(0)
}

impl GainOptimizer {
    /// `table` holds the tuner's gains in 0.1 dB (rtl_tcp's / librtlsdr's
    /// R820T table); `start` is the gain to start at (the one remembered
    /// from last time), else [`START_DB`]. Returns the optimizer and the
    /// first gain to set.
    pub fn new(table: &[u16], rate: f64, start: Option<f64>) -> Option<(Self, f64)> {
        if table.len() < 4 || !rate.is_finite() || rate <= 0.0 {
            return None;
        }
        let table: Vec<f64> = table.iter().map(|&g| f64::from(g) / 10.0).collect();
        let start = start.filter(|g| g.is_finite());
        let index = nearest(&table, start.unwrap_or(START_DB));
        let mut optimizer = Self {
            settle: 131_072 + (rate / 5.0) as u64,
            measure: (rate / 2.0) as u64,
            rate,
            skip: 0,
            index,
            phase: Phase::Track,
            acc: Accumulator::default(),
            baseline: None,
            rise: None,
            drift: 0,
            strikes: 0,
            since_sweep: 0,
            note: Some(match start {
                Some(_) => format!("前回の {:.1} dB から始めました", table[index]),
                None => format!("{:.1} dB から始めました", table[index]),
            }),
            trial: None,
            since_nudge: 0,
            upward: true,
            reach: 1,
            recent: VecDeque::new(),
            home: index,
            swept: false,
            since_start: 0,
            pending: VecDeque::new(),
            heard: VecDeque::new(),
            table,
        };
        let first = optimizer.set_index(index);
        Some((optimizer, first))
    }

    /// An optimizer that sweeps from the start (for the sweep's tests).
    #[cfg(test)]
    fn sweeping(table: &[u16], rate: f64) -> (Self, f64) {
        let (mut optimizer, _) = Self::new(table, rate, None).unwrap();
        let first = optimizer.start_sweep(None);
        (optimizer, first)
    }

    pub fn status(&self) -> GainStatus {
        GainStatus {
            phase: match self.phase {
                Phase::Sweep { .. } | Phase::Count { .. } => "sweeping",
                Phase::Track => "tracking",
            },
            gain_db: Some(self.table[self.index]),
            note: self.note.clone(),
            floor_rise_db: self.rise,
        }
    }

    /// The tuner indices the sweep visits, from low to high gain.
    fn sweep_points(&self) -> Vec<usize> {
        let mut points: Vec<usize> = SWEEP_DB
            .iter()
            .map(|&db| nearest(&self.table, db))
            .collect();
        points.dedup();
        points
    }

    /// Frames counted so far no longer tell about what follows.
    fn forget_frames(&mut self) {
        self.pending.clear();
        self.heard.clear();
    }

    /// Nothing decoded over the latest [`QUIET_WINDOWS`] windows.
    fn quiet(&self) -> bool {
        self.heard.len() == QUIET_WINDOWS && self.heard.iter().sum::<u64>() < MIN_GOOD_FRAMES
    }

    /// A call started during a sweep: back to the gain it set out from.
    fn call_off_sweep(&mut self) -> f64 {
        self.phase = Phase::Track;
        self.trial = None;
        self.baseline = None;
        self.drift = 0;
        self.strikes = 0;
        self.since_sweep = 0;
        self.forget_frames();
        self.note = Some(format!(
            "通話が始まったため、探すのをやめて {:.1} dB に戻しました",
            self.table[self.home]
        ));
        self.set_index(self.home)
    }

    fn start_sweep(&mut self, why: Option<&str>) -> f64 {
        let plan = self.sweep_points();
        self.home = self.index;
        self.forget_frames();
        self.index = plan[0];
        self.phase = Phase::Sweep {
            plan,
            next: 1,
            points: Vec::new(),
            first: None,
        };
        self.note = Some(match why {
            Some(why) => format!("{why}ため、最適なゲインを探しています"),
            None => "最適なゲインを探しています".into(),
        });
        self.set_index(self.index)
    }

    fn set_index(&mut self, index: usize) -> f64 {
        self.index = index;
        self.skip = self.settle;
        self.acc = Accumulator::default();
        self.recent.clear();
        self.table[index]
    }

    /// Whether decoded frames should be counted (see [`FrameCount`]):
    /// always, as trials compare windows measured before they start.
    pub fn counting(&self) -> bool {
        true
    }

    /// The trial's frames once decoded: moves to the other gain when it is
    /// clearly better; gives up after [`COUNT_WAIT_S`].
    fn settle_trial(&mut self, samples: u64, count: FrameCount) -> Option<f64> {
        let trial = self.trial.as_mut()?;
        let waited = trial.waited.as_mut()?;
        *waited += samples;
        let late = *waited as f64 / self.rate >= COUNT_WAIT_S;
        let mut total = |spans: &[(u64, u64)]| -> Option<(f64, f64)> {
            let mut frames = 0;
            let mut seconds = 0.0;
            for &(from, to) in spans {
                frames += count(from, to)?;
                seconds += to.saturating_sub(from) as f64 / 1e6;
            }
            Some((frames as f64, seconds))
        };
        let (Some(before), Some(other), Some(after)) = (
            total(&trial.before),
            total(&trial.at_other),
            total(&trial.after),
        ) else {
            if late {
                self.trial = None;
            }
            return None;
        };
        let trial = self.trial.take()?;
        let own = (before.0 + after.0) / (before.1 + after.1).max(1e-3);
        let there = other.0 / other.1.max(1e-3);
        let better =
            there > own * (1.0 + NUDGE_MARGIN) && (there - own) * other.1 >= NUDGE_MIN_FRAMES;
        let up = trial.other > trial.home;
        if !better || self.index != trial.home {
            // Next time the other way; after both ways, the other reach.
            self.upward = !up;
            if !up {
                self.reach = if self.reach == 1 { NUDGE_REACH } else { 1 };
            }
            return None;
        }
        self.upward = up;
        self.reach = 1;
        let (from, to) = (self.table[trial.home], self.table[trial.other]);
        self.note = Some(format!(
            "受信できたフレームが多い {to:.1} dB に移りました（{from:.1} dB から、毎秒 {own:.0} → {there:.0} フレーム）"
        ));
        // The floor follows the gain: measure it anew.
        self.baseline = None;
        self.drift = 0;
        Some(self.set_index(trial.other))
    }

    /// Feeds one block; `idle` means no call is active (a sweep or a trial
    /// may start; a call calls a sweep off). Returns a gain (dB) to set now.
    pub fn observe(&mut self, w: &Window, idle: bool, count: FrameCount) -> Option<f64> {
        self.since_sweep += w.samples;
        self.since_nudge += w.samples;
        self.since_start += w.samples;
        if !idle && matches!(self.phase, Phase::Sweep { .. } | Phase::Count { .. }) {
            return Some(self.call_off_sweep());
        }
        if let Some(gain) = self.settle_trial(w.samples, &mut *count) {
            return Some(gain);
        }
        if let Phase::Count {
            points,
            waited,
            first,
        } = &mut self.phase
        {
            *waited += w.samples;
            let late = *waited as f64 / self.rate >= COUNT_WAIT_S;
            let mut ready = true;
            for p in points.iter_mut().filter(|p| p.good.is_none()) {
                p.good = count(p.span.0, p.span.1).or(late.then_some(0));
                ready &= p.good.is_some();
            }
            if !ready {
                return None;
            }
            let points = std::mem::take(points);
            return Some(match first.take() {
                None => self.after_first_pass(points),
                Some(first) => self.finish_sweep(&in_turns(&first, &points)),
            });
        }
        if self.skip > 0 {
            self.skip = self.skip.saturating_sub(w.samples);
            return None;
        }
        self.acc.add(w, self.rate);
        if self.acc.samples < self.measure {
            return None;
        }
        let acc = std::mem::take(&mut self.acc);
        match &mut self.phase {
            Phase::Sweep {
                plan,
                next,
                points,
                first,
            } => {
                let span = acc.span.unwrap_or_default();
                points.push(Point {
                    index: self.index,
                    floor_db: acc.floor_db().unwrap_or(f64::NAN),
                    clipping: acc.clipping(),
                    peak: acc.peak,
                    span,
                    good: None,
                    measured: span.1.saturating_sub(span.0),
                });
                // Higher gains than one clipping heavily only clip more.
                let clipping = first.is_none() && acc.clipping() >= 4 * HEAVY_CLIPPING;
                if *next < plan.len() && !clipping {
                    let index = plan[*next];
                    *next += 1;
                    return Some(self.set_index(index));
                }
                let points = std::mem::take(points);
                let first = first.take();
                self.phase = Phase::Count {
                    points,
                    waited: 0,
                    first,
                };
                None
            }
            Phase::Count { .. } => None,
            Phase::Track => self.track_window(&acc, idle, count),
        }
    }

    /// Counts the good frames of the windows whose frames are decided.
    fn hear(&mut self, span: (u64, u64), count: FrameCount) {
        self.pending.push_back(span);
        // Channels far behind (or stopped): keep only the latest windows.
        while self.pending.len() > 8 * QUIET_WINDOWS {
            self.pending.pop_front();
        }
        while let Some(&(from, to)) = self.pending.front() {
            let Some(frames) = count(from, to) else {
                break;
            };
            self.pending.pop_front();
            self.heard.push_back(frames);
            while self.heard.len() > QUIET_WINDOWS {
                self.heard.pop_front();
            }
        }
    }

    /// One measurement window while tracking: a trial's step, or clipping,
    /// silence and drift ([`Self::track`]), or the start of a trial.
    fn track_window(&mut self, acc: &Accumulator, idle: bool, count: FrameCount) -> Option<f64> {
        let span = acc.span.unwrap_or_default();
        self.hear(span, count);
        if let Some(trial) = self.trial.as_mut() {
            if trial.waited.is_none() && self.index == trial.other {
                // A call or clipping: back at once, no verdict.
                if !idle || acc.clipping() > 0 {
                    let home = trial.home;
                    self.upward = home > trial.other;
                    self.trial = None;
                    return Some(self.set_index(home));
                }
                trial.at_other.push(span);
                if trial.at_other.len() < NUDGE_WINDOWS {
                    return None;
                }
                let home = trial.home;
                return Some(self.set_index(home));
            }
            if trial.waited.is_none() {
                trial.after.push(span);
                if trial.after.len() == NUDGE_WINDOWS {
                    trial.waited = Some(0);
                }
            }
        }
        self.recent.push_back(span);
        while self.recent.len() > NUDGE_WINDOWS {
            self.recent.pop_front();
        }
        if let Some(gain) = self.track(acc, idle) {
            self.trial = None;
            return Some(gain);
        }
        let every = if self.since_start as f64 / self.rate < FAST_NUDGES_S {
            FAST_NUDGE_EVERY_S
        } else {
            NUDGE_EVERY_S
        };
        let due = self.since_nudge as f64 / self.rate >= every;
        // Not before it is known whether anything decodes (a sweep then).
        if self.trial.is_some()
            || !due
            || !idle
            || acc.clipping() > 0
            || self.strikes > 0
            || self.recent.len() < NUDGE_WINDOWS
            || self.heard.len() < QUIET_WINDOWS
        {
            return None;
        }
        let top = self.table.len() - 1;
        let up = (self.upward && self.index < top) || self.index == 0;
        let other = if up {
            (self.index + self.reach).min(top)
        } else {
            self.index.saturating_sub(self.reach)
        };
        if other == self.index {
            return None;
        }
        self.since_nudge = 0;
        self.trial = Some(Trial {
            home: self.index,
            other,
            before: self.recent.iter().copied().collect(),
            at_other: Vec::new(),
            after: Vec::new(),
            waited: None,
        });
        Some(self.set_index(other))
    }

    /// The first pass is counted: measure its best gains again in turns, or
    /// decide now when frames cannot (none decoded, or a single candidate).
    fn after_first_pass(&mut self, points: Vec<Point>) -> f64 {
        let plan = candidates(&self.table, &points);
        if plan.len() < 2 {
            return self.finish_sweep(&points);
        }
        let gains: Vec<String> = plan
            .iter()
            .map(|&i| format!("{:.1}", self.table[i]))
            .collect();
        self.note = Some(format!(
            "{} dB を交互に受信して比べています",
            gains.join(" / ")
        ));
        // Rotating order: each candidate comes first, middle and last once.
        let turns: Vec<usize> = (0..ROUNDS)
            .flat_map(|round| {
                let plan = &plan;
                (0..plan.len()).map(move |k| plan[(k + round) % plan.len()])
            })
            .collect();
        let index = turns[0];
        self.phase = Phase::Sweep {
            plan: turns,
            next: 1,
            points: Vec::new(),
            first: Some(points),
        };
        self.set_index(index)
    }

    fn finish_sweep(&mut self, points: &[Point]) -> f64 {
        let choice = choose(&self.table, points);
        let index = choice.index;
        self.phase = Phase::Track;
        self.since_sweep = 0;
        self.since_nudge = 0;
        self.trial = None;
        self.baseline = None;
        self.drift = 0;
        self.strikes = 0;
        self.rise = choice.rise;
        let gain = self.table[index];
        self.note = Some(match (choice.frames_per_s, choice.rise) {
            (Some(f), _) => format!(
                "受信できたフレームの多い {gain:.1} dB を選びました（毎秒 {f:.0} フレーム）"
            ),
            (None, Some(rise)) => {
                format!("雑音の量から {gain:.1} dB を選びました（ADC の雑音より {rise:.1} dB 上）")
            }
            (None, None) => format!("{gain:.1} dB を選びました"),
        });
        self.swept = true;
        self.home = index;
        self.forget_frames();
        self.set_index(index)
    }

    fn track(&mut self, acc: &Accumulator, idle: bool) -> Option<f64> {
        // Clipping: down at once (a burst of light clipping waits a while).
        let clipping = acc.clipping();
        let step = match clipping {
            0 => {
                self.strikes = 0;
                0
            }
            c if c < HEAVY_CLIPPING => {
                self.strikes += 1;
                if self.strikes < LIGHT_CLIPPING_WINDOWS {
                    0
                } else {
                    1
                }
            }
            c if c < 4 * HEAVY_CLIPPING => 2,
            _ => 3,
        };
        if step > 0 && self.index > 0 {
            self.strikes = 0;
            let from = self.table[self.index];
            let index = self.index.saturating_sub(step);
            self.note = Some(format!(
                "飽和したため {from:.1} → {:.1} dB に下げました",
                self.table[index]
            ));
            // The floor follows the gain: measure it anew.
            self.baseline = None;
            self.drift = 0;
            return Some(self.set_index(index));
        }
        let seconds = self.since_sweep as f64 / self.rate;
        if let Some(floor) = acc.floor_db() {
            match self.baseline {
                None => self.baseline = Some(floor),
                Some(base) if (floor - base).abs() > DRIFT_DB => self.drift += acc.samples,
                Some(_) => self.drift = 0,
            }
        }
        // A sweep only while it cannot disturb anything: no call, and
        // nothing decoding.
        if !idle || !self.quiet() {
            return None;
        }
        if !self.swept {
            return Some(self.start_sweep(Some("受信できる波がない")));
        }
        if seconds >= RESWEEP_MIN_S && self.drift as f64 / self.rate >= DRIFT_S {
            return Some(self.start_sweep(Some("雑音の量が変わった")));
        }
        if seconds >= RESWEEP_EVERY_S {
            return Some(self.start_sweep(Some("一定時間たった")));
        }
        None
    }
}

struct Choice {
    index: usize,
    /// Its floor above the ADC's.
    rise: Option<f64>,
    /// The most good frames a second at any point, when frames decided.
    frames_per_s: Option<f64>,
}

/// The sweep's choice: by the floor ([`choose_by_floor`]) unless frames were
/// decoded; then the gain nearest that choice among those within 10 % of
/// the most good frames.
fn choose(table: &[f64], points: &[Point]) -> Choice {
    let (by_floor, floor_rise) = choose_by_floor(table, points);
    let adc = points.iter().map(|p| p.floor_db).find(|f| f.is_finite());
    let best = points.iter().filter_map(|p| p.good).max().unwrap_or(0);
    if best < MIN_GOOD_FRAMES {
        return Choice {
            index: by_floor,
            rise: floor_rise,
            frames_per_s: None,
        };
    }
    let distance = |p: &&Point| (table[p.index] - table[by_floor]).abs();
    let pick = points
        .iter()
        .filter(|p| p.good.unwrap_or(0) * 10 >= best * 9)
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .expect("the best point qualifies");
    let seconds = points
        .iter()
        .find(|p| p.good == Some(best))
        .map_or(1.0, |p| p.measured as f64 / 1e6)
        .max(1e-3);
    Choice {
        index: pick.index,
        rise: adc
            .filter(|_| pick.floor_db.is_finite())
            .map(|adc| pick.floor_db - adc),
        frames_per_s: Some(best as f64 / seconds),
    }
}

/// The gains of the first pass worth measuring again: of those with at
/// least [`CANDIDATE_SHARE`] of the most frames, the lowest, the highest and
/// the first pass's own choice (or the middle one), so that the turns span
/// every gain that may be best. None when frames do not decide.
fn candidates(table: &[f64], points: &[Point]) -> Vec<usize> {
    let best = points.iter().filter_map(|p| p.good).max().unwrap_or(0);
    if best < MIN_GOOD_FRAMES {
        return Vec::new();
    }
    let mut good: Vec<usize> = points
        .iter()
        .filter(|p| p.good.unwrap_or(0) as f64 >= best as f64 * CANDIDATE_SHARE)
        .map(|p| p.index)
        .collect();
    good.sort_unstable();
    good.dedup();
    if good.len() <= CANDIDATES {
        return good;
    }
    let (low, high) = (good[0], good[good.len() - 1]);
    let own = choose(table, points).index;
    let third = if own != low && own != high {
        own
    } else {
        good[good.len() / 2]
    };
    let mut plan = vec![low, third, high];
    plan.sort_unstable();
    plan
}

/// The first pass with the candidates' frames replaced by their turns' sums
/// (the other gains no longer compete); floors stay from the first pass.
fn in_turns(first: &[Point], turns: &[Point]) -> Vec<Point> {
    first
        .iter()
        .map(|p| {
            let mine: Vec<&Point> = turns.iter().filter(|t| t.index == p.index).collect();
            if mine.is_empty() {
                return Point { good: None, ..*p };
            }
            Point {
                good: Some(mine.iter().map(|t| t.good.unwrap_or(0)).sum()),
                measured: mine.iter().map(|t| t.measured).sum(),
                clipping: mine
                    .iter()
                    .map(|t| t.clipping)
                    .max()
                    .unwrap_or(0)
                    .max(p.clipping),
                peak: mine.iter().map(|t| t.peak).fold(p.peak, f32::max),
                ..*p
            }
        })
        .collect()
}

/// The lowest gain whose floor stands [`FLOOR_RISE_DB`] above the lowest
/// gain's, not past intermodulation, clipping or [`PEAK_LIMIT`]; and that
/// floor rise.
fn choose_by_floor(table: &[f64], points: &[Point]) -> (usize, Option<f64>) {
    let usable: Vec<&Point> = points.iter().filter(|p| p.floor_db.is_finite()).collect();
    let Some(adc) = usable.first().map(|p| p.floor_db) else {
        // No floor at all: the highest gain that neither clips nor peaks.
        let index = points
            .iter()
            .take_while(|p| p.clipping == 0 && p.peak <= PEAK_LIMIT)
            .last()
            .map_or(points[0].index, |p| p.index);
        return (index, None);
    };
    let mut choice: Option<&Point> = None;
    for (i, p) in usable.iter().enumerate() {
        if p.clipping > 0 || p.peak > PEAK_LIMIT {
            break;
        }
        if i > 0 {
            let q = usable[i - 1];
            let slope = (p.floor_db - q.floor_db) / (table[p.index] - table[q.index]);
            if slope > IMD_SLOPE && p.floor_db - adc > 3.0 {
                break;
            }
        }
        choice = Some(p);
        if p.floor_db - adc >= FLOOR_RISE_DB {
            break;
        }
    }
    match choice {
        Some(p) => (p.index, Some(p.floor_db - adc)),
        // Even the lowest gain clips: start there, clipping steps lower.
        None => (usable[0].index, None),
    }
}

/// Bins next to a receive channel's that still see its signal: each bin
/// passes about ±12 kHz, two bin spacings.
const CHANNEL_SPREAD_BINS: i64 = 3;

/// The noise floor of a block from the channelizer's per-bin power (index
/// k: k bins above the centre, wrapping): a low percentile over bins at
/// least two away from DC and [`CHANNEL_SPREAD_BINS`] away from every
/// receive channel's bin, within 85 % of the band. (The dongle's filters
/// roll off near the edges, but they attenuate the ADC's noise and the
/// tuner's alike, so the floor still follows the gain the same way.)
pub fn noise_floor_db(power: &[f64], channel_bins: &[usize]) -> Option<f64> {
    let m = power.len() as i64;
    if m < 8 {
        return None;
    }
    let edge = (m as f64 * 0.425).floor() as i64;
    let mut levels: Vec<f64> = (0..m)
        .filter_map(|k| {
            let signed = if k < m / 2 { k } else { k - m };
            let near = channel_bins.iter().any(|&c| {
                let d = (k - c as i64).rem_euclid(m);
                d <= CHANNEL_SPREAD_BINS || d >= m - CHANNEL_SPREAD_BINS
            });
            let p = power[k as usize];
            (signed.abs() >= 2 && signed.abs() <= edge && !near && p > 0.0)
                .then(|| 10.0 * p.log10())
        })
        .collect();
    if levels.len() < 3 {
        return None;
    }
    levels.sort_by(f64::total_cmp);
    Some(levels[levels.len() / 4])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtl_tcp::GAINS_TENTH_DB;

    const RATE: f64 = 240_000.0;

    /// A receiver whose floor is the ADC's (-60 dB) plus the tuner's noise
    /// (-90 dB + gain), plus intermodulation rising 3 dB a dB above
    /// `imd_from`, clipping above `clip_from`.
    struct Model {
        imd_from: f64,
        clip_from: f64,
        /// Extra floor (interference), dB.
        extra: f64,
    }
    impl Model {
        fn window(&self, gain: f64) -> Window {
            let tuner = -90.0 + gain;
            let imd = -75.0 + 3.0 * (gain - self.imd_from);
            let floor = self.extra
                + 10.0
                    * (10f64.powf(-6.0) + 10f64.powf(tuner / 10.0) + 10f64.powf(imd / 10.0))
                        .log10();
            let samples = (RATE * 0.04) as u64;
            Window {
                end_us: 0,
                floor_db: Some(floor),
                clipped: if gain > self.clip_from {
                    samples / 20
                } else {
                    0
                },
                samples,
                peak: (0.002 * 10f64.powf(gain / 20.0)).min(1.0) as f32,
            }
        }
    }
    /// Runs the optimizer against `model` for `seconds`; returns the gains
    /// it set.
    fn run(
        model: &Model,
        opt: &mut GainOptimizer,
        gain: &mut f64,
        seconds: f64,
        idle: bool,
    ) -> Vec<f64> {
        let mut set = Vec::new();
        for _ in 0..(seconds / 0.04) as usize {
            if let Some(g) = opt.observe(&model.window(*gain), idle, &mut |_, _| Some(0)) {
                *gain = g;
                set.push(g);
            }
        }
        set
    }

    #[test]
    fn decoded_frames_overrule_the_floor() {
        // The floor alone points at about 37 dB, but out-of-band stations
        // desensitize the tuner from 30 dB on: frames are best at 25-30 dB.
        let model = Model {
            imd_from: 100.0,
            clip_from: 100.0,
            extra: 0.0,
        };
        let frames = |gain: f64| -> u64 {
            if gain < 15.0 {
                0
            } else if gain <= 31.0 {
                10
            } else {
                3
            }
        };
        let (mut opt, mut gain) = GainOptimizer::sweeping(&GAINS_TENTH_DB, RATE);
        // The gain in force over each 40 ms block, by session time.
        let mut history: Vec<(u64, f64)> = Vec::new();
        let mut now = 0u64;
        for _ in 0..(50.0 / 0.04) as usize {
            now += 40_000;
            history.push((now, gain));
            let mut w = model.window(gain);
            w.end_us = now;
            let mut count = |from: u64, to: u64| {
                // Channels lag the session by 200 ms.
                (now >= to + 200_000).then(|| {
                    history
                        .iter()
                        .filter(|(end, _)| *end > from && *end <= to)
                        .map(|(_, g)| frames(*g))
                        .sum()
                })
            };
            if let Some(g) = opt.observe(&w, true, &mut count) {
                gain = g;
            }
        }
        assert_eq!(opt.status().phase, "tracking");
        assert!((15.0..=31.0).contains(&gain), "{gain}");
        // Of the equally good gains, the one nearest the floor's choice.
        assert!(gain >= 29.0, "{gain}");
        assert!(opt.status().note.unwrap().contains("フレーム"));
    }

    /// Runs a sweep where the good frames a 40 ms block brings depend on the
    /// gain then in force and on the session time (s); returns the choice.
    fn sweep_with_frames(frames: impl Fn(f64, f64) -> u64) -> (f64, GainOptimizer) {
        let (gain, opt, _) = drive(Start::Sweep, 60.0, |_| true, frames);
        assert_eq!(opt.status().phase, "tracking");
        (gain, opt)
    }

    /// How [`drive`] starts the optimizer.
    enum Start {
        /// A sweep from the start (the sweep's own tests).
        Sweep,
        /// As the app starts it, at this remembered gain or [`START_DB`].
        At(Option<f64>),
    }

    /// Runs the optimizer for `seconds`; `idle` and the good frames a 40 ms
    /// block brings depend on the session time (s) (and the frames on the
    /// gain then in force). Returns the gain it settled at (a trial under
    /// way aside), the optimizer and every gain set (time, dB), the first
    /// gain included.
    fn drive(
        start: Start,
        seconds: f64,
        idle: impl Fn(f64) -> bool,
        frames: impl Fn(f64, f64) -> u64,
    ) -> (f64, GainOptimizer, Vec<(f64, f64)>) {
        let model = Model {
            imd_from: 100.0,
            clip_from: 100.0,
            extra: 0.0,
        };
        let (mut opt, mut gain) = match start {
            Start::Sweep => GainOptimizer::sweeping(&GAINS_TENTH_DB, RATE),
            Start::At(db) => GainOptimizer::new(&GAINS_TENTH_DB, RATE, db).unwrap(),
        };
        let mut history: Vec<(u64, f64)> = Vec::new();
        let mut set = vec![(0.0, gain)];
        let mut now = 0u64;
        for _ in 0..(seconds / 0.04) as usize {
            now += 40_000;
            history.push((now, gain));
            let mut w = model.window(gain);
            w.end_us = now;
            let mut count = |from: u64, to: u64| {
                (now >= to + 200_000).then(|| {
                    history
                        .iter()
                        .filter(|(end, _)| *end > from && *end <= to)
                        .map(|(end, g)| frames(*g, *end as f64 / 1e6))
                        .sum()
                })
            };
            if let Some(g) = opt.observe(&w, idle(now as f64 / 1e6), &mut count) {
                gain = g;
                set.push((now as f64 / 1e6, g));
            }
        }
        (settled(&opt), opt, set)
    }

    /// The gain it is at, a trial under way aside.
    fn settled(opt: &GainOptimizer) -> f64 {
        opt.table[opt.trial.as_ref().map_or(opt.index, |t| t.home)]
    }

    /// Table steps between two gains.
    fn steps(a: f64, b: f64) -> usize {
        let index = |g: f64| {
            GAINS_TENTH_DB
                .iter()
                .position(|&t| (f64::from(t) / 10.0 - g).abs() < 0.05)
                .unwrap()
        };
        index(a).abs_diff(index(b))
    }

    #[test]
    fn with_frames_decoding_it_never_sweeps_and_moves_in_small_steps() {
        // Everything from 15 dB on decodes alike, from a remembered gain and
        // from the default: the gain stays where it started, and the trials
        // go at most two steps away and come back.
        let alike = |gain: f64, _: f64| -> u64 { u64::from(gain >= 15.0) * 10 };
        for (start, expected) in [(Some(40.2), 40.2), (None, START_DB)] {
            let (gain, opt, set) = drive(Start::At(start), 300.0, |_| true, alike);
            assert_eq!(set[0].1, expected);
            assert_eq!(gain, expected, "{set:?}");
            assert!(set.len() > 10, "trials ran: {set:?}");
            assert!(
                set.iter().all(|&(_, g)| steps(g, expected) <= NUDGE_REACH),
                "{set:?}"
            );
            assert_eq!(opt.status().phase, "tracking");
            assert!(opt.status().note.unwrap().contains("から始めました"));
        }
        // Better two steps below a flat stretch: the trials find it.
        let below = |gain: f64, _: f64| -> u64 {
            if gain < 15.0 {
                0
            } else if gain <= 31.0 {
                10
            } else {
                3
            }
        };
        let (gain, opt, set) = drive(Start::At(None), 60.0, |_| true, below);
        assert!((15.0..=31.0).contains(&gain), "{set:?}");
        assert!(
            set.windows(2).all(|w| steps(w[0].1, w[1].1) <= NUDGE_REACH),
            "{set:?}"
        );
        assert!(opt.status().note.unwrap().contains("に移りました"));
    }

    #[test]
    fn nothing_decoding_sweeps_and_a_call_calls_the_sweep_off() {
        // Nothing on the air: after a few seconds at the start gain, a sweep.
        let (_, opt, set) = drive(Start::At(Some(29.7)), 6.0, |_| true, |_, _| 0);
        assert_eq!(opt.status().phase, "sweeping", "{set:?}");
        assert!(opt.status().note.unwrap().contains("受信できる波がない"));
        assert!(set.iter().all(|&(t, g)| t > 3.5 || g == 29.7), "{set:?}");
        // A call starts at 8 s: straight back to the start gain, and no
        // sweep or trial while it lasts.
        let (gain, opt, set) = drive(
            Start::At(Some(29.7)),
            60.0,
            |t| t < 8.0,
            |_, t| {
                if t >= 8.0 {
                    10
                } else {
                    0
                }
            },
        );
        assert_eq!(gain, 29.7);
        assert_eq!(opt.status().phase, "tracking");
        assert!(opt.status().note.unwrap().contains("通話が始まったため"));
        let after: Vec<_> = set.iter().filter(|&&(t, _)| t >= 8.0).collect();
        assert_eq!(after.len(), 1, "{set:?}");
        assert!(after[0].0 < 8.1, "{set:?}");
    }

    #[test]
    fn a_remembered_gain_is_where_it_starts() {
        let (opt, first) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, Some(40.0)).unwrap();
        assert_eq!(first, 40.2);
        assert_eq!(opt.status().phase, "tracking");
        assert_eq!(opt.status().gain_db, Some(40.2));
        assert!(opt.status().note.unwrap().starts_with("前回の 40.2 dB"));
        let (_, first) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, Some(f64::NAN)).unwrap();
        assert_eq!(first, START_DB);
    }

    #[test]
    fn while_tracking_the_gain_steps_to_where_more_frames_decode() {
        // At first stations desensitize the tuner above 31 dB; after 70 s
        // they are gone and up to 42 dB decodes better.
        let frames = |gain: f64, t: f64| -> u64 {
            match (gain, t < 70.0) {
                (g, _) if g < 15.0 => 0,
                (g, _) if g <= 31.0 => 10,
                (_, true) => 7,
                (g, false) if g <= 42.0 => 13,
                _ => 9,
            }
        };
        let (gain, opt, set) = drive(Start::Sweep, 400.0, |_| true, frames);
        assert!((31.0..=42.0).contains(&gain), "{gain} {set:?}");
        assert!(opt.status().note.unwrap().contains("に移りました"));
        // Before the change it stayed in the best range (trials return).
        let before: Vec<f64> = set
            .iter()
            .filter(|(t, _)| (60.0..70.0).contains(t))
            .map(|&(_, g)| g)
            .collect();
        assert!(before.iter().all(|&g| g <= 34.0), "{before:?}");
    }

    #[test]
    fn trials_wait_for_quiet_and_equal_frames_keep_the_gain() {
        // Better frames higher up, but a call is active all along: no
        // trials, the start gain stays.
        let better_above = |gain: f64, _: f64| -> u64 { (gain / 5.0) as u64 };
        let (gain, _, set) = drive(Start::At(None), 200.0, |_| false, better_above);
        assert_eq!(set.len(), 1, "{set:?}");
        assert_eq!(gain, START_DB);
        // After the sweep, a call from 60 s on: a trial under way returns
        // at once, and the gain it had then stays.
        let (home, _, _) = drive(Start::Sweep, 60.0, |_| true, better_above);
        let (gain, _, set) = drive(Start::Sweep, 200.0, |t| t < 60.0, better_above);
        let later: Vec<_> = set.iter().filter(|&&(t, _)| t >= 60.0).collect();
        assert!(
            later.len() <= 1 && later.iter().all(|&&(t, _)| t < 60.6),
            "{set:?}"
        );
        assert_eq!(gain, home);
        assert_eq!(set.last().unwrap().1, home);
    }

    #[test]
    fn a_call_starting_during_the_sweep_does_not_favour_the_later_gains() {
        // Up to 31 dB the tuner decodes best; above, stations desensitize
        // it. Midway through the first pass (from 33 dB on) a call adds
        // frames, so the higher gains look best in that pass.
        let (gain, opt) = sweep_with_frames(|gain, t| {
            let base = if gain < 15.0 {
                0
            } else if gain <= 31.0 {
                10
            } else {
                7
            };
            base + if t > 10.0 { 4 } else { 0 }
        });
        assert!((15.0..=31.0).contains(&gain), "{gain}");
        assert!(opt.status().note.unwrap().contains("フレーム"));
    }

    #[test]
    fn a_steady_rise_over_the_sweep_still_ends_near_the_floor_choice() {
        // Frames rise steadily over time: with one pass the highest gain
        // would always look best.
        let (gain, _) =
            sweep_with_frames(|gain, t| if gain < 15.0 { 0 } else { 8 + (t / 2.0) as u64 });
        // All candidates are alike in turns: the nearest the floor's choice.
        assert!((33.0..=41.0).contains(&gain), "{gain}");
    }

    #[test]
    fn the_sweep_picks_the_knee_where_tuner_noise_overtakes_the_adc() {
        let model = Model {
            imd_from: 100.0,
            clip_from: 100.0,
            extra: 0.0,
        };
        let (mut opt, mut gain) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, None).unwrap();
        assert_eq!(opt.status().phase, "tracking");
        // Nothing decodes: a sweep after a few seconds, about 11 points at
        // 1.25 s each.
        let set = run(&model, &mut opt, &mut gain, 25.0, true);
        assert_eq!(opt.status().phase, "tracking");
        assert!(set.len() >= 11, "{set:?}");
        // ADC floor -60 dB; tuner noise -90 + g: 8 dB above needs g ≈ 37.
        assert!((36.0..=41.0).contains(&gain), "{gain}");
        let rise = opt.status().floor_rise_db.unwrap();
        assert!(rise >= FLOOR_RISE_DB, "{rise}");
        // Then it stays put: with nothing decoded, its trials of the next
        // gains find nothing better and return.
        let chosen = gain;
        let set = run(&model, &mut opt, &mut gain, 60.0, true);
        assert!(!set.is_empty());
        assert!(set.iter().all(|&g| (g - chosen).abs() < 5.0), "{set:?}");
        assert_eq!(gain, chosen);
    }

    #[test]
    fn intermodulation_and_clipping_keep_the_gain_lower() {
        // Strong out-of-band stations: the floor shoots up from 25 dB on.
        let imd = Model {
            imd_from: 25.0,
            clip_from: 100.0,
            extra: 0.0,
        };
        let (mut opt, mut gain) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, None).unwrap();
        run(&imd, &mut opt, &mut gain, 25.0, true);
        assert!(gain <= 30.0, "{gain}");
        // Clipping from 30 dB: the start gain steps down at once, and the
        // choice stays below.
        let clip = Model {
            imd_from: 100.0,
            clip_from: 30.0,
            extra: 0.0,
        };
        let (mut opt, mut gain) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, None).unwrap();
        let set = run(&clip, &mut opt, &mut gain, 1.5, true);
        assert!(set.first().is_some_and(|&g| g < 30.0), "{set:?}");
        run(&clip, &mut opt, &mut gain, 25.0, true);
        assert!(gain <= 30.0, "{gain}");
    }

    #[test]
    fn clipping_while_tracking_steps_down_at_once() {
        let mut model = Model {
            imd_from: 100.0,
            clip_from: 100.0,
            extra: 0.0,
        };
        let (mut opt, mut gain) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, None).unwrap();
        run(&model, &mut opt, &mut gain, 25.0, true);
        let chosen = gain;
        // A strong station appears.
        model.clip_from = chosen - 1.0;
        let set = run(&model, &mut opt, &mut gain, 10.0, false);
        assert!(!set.is_empty() && gain < chosen, "{set:?}");
        assert!(opt.status().note.unwrap().contains("飽和したため"));
        assert_eq!(opt.status().phase, "tracking");
    }

    #[test]
    fn a_moved_floor_resweeps_only_when_idle_and_not_too_soon() {
        let model = Model {
            imd_from: 100.0,
            clip_from: 100.0,
            extra: 0.0,
        };
        let (mut opt, mut gain) = GainOptimizer::new(&GAINS_TENTH_DB, RATE, None).unwrap();
        run(&model, &mut opt, &mut gain, 25.0, true);
        // The floor jumps 10 dB (new interference) for a minute: within five
        // minutes of the sweep nothing happens.
        let louder = Model {
            imd_from: 100.0,
            clip_from: 100.0,
            extra: 10.0,
        };
        let chosen = gain;
        let set = run(&louder, &mut opt, &mut gain, 60.0, true);
        assert!(set.iter().all(|&g| (g - chosen).abs() < 5.0), "{set:?}");
        assert_eq!(opt.status().phase, "tracking");
        // Later, during a call: still nothing (a trial under way returns).
        let set = run(&louder, &mut opt, &mut gain, 300.0, false);
        assert!(set.len() <= 1 && gain == chosen, "{set:?}");
        // Idle: a new sweep starts.
        let set = run(&louder, &mut opt, &mut gain, 1.0, true);
        assert_eq!(set.len(), 1);
        assert_eq!(opt.status().phase, "sweeping");
        assert!(opt.status().note.unwrap().contains("雑音の量が変わった"));
    }

    #[test]
    fn the_floor_skips_dc_band_edges_and_channel_bins() {
        let mut power = vec![1e-6; 40];
        power[0] = 1.0; // DC spike
        power[2..=8].fill(1.0); // a channel at bin 5 and its spread
        power[20] = 1.0; // the band edge
        for k in [13, 14, 15, 16, 24, 25, 26, 27] {
            power[k] = 1e-7;
        }
        // Bins 2–17 and 23–38 qualify, except around the channel (2–8).
        let floor = noise_floor_db(&power, &[5]).unwrap();
        assert!((-70.1..=-69.9).contains(&floor), "{floor}");
        let none_near = noise_floor_db(&power, &[]).unwrap();
        assert!(none_near < 0.0);
        assert_eq!(noise_floor_db(&power[..4], &[]), None);
    }
}
