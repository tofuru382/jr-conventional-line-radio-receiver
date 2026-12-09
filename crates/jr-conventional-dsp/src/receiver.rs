//! Safe, owned interface for the standalone receiver.
use super::{Complex32, Demodulator, Snapshot};

pub struct Dsp(Demodulator);
impl Dsp {
    pub fn new(rate: f64, offset: f64) -> Result<Self, String> {
        if !rate.is_finite() || !(9600.0..=20_000_000.0).contains(&rate) {
            return Err("IQ sample rate must be 9,600–20,000,000 Hz".into());
        }
        if !offset.is_finite() || offset.abs() + 4200.0 >= rate / 2.0 {
            return Err("Channel lies outside the IQ sample bandwidth".into());
        }
        Ok(Self(Demodulator::new(rate, offset, 0)))
    }
    pub fn process(&mut self, iq: &[Complex32], bits: &mut Vec<u8>) -> Result<Snapshot, String> {
        if iq
            .iter()
            .any(|s| !s.real.is_finite() || !s.imaginary.is_finite())
        {
            return Err("IQ contains non-finite samples".into());
        }
        bits.resize(iq.len() * 2 + 4, 0);
        let count = self.0.process(iq, bits);
        bits.truncate(count);
        Ok(self.0.snapshot())
    }
    /// As [`Self::process`], plus two bit reliabilities per dibit (MSB first,
    /// 0 = erased or contradicted, 255 = strongest) in `soft`.
    pub fn process_soft(
        &mut self,
        iq: &[Complex32],
        bits: &mut Vec<u8>,
        soft: &mut Vec<[u8; 2]>,
    ) -> Result<Snapshot, String> {
        if iq
            .iter()
            .any(|s| !s.real.is_finite() || !s.imaginary.is_finite())
        {
            return Err("IQ contains non-finite samples".into());
        }
        bits.resize(iq.len() * 2 + 4, 0);
        soft.resize(iq.len() * 2 + 4, [0, 0]);
        let count = self.0.process_soft(iq, bits, Some(soft));
        bits.truncate(count);
        soft.truncate(count);
        Ok(self.0.snapshot())
    }
    /// JR-CLRR: moves the channel to `offset` Hz from the IQ centre while it
    /// keeps receiving (for automatic frequency correction in small steps).
    pub fn retune(&mut self, rate: f64, offset: f64) -> Result<(), String> {
        if !offset.is_finite() || offset.abs() + 4200.0 >= rate / 2.0 {
            return Err("Channel lies outside the IQ sample bandwidth".into());
        }
        self.0.retune(rate, offset);
        Ok(())
    }
    /// Also run the alternate detector (drift RLS tracking for fast
    /// time-varying simulcast channels) for [`Self::process_dual`].
    pub fn enable_alternate(&mut self) {
        self.0.enable_alternate();
    }
    /// Pause or resume the alternate detector (see
    /// [`crate::tuning::Alternate::Gated`]); a no-op unless it is enabled.
    pub fn set_alternate_active(&mut self, active: bool) {
        self.0.set_alternate_active(active);
    }
    pub fn alternate_running(&self) -> bool {
        self.0.alternate_running()
    }
    /// Primary (LMS) and alternate (drift RLS) decision streams with
    /// reliabilities, aligned index for index.
    pub fn process_dual(
        &mut self,
        iq: &[Complex32],
        bits: &mut [Vec<u8>; 2],
        soft: &mut [Vec<[u8; 2]>; 2],
    ) -> Result<Snapshot, String> {
        if iq
            .iter()
            .any(|s| !s.real.is_finite() || !s.imaginary.is_finite())
        {
            return Err("IQ contains non-finite samples".into());
        }
        Ok(self.process_dual_finite(iq, bits, soft))
    }
    /// [`Self::process_dual`] for IQ the caller has already checked to be
    /// finite (the receiver session checks each block once for all channels).
    pub fn process_dual_finite(
        &mut self,
        iq: &[Complex32],
        bits: &mut [Vec<u8>; 2],
        soft: &mut [Vec<[u8; 2]>; 2],
    ) -> Snapshot {
        for b in bits.iter_mut() {
            b.resize(iq.len() * 2 + 4, 0);
        }
        for q in soft.iter_mut() {
            q.resize(iq.len() * 2 + 4, [0, 0]);
        }
        let [b0, b1] = bits;
        let [q0, q1] = soft;
        let count = self.0.process_dual(iq, [b0, b1], [q0, q1]);
        for b in bits.iter_mut() {
            b.truncate(count);
        }
        for q in soft.iter_mut() {
            q.truncate(count);
        }
        self.0.snapshot()
    }
    /// [`Self::process_dual_finite`] in two stages, so that a quiet channel
    /// pays for the first only: mixing and channel filtering of `iq` (input
    /// the caller checked to be finite). Returns the filtered samples added;
    /// [`Self::take_channel_power_db`] then tells their power.
    pub fn filter_finite(&mut self, iq: &[Complex32]) -> usize {
        self.0.filter(iq)
    }
    /// The second stage: demodulates everything filtered so far.
    pub fn demodulate_dual(
        &mut self,
        bits: &mut [Vec<u8>; 2],
        soft: &mut [Vec<[u8; 2]>; 2],
    ) -> Snapshot {
        let capacity = self.0.pending().len() + 4;
        for b in bits.iter_mut() {
            b.resize(capacity, 0);
        }
        for q in soft.iter_mut() {
            q.resize(capacity, [0, 0]);
        }
        let [b0, b1] = bits;
        let [q0, q1] = soft;
        let count = self.0.demodulate_dual([b0, b1], [q0, q1]);
        for b in bits.iter_mut() {
            b.truncate(count);
        }
        for q in soft.iter_mut() {
            q.truncate(count);
        }
        self.0.snapshot()
    }
    /// The filtered samples the second stage has not taken yet, oldest
    /// first (four per symbol).
    pub fn pending(&self) -> &[Complex32] {
        self.0.pending()
    }
    /// Carrier and symbol counters as the last demodulation left them.
    pub fn snapshot(&self) -> Snapshot {
        self.0.snapshot()
    }
    /// Instead of the second stage: drops what was filtered except the last
    /// `keep` samples and returns the symbol periods dropped.
    pub fn skip(&mut self, keep: usize) -> u64 {
        self.0.skip(keep)
    }
    /// Channel-filtered signal power since the last call (dB re full scale).
    pub fn take_channel_power_db(&mut self) -> Option<f64> {
        self.0.take_channel_power_db()
    }
    /// Differential constellation and EVM after receive filtering, timing,
    /// carrier and survivor-channel correction; preserves received scatter.
    pub fn signal(&self) -> (Vec<[f32; 2]>, f64) {
        let mut symbols = [Complex32::default(); 256];
        let (count, evm) = self.0.read_signal(&mut symbols);
        (
            symbols[..count]
                .iter()
                .map(|s| [s.real, s.imaginary])
                .collect(),
            evm,
        )
    }
}
