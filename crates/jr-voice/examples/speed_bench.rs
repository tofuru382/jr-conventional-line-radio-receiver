//! Decoding speed benchmark (development tool): time per 40 ms frame for a
//! payload sequence standing in for speech (each frame flips about 5 % of the
//! previous one's bits, as in plc_bench). `N` sets the frame count and `OUT`
//! a file for the raw PCM (little-endian i16), to compare two builds' output.
//!
//!   cargo run --release -p jr_conventional_voice --example speed_bench
use jr_conventional_voice::receiver::Voice;
use std::time::Instant;

fn main() {
    let n: u32 = std::env::var("N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut current = [0u8; 20];
    let payloads: Vec<[u8; 20]> = (0..n)
        .map(|_| {
            for bit in 0..158 {
                if next() % 20 == 0 {
                    current[bit / 8] ^= 1 << (bit % 8);
                }
            }
            current[19] &= 0x3f;
            current
        })
        .collect();
    let started = Instant::now();
    let mut voice = Voice::default();
    let mut pcm: Vec<i16> = Vec::new();
    let mut frames = 0u64;
    for (index, payload) in payloads.iter().enumerate() {
        voice.push(index as u32, Some(*payload)).unwrap();
        while let Some(frame) = voice.read() {
            frames += 1;
            pcm.extend_from_slice(&frame.pcm);
        }
    }
    voice.flush().unwrap();
    while let Some(frame) = voice.read() {
        frames += 1;
        pcm.extend_from_slice(&frame.pcm);
    }
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "{frames} frames: {:.0} µs per frame, {:.1} % of real time",
        elapsed * 1e6 / frames as f64,
        elapsed / (frames as f64 * 0.04) * 100.0
    );
    if let Ok(path) = std::env::var("OUT") {
        let bytes: Vec<u8> = pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(path, bytes).unwrap();
    }
}
