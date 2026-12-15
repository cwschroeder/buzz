use buzz_audio_client::{
    encoder::{AudioEncoder, FRAME_SAMPLES},
    jitter::PeerJitterBuffer,
    wire::{parse_relay_frame, FrameHeader, V2_HEADER_LEN},
};

#[test]
fn encoded_media_plays_through_the_shared_receiver() {
    let mut encoder = AudioEncoder::new().unwrap();
    let mut receiver = PeerJitterBuffer::new(7).unwrap();
    let samples: Vec<f32> = (0..FRAME_SAMPLES)
        .map(|n| (n as f32 * 0.1).sin() * 0.1)
        .collect();
    for seq in 0..8 {
        let payload = encoder.encode(&samples).unwrap();
        let frame = [vec![7], payload].concat();
        let (peer, header, opus) = parse_relay_frame(&frame).unwrap();
        assert_eq!(peer, 7);
        assert_eq!(header.seq, seq);
        assert_eq!(header.ts_48k, u32::from(seq) * 960);
        receiver
            .insert_packet(header.seq, header.ts_48k, opus)
            .unwrap();
    }
    let mut energy = 0.0_f32;
    for _ in 0..20 {
        let (pcm, _) = receiver.get_audio().unwrap();
        assert_eq!(pcm.len(), 480);
        assert!(pcm.iter().all(|s| s.is_finite()));
        energy += pcm.iter().map(|s| s * s).sum::<f32>();
    }
    assert!(
        energy > 0.01,
        "voice must survive actual Opus and jitter decoding"
    );
}

#[test]
fn invalid_input_does_not_advance_clock_and_short_frames_are_padded() {
    let mut encoder = AudioEncoder::new().unwrap();
    for samples in [vec![], vec![0.; 961], vec![f32::NAN], vec![f32::INFINITY]] {
        assert!(encoder.encode(&samples).is_err());
    }
    let encoded = encoder.encode(&[0.1; 120]).unwrap();
    let (header, _) = FrameHeader::parse(&encoded).unwrap();
    assert_eq!(header.seq, 0);
    assert_eq!(header.ts_48k, 0);
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Mono).unwrap();
    let mut pcm = [0.0; 5760];
    assert_eq!(
        decoder
            .decode_float(&encoded[V2_HEADER_LEN..], &mut pcm, false)
            .unwrap(),
        960
    );
}

#[test]
fn one_packet_stays_non_empty_until_its_decoded_tail_plays_out() {
    // Regression: `is_empty` used to report "empty" once no packet was queued
    // at the playout timestamp, even though NetEq still held 10 ms of already
    // decoded speech in its sync buffer. The idle-peer gate then stopped
    // appending frames and cut the tail of every packet.
    let mut encoder = AudioEncoder::new().unwrap();
    let mut receiver = PeerJitterBuffer::new(5).unwrap();
    let samples: Vec<f32> = (0..FRAME_SAMPLES)
        .map(|n| {
            let t = n as f32 / 48_000.0;
            (2.0 * std::f32::consts::PI * 500.0 * t).sin() * 0.3
        })
        .collect();
    let encoded = encoder.encode(&samples).unwrap();
    let (header, opus) = FrameHeader::parse(&encoded).unwrap();
    receiver
        .insert_packet(header.seq, header.ts_48k, opus)
        .unwrap();

    let (first, _) = receiver.get_audio().unwrap();
    assert_eq!(first.len(), 480);
    assert!(
        !receiver.is_empty(),
        "one 20 ms packet leaves 10 ms of decoded audio to drain"
    );
    let (second, vad) = receiver.get_audio().unwrap();
    assert_eq!(second.len(), 480);
    assert!(vad, "the drained tail is decoded speech");
    let peak = second.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
    assert!(
        peak > 0.25,
        "the decoded tail must still carry the tone, peak {peak}"
    );
}

#[test]
fn receiver_settles_to_empty_after_draining_a_burst() {
    // A peer that sends a burst and then goes quiet must become idle again once
    // its audio (and NetEq's loss-concealment tail) has played out, otherwise
    // the idle-peer gate would keep a silent peer's player alive forever.
    let mut encoder = AudioEncoder::new().unwrap();
    let mut receiver = PeerJitterBuffer::new(9).unwrap();
    let samples: Vec<f32> = (0..FRAME_SAMPLES)
        .map(|n| {
            let t = n as f32 / 48_000.0;
            (2.0 * std::f32::consts::PI * 500.0 * t).sin() * 0.3
        })
        .collect();
    for seq in 0..8u16 {
        let payload = encoder.encode(&samples).unwrap();
        let frame = [vec![9], payload].concat();
        let (peer, header, opus) = parse_relay_frame(&frame).unwrap();
        assert_eq!(peer, 9);
        receiver
            .insert_packet(header.seq, header.ts_48k, opus)
            .unwrap();
        assert_eq!(header.seq, seq);
    }
    assert!(!receiver.is_empty(), "buffered burst must not look idle");

    let mut ticks = 0;
    while !receiver.is_empty() {
        let (pcm, _) = receiver.get_audio().unwrap();
        assert_eq!(pcm.len(), 480);
        ticks += 1;
        assert!(
            ticks <= 500,
            "receiver never settled; it stayed busy past 5 s of playout"
        );
    }
    assert!(ticks >= 16, "an 8-packet burst needs at least 160 ms");
    assert!(
        ticks <= 30,
        "8 packets plus concealment must settle within 300 ms, took {ticks} ticks"
    );
}

#[test]
fn wrapping_sequence_drains_and_settles() {
    // The wire sequence is 16-bit and wraps; NetEq must keep draining decoded
    // audio across the wrap instead of declaring the peer idle.
    let mut encoder = AudioEncoder::new().unwrap();
    let mut receiver = PeerJitterBuffer::new(2).unwrap();
    let samples: Vec<f32> = (0..FRAME_SAMPLES)
        .map(|n| {
            let t = n as f32 / 48_000.0;
            (2.0 * std::f32::consts::PI * 500.0 * t).sin() * 0.3
        })
        .collect();
    // 45 packets stay under the 50-packet buffer cap and still cross the wrap
    // boundary (u16::MAX - 40 + 45 wraps by 5).
    let mut seq = u16::MAX - 40;
    let mut ts = 0u32;
    for _ in 0..45 {
        let payload = encoder.encode(&samples).unwrap();
        receiver.insert_packet(seq, ts, &payload).unwrap();
        seq = seq.wrapping_add(1);
        ts = ts.wrapping_add(960);
    }
    assert!(!receiver.is_empty(), "buffered burst must not look idle");

    let mut ticks = 0;
    let mut speech_ticks = 0;
    while !receiver.is_empty() {
        let (pcm, vad) = receiver.get_audio().unwrap();
        assert_eq!(pcm.len(), 480);
        if vad {
            speech_ticks += 1;
        }
        ticks += 1;
        assert!(ticks <= 1_000, "receiver never settled across seq wrap");
    }
    assert!(
        speech_ticks >= 40,
        "45 packets of speech must decode as speech across the wrap, got {speech_ticks}"
    );
    assert!(
        speech_ticks <= 92,
        "speech must not be invented across the wrap, got {speech_ticks} speech ticks"
    );
}
