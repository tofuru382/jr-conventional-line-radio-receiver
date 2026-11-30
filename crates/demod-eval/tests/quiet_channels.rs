//! A channel with nothing on it stops running its detectors, and a call that
//! starts on it later is still received from its first frames.
use jr_conventional_dsp::Complex32;
use jr_demod_eval::{envelope_dibits, modulate, Rng};
use receiver_core::{
    data::Format,
    pipeline::{ChannelConfig, Pipeline},
    synthesis, tuning,
};

const RATE: f64 = 48_000.0;
const FRAMES: usize = 60;

/// Voice frames decoded, and whether the channel was ever quiet.
fn receive(iq: &[Complex32]) -> (u64, bool) {
    let config = ChannelConfig {
        id: "c".into(),
        label: "c".into(),
        frequency_hz: 352_600_000.0,
        format: Format::Slotted,
    };
    let mut pipe = Pipeline::new(config, RATE, 352_600_000.0).unwrap();
    let mut quiet = false;
    for block in iq.chunks((RATE * 0.04) as usize) {
        pipe.process(block).unwrap();
        quiet |= pipe.status.quiet;
    }
    pipe.flush().unwrap();
    (pipe.status.voice_frames, quiet)
}

#[test]
fn a_call_on_a_quiet_channel_is_received_from_its_start() {
    let sps = (RATE / 4800.0) as usize;
    let mut rng = Rng::new(7);
    // Six seconds of noise, a call, four more seconds of noise, a second call.
    let mut dibits = vec![0u8; 0];
    let mut silent = Vec::new();
    for (gap, calls) in [(6.0, 0), (4.0, 1)] {
        silent.push((dibits.len(), (gap * 4800.0) as usize));
        dibits.extend(std::iter::repeat_n(0, (gap * 4800.0) as usize));
        for i in 0..FRAMES {
            let mut payload = [0u8; 20];
            for b in &mut payload {
                *b = rng.next_u64() as u8;
            }
            payload[19] &= 0x3f;
            dibits.extend(envelope_dibits(&synthesis::voice(
                &payload,
                (i + calls) % 2 == 1,
            )));
        }
    }
    dibits.extend(std::iter::repeat_n(0, 384));
    let mut iq = modulate(&dibits, sps);
    for &(start, symbols) in &silent {
        for s in &mut iq[start * sps..(start + symbols) * sps] {
            *s = Complex32::default();
        }
    }
    // Es/N0 of 15 dB.
    let noise = (sps as f64 / 10f64.powf(1.5)).sqrt();
    for s in &mut iq {
        let (a, b) = rng.complex_gaussian();
        s.real = (s.real as f64 + noise * a) as f32;
        s.imaginary = (s.imaginary as f64 + noise * b) as f32;
    }
    tuning::set(tuning::ALL & !tuning::QUIET_CHANNELS);
    let (always, never_quiet) = receive(&iq);
    tuning::set(tuning::ALL);
    let (gated, went_quiet) = receive(&iq);
    eprintln!("voice frames: detectors always on {always}, quiet channels {gated}");
    assert!(!never_quiet);
    assert!(went_quiet);
    assert!(always as usize >= 2 * FRAMES - 4, "{always}");
    assert!(
        gated + 1 >= always,
        "quiet channels {gated}, always on {always}"
    );
}
