//! Built-in RTL-SDR driver (Android): the dongle is driven directly over USB
//! with the vendored pure-Rust `rtlsdr-nusb`, so no separate driver app or
//! RTL-TCP connection is needed.
//!
//! Android apps cannot open USB devices themselves: the app's Java side asks
//! for permission, opens the device and hands its file descriptor over with
//! [`offer_fd`]. A session waiting for a dongle (at start or after the dongle
//! dropped off the bus) reports it through [`wants_device`], so the Java side
//! knows when to look for one.
use crate::{
    diag::note,
    rtl_tcp::{AutoGain, GAINS_TENTH_DB},
    source::Read,
    Complex32,
};
use rtlsdr_nusb::{Device, MaybeFuture, RxStream};
use serde::{Deserialize, Serialize};
use std::{
    os::fd::{BorrowedFd, OwnedFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    pub sample_rate: u32,
    pub center_hz: u32,
    /// Manual LNA + mixer gain in dB; `None` selects automatic gain: manual
    /// gain stepped down from the top while the ADC clips (as RTL-TCP does in
    /// v1.8; the tuner's own AGC clips this wideband input) and back up once
    /// the input has headroom again.
    pub gain_db: Option<f64>,
    #[serde(default)]
    pub ppm: i32,
    /// Keep trying to reopen the dongle this long after it stops or drops
    /// off the bus (0: fail at once).
    #[serde(default = "default_reconnect_seconds")]
    pub reconnect_seconds: u32,
    /// Power an active antenna or LNA through the coaxial cable (GPIO 0).
    /// The phone supplies that current too.
    #[serde(default)]
    pub bias_tee: bool,
    /// Automatic gain (no `gain_db`) chosen by the noise floor instead of
    /// the highest gain that does not clip (see `crate::gain`).
    #[serde(default)]
    pub gain_optimize: bool,
    /// With `gain_optimize`: the gain to start at, the one the optimizer
    /// settled on last time (see `crate::gain::GainOptimizer::new`).
    #[serde(default)]
    pub gain_start_db: Option<f64>,
}
/// Ten minutes: a dongle the phone stopped powering only returns once it is
/// replugged, and a person needs longer than a minute to notice and do that.
/// Reception then resumes by itself (the session can be stopped meanwhile).
fn default_reconnect_seconds() -> u32 {
    600
}
impl Config {
    pub fn validate(&self) -> Result<(), String> {
        if !(225_001..=300_000).contains(&self.sample_rate)
            && !(900_001..=3_200_000).contains(&self.sample_rate)
        {
            return Err(
                "USB: サンプルレートは 225001–300000 または 900001–3200000 S/s を指定してください"
                    .into(),
            );
        }
        if self.center_hz == 0 {
            return Err("USB: 中心周波数は 0 より大きい値を指定してください".into());
        }
        if self
            .gain_db
            .is_some_and(|g| !g.is_finite() || !(0.0..=52.5).contains(&g))
            || !(-488..=488).contains(&self.ppm)
        {
            return Err(
                "USB: ゲインは 0–52.5 dB（空欄で自動）、周波数補正は −488–488 ppm を指定してください"
                    .into(),
            );
        }
        Ok(())
    }
}

/// What the Java side knows about the dongle besides its descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Identity {
    /// Let the driver read the USB strings itself.
    #[default]
    Unknown,
    /// Android reported manufacturer "RTLSDRBlog", product "Blog V4".
    BlogV4,
    /// Android read the strings and they are not a Blog V4.
    Other,
}
impl Identity {
    pub fn from_code(code: i32) -> Self {
        match code {
            1 => Self::BlogV4,
            2 => Self::Other,
            _ => Self::Unknown,
        }
    }
}
/// The descriptor most recently handed over by the Java side, and its
/// number (see [`OFFER_TTL`]).
static OFFERED: Mutex<Option<(OwnedFd, Identity, u64)>> = Mutex::new(None);
static OFFERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// A descriptor nobody took this long after it was offered is closed. The
/// Java side opens the dongle just before a session starts, and a waiting
/// session takes it within 0.2 s; one left over (reception did not start,
/// was stopped just then, or gave up) would otherwise keep the departed or
/// idle dongle open until the next session, and the phone counts it as in
/// use: its OTG setting stayed locked while the app found no dongle.
const OFFER_TTL: Duration = Duration::from_secs(15);
/// A session is waiting for a dongle.
static WANTED: AtomicBool = AtomicBool::new(false);

/// Hands over an opened USB device. The descriptor is duplicated, so the
/// caller keeps (and may later close) its own.
pub fn offer_fd(fd: i32, identity: Identity) {
    if fd < 0 {
        return;
    }
    // SAFETY: the caller passes a descriptor that is open for this call.
    let owned = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
    match owned {
        Ok(owned) => {
            note(format!(
                "ドライバー: ドングルを受け取りました（{identity:?}）"
            ));
            let number = OFFERS.fetch_add(1, Ordering::Relaxed) + 1;
            *OFFERED.lock().unwrap() = Some((owned, identity, number));
            expire_offer(number, OFFER_TTL);
        }
        Err(e) => note(format!("ドライバー: 受け取った接続を複製できません（{e}）")),
    }
}
/// Whether a session is waiting for [`offer_fd`].
pub fn wants_device() -> bool {
    WANTED.load(Ordering::Relaxed)
}
fn take_offered() -> Option<(OwnedFd, Identity)> {
    OFFERED
        .lock()
        .unwrap()
        .take()
        .map(|(fd, identity, _)| (fd, identity))
}
/// Closes offer `number` if it is still untaken after `ttl`.
fn expire_offer(number: u64, ttl: Duration) {
    let spawned = std::thread::Builder::new()
        .name("usb-offer".into())
        .spawn(move || {
            std::thread::sleep(ttl);
            let mut offered = OFFERED.lock().unwrap();
            if offered.as_ref().is_some_and(|o| o.2 == number) {
                *offered = None;
                drop(offered);
                note("ドライバー: 受け取ったドングルが使われなかったので閉じました");
            }
        });
    if let Err(e) = spawned {
        note(format!(
            "ドライバー: 期限切れの接続を閉じる準備ができません（{e}）"
        ));
    }
}

/// How long `open` waits for the Java side (permission dialog included).
const OPEN_WAIT: Duration = Duration::from_secs(30);
const RETRY_EVERY: Duration = Duration::from_millis(200);
/// No samples for this long: the dongle stalled.
const STALL: Duration = Duration::from_secs(5);
/// A dongle that just came back on USB is left alone this long before it is
/// initialised (it dropped off during initialisation 15 ms after returning).
const SETTLE: Duration = Duration::from_secs(1);
fn settle(stop: &AtomicBool) {
    let settled = Instant::now();
    while settled.elapsed() < SETTLE && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Opening from a descriptor needs Linux usbfs (Android is Linux).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn open_device(
    _config: &Config,
    (_fd, _identity): (OwnedFd, Identity),
    _auto_index: Option<u32>,
    _reset: bool,
) -> Result<(Device, RxStream), String> {
    Err("USB: 内蔵ドライバーは Android 版でのみ使えます".into())
}
#[cfg(any(target_os = "linux", target_os = "android"))]
/// With `reset`, the dongle gets a USB port reset first: a reconnection
/// without one could not revive a dongle that stopped answering without
/// leaving the bus (only unplugging it helped).
fn open_device(
    config: &Config,
    (fd, identity): (OwnedFd, Identity),
    auto_index: Option<u32>,
    reset: bool,
) -> Result<(Device, RxStream), String> {
    let gain_db = config
        .gain_db
        .unwrap_or_else(|| gain_at(auto_index.unwrap_or(0)));
    let gain = rtlsdr_nusb::GainConfig::Manual(gain_db as f32);
    let device = Device::builder()
        .frequency_hz(config.center_hz.into())
        .sample_rate_hz(config.sample_rate)
        .gain(gain)
        .correction_ppm(config.ppm)
        .bias_tee(config.bias_tee);
    let (manufacturer, product) = match identity {
        Identity::BlogV4 => (Some("RTLSDRBlog".into()), Some("Blog V4".into())),
        Identity::Other => (Some(String::new()), Some(String::new())),
        Identity::Unknown => (None, None),
    };
    let device = if reset {
        device
            .open_fd_with_strings_after_reset(fd, manufacturer, product)
            .wait()
    } else {
        device
            .open_fd_with_strings(fd, manufacturer, product)
            .wait()
    }
    .map_err(|e| format!("USB: ドングルを初期化できません ({e})"))?;
    let mut rx = device
        .rx_stream()
        .map_err(|e| format!("USB: 受信を開始できません ({e})"))?;
    rx.start()
        .wait()
        .map_err(|e| format!("USB: 受信を開始できません ({e})"))?;
    note(format!(
        "ドライバー: 受信を開始しました（{} · {} S/s · {} Hz · ゲイン {}{gain_db} dB）",
        describe(&device),
        config.sample_rate,
        config.center_hz,
        if config.gain_db.is_none() {
            "自動 "
        } else {
            ""
        },
    ));
    Ok((device, rx))
}
/// Gain in dB at an index of the gain table.
fn gain_at(index: u32) -> f64 {
    let table = &GAINS_TENTH_DB;
    f64::from(table[(index as usize).min(table.len() - 1)]) / 10.0
}
/// Automatic gain for a session without a manual gain, starting at the top
/// of the table (or where an earlier connection stepped down to).
fn auto_gain(config: &Config, index: Option<u32>) -> Option<AutoGain> {
    if config.gain_db.is_some() {
        return None;
    }
    let mut gain = AutoGain::new(GAINS_TENTH_DB.len() as u32, config.sample_rate)?;
    if let Some(index) = index {
        gain.index = gain.index.min(index);
    }
    Some(gain)
}
/// Clipped I/Q components and the largest component (0–255) for the
/// automatic gain. The rtlsdr-nusb conversion maps ADC codes 0 and 255 to
/// exactly ∓1.0.
fn clipped(samples: &[rtlsdr_nusb::Complex32]) -> (u64, u32) {
    let (mut clipped, mut peak) = (0, 0f32);
    for s in samples {
        let (re, im) = (s.re.abs(), s.im.abs());
        clipped += u64::from(re >= 1.0) + u64::from(im >= 1.0);
        peak = peak.max(re).max(im);
    }
    (clipped, (peak.min(1.0) * 255.0).round() as u32)
}

/// Tuner and V4 handling of an opened dongle, for the app's status line.
fn describe(device: &Device) -> String {
    let info = device.info();
    let tuner = match info.tuner {
        rtlsdr_nusb::TunerKind::R820T => "R820T",
        rtlsdr_nusb::TunerKind::R828D => "R828D",
        _ => "不明なチューナー",
    };
    if info.rtl_sdr_blog_v4 {
        format!("{tuner} · RTL-SDR Blog V4")
    } else if info.tuner == rtlsdr_nusb::TunerKind::R828D {
        // Not a Blog V4: driven as a plain R828D with its own 16 MHz crystal.
        format!("{tuner}（16 MHz・V4 以外）")
    } else {
        tuner.into()
    }
}

pub struct Usb {
    config: Config,
    /// Tuner and V4 handling, e.g. "R828D · RTL-SDR Blog V4".
    info: String,
    /// USB transfer errors the driver recovered from, over all connections.
    transfer_errors: u64,
    /// Kept for the stream's lifetime (shut down on drop).
    device: Option<Device>,
    rx: Option<RxStream>,
    scratch: Vec<rtlsdr_nusb::Complex32>,
    dropped: u64,
    last_data: Instant,
    lost_at: Option<Instant>,
    cause: String,
    pub failed_attempts: u32,
    /// Why the last reconnection attempt failed (in the error when it gives up).
    last_failure: Option<String>,
    pub reconnects: u64,
    /// Transfer errors already noted, and when (notes at most once a second).
    noted_errors: (u64, Instant),
    /// Automatic gain (no manual gain set); kept across reconnections.
    auto_gain: Option<AutoGain>,
    /// When the gain was last written to the tuner: a connection lost right
    /// after it points at that write, not at the cable or the power.
    gain_changed: Option<Instant>,
}
impl Usb {
    pub fn open(config: &Config, stop: &AtomicBool) -> Result<Self, String> {
        Self::open_within(config, stop, OPEN_WAIT)
    }
    /// Waits up to `wait` for the Java side to hand over the dongle, and
    /// keeps trying within that time when initialising it fails: a dongle
    /// whose plug is losing contact can drop off in the middle, and a
    /// descriptor can be stale (its dongle left USB since). Attempts
    /// alternate between a plain open and one after a USB reset, as
    /// reconnections do.
    fn open_within(config: &Config, stop: &AtomicBool, wait: Duration) -> Result<Self, String> {
        config.validate()?;
        // The Java side opens the dongle just before the session starts, so
        // an offered descriptor is taken; one that turns out stale only
        // costs an attempt.
        WANTED.store(true, Ordering::Relaxed);
        note("ドライバー: ドングルを待っています");
        let started = Instant::now();
        let auto_gain = auto_gain(config, None);
        let mut failures = 0u32;
        let mut last_failure: Option<String> = None;
        loop {
            if stop.load(Ordering::Relaxed) {
                WANTED.store(false, Ordering::Relaxed);
                // One offered just now belongs to nobody.
                drop(take_offered());
                return Err("USB: 接続を中止しました".into());
            }
            if let Some(fd) = take_offered() {
                // Not asked for again while this one is being initialised.
                WANTED.store(false, Ordering::Relaxed);
                if failures > 0 {
                    settle(stop);
                }
                let index = auto_gain.as_ref().map(|g| g.index);
                match open_device(config, fd, index, failures % 2 == 1) {
                    Ok((device, rx)) => return Ok(Self::connected(config, device, rx, auto_gain)),
                    Err(e) => {
                        failures += 1;
                        note(format!(
                            "ドライバー: {e}（{failures} 回目の失敗。ドングルをもう一度受け取って試します）"
                        ));
                        last_failure = Some(e);
                        WANTED.store(true, Ordering::Relaxed);
                    }
                }
                continue;
            }
            if started.elapsed() >= wait {
                WANTED.store(false, Ordering::Relaxed);
                drop(take_offered());
                let seconds = wait.as_secs();
                note(format!(
                    "ドライバー: {seconds} 秒待ってもドングルを使えませんでした"
                ));
                return Err(match last_failure {
                    Some(e) => format!(
                        "{e}（{seconds} 秒間に {failures} 回試しましたが初期化できませんでした。ドングルの差し込みとケーブルを確認してください）"
                    ),
                    None => format!(
                        "USB: {seconds} 秒待ちましたが、ドングルを使えませんでした。挿さっているか、USB の使用を許可したかを確認してください"
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    /// A session whose connection was lost (no device), for tests.
    #[cfg(test)]
    fn connected_for_test(config: &Config) -> Self {
        Self {
            config: config.clone(),
            info: String::new(),
            transfer_errors: 0,
            device: None,
            rx: None,
            scratch: Vec::new(),
            dropped: 0,
            last_data: Instant::now(),
            lost_at: None,
            cause: String::new(),
            failed_attempts: 0,
            last_failure: None,
            reconnects: 0,
            noted_errors: (0, Instant::now()),
            gain_changed: None,
            auto_gain: None,
        }
    }
    fn connected(
        config: &Config,
        device: Device,
        rx: RxStream,
        auto_gain: Option<AutoGain>,
    ) -> Self {
        Self {
            config: config.clone(),
            info: describe(&device),
            transfer_errors: 0,
            device: Some(device),
            rx: Some(rx),
            scratch: Vec::new(),
            dropped: 0,
            last_data: Instant::now(),
            lost_at: None,
            cause: String::new(),
            failed_attempts: 0,
            last_failure: None,
            reconnects: 0,
            noted_errors: (0, Instant::now()),
            gain_changed: None,
            auto_gain,
        }
    }
    pub fn reconnecting(&self) -> bool {
        self.rx.is_none()
    }
    /// Lets the dongle go and opens it again, as a lost one would be (see
    /// [`crate::session`]'s recovery). False when it would not.
    pub fn restart(&mut self, cause: String) -> bool {
        self.config.reconnect_seconds > 0 && self.rx.is_some() && self.lose(cause).is_ok()
    }
    /// Applies a tuning change now and to every later reconnection.
    pub fn apply(&mut self, control: &crate::source::Control) -> Result<(), String> {
        if let Some(gain) = control.gain_db {
            if gain.is_some_and(|g| !(0.0..=52.5).contains(&g)) {
                return Err("USB: ゲインは 0–52.5 dB（空欄で自動）を指定してください".into());
            }
            self.config.gain_db = gain;
            self.auto_gain = auto_gain(&self.config, None);
        }
        if let Some(ppm) = control.ppm {
            if !(-488..=488).contains(&ppm) {
                return Err("USB: 周波数補正は −488–488 ppm を指定してください".into());
            }
            self.config.ppm = ppm;
        }
        if let Some(bias) = control.bias_tee {
            self.config.bias_tee = bias;
        }
        let Some(device) = self.device.as_mut() else {
            return Ok(());
        };
        if control.gain_db.is_some() {
            let db = self
                .config
                .gain_db
                .unwrap_or_else(|| gain_at(self.auto_gain.as_ref().map_or(0, |g| g.index)));
            self.gain_changed = Some(Instant::now());
            device
                .set_manual_gain_db(db as f32)
                .wait()
                .map_err(|e| format!("USB: ゲインを変更できません ({e})"))?;
        }
        if let Some(ppm) = control.ppm {
            device
                .set_correction_ppm(ppm)
                .wait()
                .map_err(|e| format!("USB: 周波数補正を変更できません ({e})"))?;
        }
        if let Some(bias) = control.bias_tee {
            device
                .set_bias_tee(bias)
                .wait()
                .map_err(|e| format!("USB: Bias-T を切り替えられません ({e})"))?;
        }
        Ok(())
    }
    /// For the status line: tuner, V4 handling, gain and recovered USB errors.
    /// While reconnecting, the state says so; how the dongle was lost goes
    /// only to the diagnostic notes (`crate::diag`), not on the screen.
    pub fn info(&self) -> String {
        let errors =
            self.transfer_errors + self.rx.as_ref().map_or(0, |rx| rx.stats().transfer_errors);
        let mut info = self.info.clone();
        if let Some(gain) = &self.auto_gain {
            info += &format!(" · ゲイン 自動 {} dB", gain_at(gain.index));
        }
        if errors > 0 {
            info += &format!(" · USB 転送エラー {errors} 回（自動回復）");
        }
        info
    }
    fn lose(&mut self, mut cause: String) -> Result<Read, String> {
        // For the diagnosis shown with the error (ui/app.js reads these).
        match self.gain_changed.take().map(|t| t.elapsed()) {
            Some(t) if t < Duration::from_secs(10) => {
                cause += &format!("［ゲイン変更の {:.1} 秒後］", t.as_secs_f64())
            }
            _ => cause += "［ゲイン変更の直後ではない］",
        }
        if let Some(rx) = self.rx.take() {
            let stats = rx.stats();
            self.transfer_errors += stats.transfer_errors;
            note(format!(
                "ドライバー: 接続が切れました: {cause}（回復した転送エラー {} 回、最後のエラー {:?}）",
                stats.transfer_errors, stats.last_transfer_error
            ));
        }
        self.device = None;
        if self.config.reconnect_seconds == 0 {
            return Err(cause);
        }
        self.lost_at = Some(Instant::now());
        self.cause = cause;
        self.failed_attempts = 0;
        self.last_failure = None;
        // A descriptor of the old connection must not be reused.
        take_offered();
        WANTED.store(true, Ordering::Relaxed);
        Ok(Read::Discontinuity)
    }
    pub fn read(&mut self, output: &mut [Complex32], stop: &AtomicBool) -> Result<Read, String> {
        if let Some(rx) = self.rx.as_mut() {
            self.scratch
                .resize(output.len(), rtlsdr_nusb::Complex32::default());
            return match rx
                .read(&mut self.scratch, Some(Duration::from_millis(100)))
                .wait()
            {
                Ok(0) if self.last_data.elapsed() >= STALL => {
                    self.lose("USB: ドングルから 5 秒間データが届きません".into())
                }
                Ok(0) => Ok(Read::Timeout),
                Ok(n) => {
                    self.last_data = Instant::now();
                    // The stream drops whole USB buffers when it falls behind;
                    // let the pipelines resynchronise instead of splicing.
                    let stats = rx.stats();
                    if stats.transfer_errors != self.noted_errors.0
                        && self.noted_errors.1.elapsed() >= Duration::from_secs(1)
                    {
                        note(format!(
                            "ドライバー: USB 転送エラー（この接続で {} 回、最後 {:?}）・受信は継続",
                            stats.transfer_errors, stats.last_transfer_error
                        ));
                        self.noted_errors = (stats.transfer_errors, Instant::now());
                    }
                    let dropped = stats.buffers_dropped;
                    if dropped != self.dropped {
                        self.dropped = dropped;
                        return Ok(Read::Discontinuity);
                    }
                    let scratch = &self.scratch[..n];
                    let before = self.auto_gain.as_ref().map(|g| g.index);
                    let step = self
                        .auto_gain
                        .as_mut()
                        .and_then(|g| g.observe_with(n, |start| clipped(&scratch[start..])));
                    if let (Some(index), Some(device)) = (step, self.device.as_mut()) {
                        let db = gain_at(index);
                        self.gain_changed = Some(Instant::now());
                        match device.set_manual_gain_db(db as f32).wait() {
                            Ok(()) if Some(index) > before => note(format!(
                                "ドライバー: 入力に余裕があるのでゲインを {db} dB に上げました"
                            )),
                            Ok(()) => note(format!(
                                "ドライバー: 入力が飽和したのでゲインを {db} dB に下げました"
                            )),
                            Err(e) => note(format!("ドライバー: ゲインを変更できません ({e})")),
                        }
                    }
                    for (out, s) in output.iter_mut().zip(scratch) {
                        *out = Complex32 {
                            real: s.re,
                            imaginary: s.im,
                        };
                    }
                    Ok(Read::Samples(n))
                }
                Err(e) => self.lose(format!(
                    "USB: ドングルとの通信が続けて失敗しました（{e}）。ケーブル・ハブ・電源を確認してください"
                )),
            };
        }
        let limit = Duration::from_secs(self.config.reconnect_seconds.into());
        if self.lost_at.is_some_and(|t| t.elapsed() >= limit) {
            WANTED.store(false, Ordering::Relaxed);
            let waited = match limit.as_secs() {
                s if s >= 120 => format!("{} 分", s / 60),
                s => format!("{s} 秒"),
            };
            note(format!(
                "ドライバー: {waited}待ってもドングルが戻りませんでした"
            ));
            return Err(format!(
                "{}（{waited}間待ちましたが、ドングルが戻りませんでした。挿し直してから受信を開始してください）{}",
                self.cause,
                match &self.last_failure {
                    Some(failure) => format!(
                        "［再接続 {} 回失敗: {failure}］",
                        self.failed_attempts
                    ),
                    None => "［再接続できる機器なし］".into(),
                }
            ));
        }
        if stop.load(Ordering::Relaxed) {
            return Ok(Read::Timeout);
        }
        let Some(fd) = take_offered() else {
            std::thread::sleep(RETRY_EVERY);
            return Ok(Read::Timeout);
        };
        // Not asked for again while this one is being initialised (the Java
        // side would open it again every second meanwhile).
        WANTED.store(false, Ordering::Relaxed);
        settle(stop);
        // A new connection keeps the gain the automatic gain stepped down to.
        let index = self.auto_gain.as_ref().map(|g| g.index);
        // Reopen it plainly first. If that fails, reset the dongle as a replug
        // would: it may have stopped answering while still attached, or the
        // lost connection may hold its claim. A reset the dongle does not
        // survive takes it off the bus, and a phone may refuse the reset, so
        // it is neither the first resort nor the only one: attempts alternate.
        match open_device(&self.config, fd, index, self.failed_attempts % 2 == 1) {
            Ok((device, rx)) => {
                WANTED.store(false, Ordering::Relaxed);
                self.info = describe(&device);
                self.device = Some(device);
                self.rx = Some(rx);
                self.dropped = 0;
                self.last_data = Instant::now();
                self.lost_at = None;
                self.failed_attempts = 0;
                self.last_failure = None;
                self.reconnects += 1;
                self.noted_errors = (0, Instant::now());
                // Same gain, but wait for the new stream before measuring.
                self.auto_gain = auto_gain(&self.config, index);
                note("ドライバー: 再接続しました");
            }
            Err(e) => {
                note(format!("ドライバー: 再接続に失敗しました: {e}"));
                self.failed_attempts += 1;
                self.last_failure = Some(e);
                WANTED.store(true, Ordering::Relaxed);
            }
        }
        Ok(Read::Timeout)
    }
}
impl Drop for Usb {
    fn drop(&mut self) {
        WANTED.store(false, Ordering::Relaxed);
        // A descriptor offered meanwhile must not be taken by the next
        // session: its dongle may have left USB by then.
        take_offered();
        note("ドライバー: ドングルを閉じます");
        if let Some(rx) = self.rx.take() {
            let _ = rx.close().wait();
        }
        if let Some(mut device) = self.device.take() {
            let _ = device.shutdown().wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_gain_starts_at_the_top_and_counts_full_scale_components() {
        let manual = config();
        assert!(auto_gain(&manual, None).is_none());
        let automatic = Config {
            gain_db: None,
            ..config()
        };
        let gain = auto_gain(&automatic, None).unwrap();
        assert_eq!(gain_at(gain.index), 49.6);
        // A reconnection resumes no higher than where it had stepped down to.
        assert_eq!(
            gain_at(auto_gain(&automatic, Some(25)).unwrap().index),
            43.9
        );
        let c = |re, im| rtlsdr_nusb::Complex32 { re, im };
        let edge = (0.0 - 127.5) / 127.5;
        assert_eq!(edge, -1.0);
        assert_eq!(
            clipped(&[c(edge, 0.2), c(1.0, 1.0), c(0.99, -0.99)]),
            (3, 255)
        );
        assert_eq!(clipped(&[c(0.1, -0.5), c(0.25, 0.0)]), (0, 128));
        // Clipping after the settling time steps the gain down.
        let mut gain = auto_gain(&automatic, None).unwrap();
        let settle = gain.settle as usize;
        let full = vec![c(1.0, -1.0); settle + 12_000];
        assert_eq!(
            gain.observe_with(full.len(), |start| clipped(&full[start..])),
            Some(25)
        );
    }

    fn config() -> Config {
        Config {
            sample_rate: 240_000,
            center_hz: 352_603_125,
            gain_db: Some(20.0),
            ppm: 0,
            reconnect_seconds: 60,
            bias_tee: false,
            gain_optimize: false,
            gain_start_db: None,
        }
    }

    #[test]
    fn settings_follow_the_rtl2832u_limits() {
        assert!(config().validate().is_ok());
        for rate in [225_000, 300_001, 900_000, 3_200_001] {
            assert!(Config {
                sample_rate: rate,
                ..config()
            }
            .validate()
            .is_err());
        }
        for gain in [-0.1, 52.6, f64::NAN] {
            assert!(Config {
                gain_db: Some(gain),
                ..config()
            }
            .validate()
            .is_err());
        }
        assert!(Config {
            gain_db: None,
            ..config()
        }
        .validate()
        .is_ok());
        assert!(Config {
            ppm: 489,
            ..config()
        }
        .validate()
        .is_err());
    }

    /// The offered descriptor and the wish for one are process-wide.
    static GLOBALS: Mutex<()> = Mutex::new(());
    fn globals() -> std::sync::MutexGuard<'static, ()> {
        GLOBALS.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn open_waits_for_a_device_and_can_be_cancelled() {
        let _globals = globals();
        let stop = AtomicBool::new(true);
        let error = Usb::open(&config(), &stop).err().unwrap();
        assert!(error.contains("中止"), "{error}");
        assert!(!wants_device());
    }

    #[test]
    fn open_waits_for_another_descriptor_after_a_failed_initialisation() {
        let _globals = globals();
        use std::os::fd::AsRawFd;
        // Not a USB device: initialising from it fails as a stale one would.
        let file = std::fs::File::open("/dev/null").unwrap();
        offer_fd(file.as_raw_fd(), Identity::BlogV4);
        let stop = AtomicBool::new(false);
        let watcher = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                // After the failure the session asks for the dongle again.
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(2) {
                    if OFFERED.lock().unwrap().is_none() && wants_device() {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                false
            });
            let error = Usb::open_within(&config(), &stop, Duration::from_millis(1500))
                .err()
                .unwrap();
            (waiting.join().unwrap(), error)
        });
        let (asked_again, error) = watcher;
        assert!(asked_again, "the session did not ask for the dongle again");
        assert!(
            error.starts_with("USB: ドングルを初期化できません"),
            "{error}"
        );
        assert!(error.contains("1 回試しましたが"), "{error}");
        assert!(!wants_device());
    }

    #[test]
    fn an_untaken_descriptor_is_closed_after_its_time_and_a_newer_one_is_kept() {
        let _globals = globals();
        let file = std::fs::File::open("/dev/null").unwrap();
        use std::os::fd::AsRawFd;
        offer_fd(file.as_raw_fd(), Identity::BlogV4);
        let first = OFFERED.lock().unwrap().as_ref().unwrap().2;
        // An expiry for an older offer leaves the current one alone.
        expire_offer(first - 1, Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(50));
        assert!(OFFERED.lock().unwrap().is_some());
        expire_offer(first, Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(50));
        assert!(OFFERED.lock().unwrap().is_none());
    }

    #[test]
    fn a_descriptor_offered_as_the_start_is_cancelled_is_not_kept() {
        let _globals = globals();
        let file = std::fs::File::open("/dev/null").unwrap();
        use std::os::fd::AsRawFd;
        let stop = AtomicBool::new(true);
        // Offered while the session that asked for it is being stopped.
        offer_fd(file.as_raw_fd(), Identity::BlogV4);
        let error = Usb::open_within(&config(), &stop, Duration::from_secs(1))
            .err()
            .unwrap();
        assert!(error.contains("中止"), "{error}");
        assert!(take_offered().is_none());
    }

    #[test]
    fn a_descriptor_left_over_from_a_session_is_not_kept() {
        let _globals = globals();
        let file = std::fs::File::open("/dev/null").unwrap();
        use std::os::fd::AsRawFd;
        let usb = Usb::connected_for_test(&config());
        // The Java side answers late, after reception stopped.
        offer_fd(file.as_raw_fd(), Identity::BlogV4);
        drop(usb);
        assert!(take_offered().is_none());
    }

    #[test]
    fn offered_descriptors_are_duplicated_and_taken_once() {
        let _globals = globals();
        let file = std::fs::File::open("/dev/null").unwrap();
        use std::os::fd::AsRawFd;
        offer_fd(file.as_raw_fd(), Identity::BlogV4);
        drop(file);
        // The duplicate stays valid after the caller closed its own.
        let (fd, identity) = take_offered().unwrap();
        assert_eq!(identity, Identity::BlogV4);
        assert!(fd.try_clone().is_ok());
        assert!(take_offered().is_none());
        offer_fd(-1, Identity::Unknown);
        assert!(take_offered().is_none());
    }
}
