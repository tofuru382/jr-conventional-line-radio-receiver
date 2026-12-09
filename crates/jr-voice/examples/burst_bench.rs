//! Burst-loss benchmark (development tool), the companion of plc_bench for
//! runs of undecodable frames longer than the audible concealment, as deep
//! fades produce. It compares restarting the decoder after
//! [`plc::frames`] losses with riding through longer runs silently
//! ([`plc::bridge`]), which keeps the speech state warm for the frames
//! after the gap. Payload sequences stand in for speech as in plc_bench.
//!
//! Reported against decoding every frame, over the 7 frames after each burst
//! (the decoder's lookahead): segmental SNR (dB, higher is better) and
//! log-spectral distance (dB, lower is better).
//!
//!   cargo run --release -p jr_conventional_voice --example burst_bench
use jr_conventional_voice::{plc, receiver::Voice};
use std::collections::HashMap;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }
}

fn payloads(n: usize, flip: f64, rng: &mut Rng) -> Vec<[u8; 20]> {
    let mut current = [0u8; 20];
    for b in &mut current {
        *b = rng.next() as u8;
    }
    (0..n)
        .map(|_| {
            for bit in 0..158 {
                if rng.chance(flip) {
                    current[bit / 8] ^= 1 << (bit % 8);
                }
            }
            current[19] &= 0x3f;
            current
        })
        .collect()
}

fn decode(events: &[(u32, Option<[u8; 20]>)]) -> HashMap<u32, [i16; 320]> {
    let mut voice = Voice::default();
    let mut out = HashMap::new();
    for &(index, payload) in events {
        voice.push(index, payload).unwrap();
        while let Some(frame) = voice.read() {
            out.insert(frame.index, frame.pcm);
        }
    }
    voice.flush().unwrap();
    while let Some(frame) = voice.read() {
        out.insert(frame.index, frame.pcm);
    }
    out
}

fn log_spectrum(pcm: &[i16; 320]) -> Vec<f64> {
    (1..=80)
        .map(|k| {
            let (mut re, mut im) = (0.0, 0.0);
            for (n, &x) in pcm.iter().enumerate() {
                let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / 319.0).cos();
                let phase = 2.0 * std::f64::consts::PI * (2 * k) as f64 * n as f64 / 320.0;
                re += w * x as f64 * phase.cos();
                im -= w * x as f64 * phase.sin();
            }
            20.0 * (re.hypot(im) + 100.0).log10()
        })
        .collect()
}

fn lsd(a: &[i16; 320], b: &[i16; 320]) -> f64 {
    let (x, y) = (log_spectrum(a), log_spectrum(b));
    (x.iter().zip(&y).map(|(p, q)| (p - q).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

fn snr(reference: &[i16; 320], test: &[i16; 320]) -> Option<f64> {
    let signal: f64 = reference.iter().map(|&x| (x as f64).powi(2)).sum();
    if signal < 320.0 * 100.0 {
        return None;
    }
    let noise: f64 = reference
        .iter()
        .zip(test)
        .map(|(&r, &t)| (r as f64 - t as f64).powi(2))
        .sum();
    Some((10.0 * (signal / noise.max(1e-9)).log10()).clamp(-10.0, 40.0))
}

fn main() {
    let silence = [0i16; 320];
    let seeds = 4u64;
    let n = 400;
    let bridges = [3, 6, 12, 16];
    println!("| sequence | burst | bridge | after: segSNR dB | after: LSD dB |");
    println!("|---|---:|---:|---:|---:|");
    for (name, flip) in [
        ("smooth (2 % bits change)", 0.02),
        ("varied (10 % bits change)", 0.10),
    ] {
        for burst in [4usize, 6, 9, 14] {
            // bridge -> (SNR sum, n, LSD sum, n)
            let mut sums: HashMap<u32, (f64, usize, f64, usize)> = HashMap::new();
            for seed in 1..=seeds {
                let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x1234_5678_9abc_def1));
                let sent = payloads(n, flip, &mut rng);
                let all: Vec<_> = sent
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (i as u32, Some(*p)))
                    .collect();
                let reference = decode(&all);
                // One burst every 40 frames, at a random place in each block.
                let mut dropped = vec![false; n];
                let mut after = vec![false; n];
                for block in (8..n - 40).step_by(40) {
                    let start = block + (rng.next() % (40 - burst as u64 - 8)) as usize;
                    dropped[start..start + burst].fill(true);
                    after[start + burst..start + burst + 7].fill(true);
                }
                let events: Vec<_> = all
                    .iter()
                    .map(|&(i, p)| (i, if dropped[i as usize] { None } else { p }))
                    .collect();
                for &bridge in &bridges {
                    plc::set_bridge(bridge);
                    let test = decode(&events);
                    let entry = sums.entry(bridge).or_default();
                    for i in (0..n).filter(|&i| after[i]) {
                        let Some(r) = reference.get(&(i as u32)) else {
                            continue;
                        };
                        let t = test.get(&(i as u32)).unwrap_or(&silence);
                        entry.2 += lsd(r, t);
                        entry.3 += 1;
                        if let Some(v) = snr(r, t) {
                            entry.0 += v;
                            entry.1 += 1;
                        }
                    }
                }
            }
            for &bridge in &bridges {
                let e = sums[&bridge];
                println!(
                    "| {name} | {burst} | {bridge} | {:.2} | {:.2} |",
                    e.0 / e.1.max(1) as f64,
                    e.2 / e.3.max(1) as f64
                );
            }
        }
    }
}
