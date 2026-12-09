use receiver_core::{
    data::Format,
    frame::{combine, Detector, Frame, Merger, Synchronizer},
    pipeline::{presets, validate_channels},
};

#[test]
fn synchronization_requires_three_envelopes_and_drops_after_three_failures() {
    let mut envelope = [0u8; 48];
    for (i, m) in [0x3d22u16, 0xe867, 0xe867].iter().enumerate() {
        envelope[16 * i..16 * i + 2].copy_from_slice(&m.to_be_bytes());
    }
    let mut s = Synchronizer::default();
    assert!(s.packed(&envelope).is_empty());
    assert!(s.packed(&envelope).is_empty());
    assert_eq!(s.packed(&envelope).len(), 3);
    assert!(s.locked);
    // A frame whose markers are out of place waits one byte (four symbols)
    // to check for a one-symbol clock slip before it is emitted.
    assert!(s.packed(&[0; 48]).is_empty());
    for _ in 0..2 {
        assert_eq!(s.packed(&[0; 48]).len(), 1);
    }
    assert_eq!(s.packed(&[0]).len(), 1);
    assert!(!s.locked);
}

#[test]
fn a_one_symbol_slip_keeps_lock_and_later_frames() {
    let mut envelope = [0u8; 48];
    for (i, m) in [0x3d22u16, 0xe867, 0xe867].iter().enumerate() {
        envelope[16 * i..16 * i + 2].copy_from_slice(&m.to_be_bytes());
    }
    for (i, byte) in envelope.iter_mut().enumerate() {
        if i % 16 >= 2 {
            *byte = (i as u8).wrapping_mul(73) ^ 0x96;
        }
    }
    let dibits = |bytes: &[u8]| -> Vec<u8> {
        bytes
            .iter()
            .flat_map(|b| [6, 4, 2, 0].map(|s| (b >> s) & 3))
            .collect()
    };
    for slip in [Slip::Inserted, Slip::Dropped] {
        let mut stream = Vec::new();
        for _ in 0..4 {
            stream.extend(dibits(&envelope));
        }
        // A slip in the middle of the fifth frame's second segment.
        let mut fifth = dibits(&envelope);
        match slip {
            Slip::Inserted => fifth.insert(100, 1),
            Slip::Dropped => {
                fifth.remove(100);
            }
        }
        stream.extend(fifth);
        for _ in 0..4 {
            stream.extend(dibits(&envelope));
        }
        let mut s = Synchronizer::default();
        let mut frames = Vec::new();
        for d in stream {
            s.push(d, &mut frames);
        }
        assert!(s.locked, "{slip:?}");
        assert_eq!(s.slips, 1, "{slip:?}");
        // Every frame after the slipped one (frames 5..9) is intact and stays
        // on the 384-bit grid; the slipped frame keeps its third segment.
        let after: Vec<_> = frames.iter().filter(|f| f.bit_offset >= 5 * 384).collect();
        assert_eq!(after.len(), 4, "{slip:?}");
        let slipped = frames.iter().find(|f| f.bit_offset == 4 * 384).unwrap();
        assert!(slipped.sync_matched, "{slip:?}");
        assert_eq!(slipped.received[32..], envelope[32..], "{slip:?}");
        for f in after {
            assert_eq!(f.received, envelope, "{slip:?}");
            assert_eq!(f.bit_offset % 384, 0, "{slip:?}");
        }
    }
}
#[derive(Debug, Clone, Copy)]
enum Slip {
    Inserted,
    Dropped,
}
#[test]
fn chart_has_22_channels_and_checks_actual_capture_bandwidth() {
    let c = presets("east");
    assert_eq!(c.len(), 22);
    assert_eq!(c[0].frequency_hz, 352537500.0);
    assert_eq!(c[21].frequency_hz, 352668750.0);
    assert!(validate_channels(&c, 240000.0, 352603125.0).is_ok());
    assert!(validate_channels(&c, 96000.0, 352603125.0).is_err());
    assert_eq!(presets("west")[1].format, Format::Common);
    assert!(presets("central")
        .iter()
        .all(|c| c.format == Format::Slotted));
}

fn frame(offset: u64, tag: u8) -> Frame {
    Frame {
        bit_offset: offset,
        sync_matched: true,
        marker_errors: 0,
        received: [tag; 48],
        confidence: Vec::new(),
    }
}

#[test]
fn merger_prefers_the_primary_frame_and_falls_back_to_the_alternate() {
    let mut m = Merger::default();
    // Position 0: both decode -> primary. Position 384: only the alternate
    // decodes -> alternate, on the primary grid although it started 2 bits late.
    m.push(0, frame(0, 1));
    m.push(1, frame(0, 2));
    m.push(0, frame(384, 0));
    m.push(1, frame(386, 2));
    let out = m.release([Some(1000), Some(1000)], false, |f| f.received[0] != 0);
    let picked: Vec<_> = out
        .iter()
        .map(|(f, detector, _)| (f.bit_offset, f.received[0], *detector))
        .collect();
    assert_eq!(
        picked,
        vec![(0, 1, Detector::Primary), (384, 2, Detector::Alternate)]
    );
}

#[test]
fn merger_waits_for_a_stream_that_may_still_deliver_a_position() {
    let mut m = Merger::default();
    m.push(0, frame(768, 0));
    // The alternate synchronizer has not consumed past 768 yet.
    assert!(m
        .release([Some(1152), Some(700)], false, |_| true)
        .is_empty());
    m.push(1, frame(860, 5));
    let out = m.release([Some(1152), Some(1244)], false, |f| f.received[0] == 5);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0.received[0], 5);
    assert_eq!(out[0].1, Detector::Alternate);
    // Frames older than the last released position are dropped.
    m.push(0, frame(400, 9));
    assert!(m.release([None, None], true, |_| true).is_empty());
}

#[test]
fn combined_frames_take_each_bit_from_the_more_reliable_detector() {
    let mut primary = frame(0, 0b1010_0000);
    primary.confidence = vec![10; 384];
    let mut alternate = frame(0, 0b0110_0000);
    alternate.confidence = vec![10; 384];
    // Bit 0 disagrees: the alternate is surer. Bit 1 disagrees: the primary.
    alternate.confidence[0] = 50;
    primary.confidence[1] = 40;
    // Bits 2 and 3 agree (both 1 then 0): their reliabilities add, and the
    // sum saturates.
    alternate.confidence[2] = 30;
    primary.confidence[3] = 250;
    let c = combine(&primary, &alternate).unwrap();
    assert_eq!(c.received[0] >> 4, 0b0010);
    assert_eq!(&c.confidence[..4], &[40, 30, 40, 255]);
    // Different alignments or no soft decisions: nothing to combine.
    assert!(combine(&primary, &frame(2, 0)).is_none());
    assert!(combine(&frame(0, 0), &frame(0, 0)).is_none());
}

#[test]
fn merger_tries_the_combination_only_when_neither_detector_decodes() {
    let mut m = Merger::default();
    let mut p = frame(0, 0x0f);
    p.confidence = vec![9; 384];
    let mut a = frame(0, 0xf0);
    a.confidence = vec![9; 384];
    a.confidence[0] = 200;
    m.push(0, p);
    m.push(1, a);
    // Only a frame whose first byte differs from both inputs "decodes".
    let out = m.release([None, None], true, |f| {
        f.received[0] != 0x0f && f.received[0] != 0xf0
    });
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].1, Detector::Combined);
    assert_eq!(out[0].0.received[0], 0x8f);
}
