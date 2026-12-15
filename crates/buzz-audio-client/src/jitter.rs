//! Per-peer NetEQ-style jitter buffer for huddle remote audio.
//!
//! Wraps the [`neteq`] crate's `NetEq` state machine (1.x WebRTC-parity core)
//! and registers the builtin Opus decoder for our payload type. The crate is
//! pulled with `default-features = false` so its dependency subtree stays at
//! log/ropus/serde/thiserror/web-time; the `ropus` feature supplies the Opus
//! decoder.
//!
//! ## Lifecycle
//!
//! One [`PeerJitterBuffer`] per active remote peer. It owns:
//!   * a `NetEq` configured for 48 kHz mono with conservative jitter bounds,
//!   * a stable synthetic RTP SSRC (the relay-assigned `peer_index`), and
//!   * a 16-bit sequence number that wraps with the wire protocol's `seq`.
//!
//! On `joined` / first packet, construct one. On `left` / rejoin, drop and
//! recreate so NetEq's internal delay state doesn't carry over.
//!
//! ## Decode path
//!
//! Each inbound Opus frame becomes an `insert_packet` call with:
//!   * sequence number from the protocol v2 header,
//!   * 48 kHz RTP-style media timestamp (frame_index * 960 for 20 ms frames),
//!   * a synthetic SSRC == peer_index,
//!   * payload type [`OPUS_PAYLOAD_TYPE`] (any value, only NetEq uses it to
//!     dispatch to its registered decoder),
//!   * the raw Opus bytes as `payload`.
//!
//! The playout side calls [`PeerJitterBuffer::get_audio`] on a 10 ms tick;
//! NetEq returns 10 ms of decoded PCM with adaptive-delay / expand / accelerate
//! decisions already applied. For 20 ms input frames at 48 kHz mono, that's
//! 480 f32 samples per call. 1.x emits interleaved i16; this wrapper converts
//! to the f32 range the huddle playout path consumes.

use std::sync::Arc;

use neteq::{
    codecs::BuiltinAudioDecoderFactory, AudioFrame, Config, NetEq, NetEqBuilder, NetEqError,
    OutputSpeechType, RtpHeader, RtpPacketInfo, SdpAudioFormat,
};

/// RTP payload type used internally. NetEq only needs it to look up the
/// decoder registered for it; the relay forwards Opus payloads opaquely so
/// the wire never carries a payload-type byte.
pub const OPUS_PAYLOAD_TYPE: i32 = 111;

/// Audio sample rate for huddle (Opus VoIP, mono).
pub const SAMPLE_RATE_HZ: u32 = 48_000;
/// One channel (mono).
pub const CHANNELS: u8 = 1;
/// Opus encoder frame size in milliseconds. The wire format is one Opus packet
/// per 20 ms frame; the receiver still drains NetEq at 10 ms granularity.
pub const FRAME_DURATION_MS: u32 = 20;
/// 48 kHz media-time increment per encoder frame.
pub const FRAME_TIMESTAMP_DELTA: u32 = SAMPLE_RATE_HZ / 1000 * FRAME_DURATION_MS; // 960
/// NetEq returns 10 ms frames; this is the sample count per `get_audio` call.
/// Kept as a documented constant for the protocol-v2 follow-up and consumers
/// that want to size their own buffers around the playout contract.
#[allow(dead_code)]
pub const PLAYOUT_SAMPLES: usize = (SAMPLE_RATE_HZ as usize / 1000) * 10; // 480

/// Minimum jitter delay NetEq is allowed to converge to (ms).
const MIN_DELAY_MS: i32 = 40;
/// Maximum jitter delay NetEq is allowed to converge to (ms).
const MAX_DELAY_MS: i32 = 200;
/// Buffer cap in packets — generous, but bounded so a runaway sender can't
/// drive memory growth.
const MAX_PACKETS_IN_BUFFER: usize = 50;

/// One peer's jitter buffer + decoder pair.
pub struct PeerJitterBuffer {
    neteq: NetEq,
    ssrc: u32,
    /// Reused frame for the playout path. NetEq resets it on every
    /// `get_audio` call, so keeping one allocation avoids a ~15 KB buffer
    /// churn per 10 ms tick and per peer. Its `speech_type` is also the
    /// signal [`PeerJitterBuffer::is_empty`] uses to decide whether the
    /// remaining sync-buffer audio is speech worth draining.
    frame: AudioFrame,
}

impl PeerJitterBuffer {
    /// Construct a new jitter buffer for the peer identified by `peer_index`.
    ///
    /// `peer_index` is the relay-assigned 0..=254 stable index for the peer's
    /// lifetime in the room; we promote it to a 32-bit synthetic SSRC so NetEq
    /// has a stable stream identity for its delay-manager state.
    pub fn new(peer_index: u8) -> Result<Self, NetEqError> {
        let config = Config {
            sample_rate_hz: SAMPLE_RATE_HZ as i32,
            max_packets_in_buffer: MAX_PACKETS_IN_BUFFER,
            min_delay_ms: MIN_DELAY_MS,
            max_delay_ms: MAX_DELAY_MS,
            ..Default::default()
        };
        // neteq 1.x builds its decoders from an SDP-style factory instead of
        // per-payload `register_decoder` calls. The builtin factory makes the
        // WebRTC-parity Opus decoder when the `ropus` feature is on (which our
        // pin enables; `default-features = false` keeps the subtree minimal).
        let mut neteq = NetEqBuilder::new(config)
            .decoder_factory(Arc::new(BuiltinAudioDecoderFactory::new()))
            .build();
        // Opus SDP always declares 2 channels at 48 kHz; without a `stereo`
        // parameter the builtin factory still creates a mono decoder (see its
        // `opus_sdp_to_config`), so every playout frame is exactly
        // [`PLAYOUT_SAMPLES`] long and matches the sender's mono encoding.
        let opus_format = SdpAudioFormat::new("opus", SAMPLE_RATE_HZ as i32, 2);
        if !neteq.register_payload_type(OPUS_PAYLOAD_TYPE, &opus_format) {
            return Err(NetEqError::InvalidConfig(format!(
                "registering payload type {OPUS_PAYLOAD_TYPE} for opus failed"
            )));
        }
        Ok(Self {
            neteq,
            ssrc: peer_index as u32,
            frame: AudioFrame::new(),
        })
    }

    /// Insert a received Opus packet.
    ///
    /// `seq` and `ts_48k` come from the protocol v2 header (sender-authored,
    /// 16-bit wrapping sequence + 48 kHz RTP-style media time).
    pub fn insert_packet(
        &mut self,
        seq: u16,
        ts_48k: u32,
        opus_payload: &[u8],
    ) -> Result<(), NetEqError> {
        let header = RtpHeader {
            sequence_number: seq,
            timestamp: ts_48k,
            ssrc: self.ssrc,
            payload_type: OPUS_PAYLOAD_TYPE as u8,
            marker_bit: false,
        };
        let info = RtpPacketInfo::new(&header, None);
        self.neteq.insert_packet(&header, opus_payload, info)
    }

    /// Drain one 10 ms playout frame. Always succeeds: NetEq emits PLC /
    /// comfort-noise / silence rather than an error when there's nothing to
    /// play.
    ///
    /// Returns `(samples, vad_active)`. `samples.len() == PLAYOUT_SAMPLES`.
    pub fn get_audio(&mut self) -> Result<(Vec<f32>, bool), NetEqError> {
        // `NetEq::get_audio` resets the frame it is handed, so the stored
        // frame can be reused on every tick.
        self.neteq.get_audio(&mut self.frame, None)?;
        // 1.0.x emits interleaved i16; huddle's playout path consumes f32.
        let samples: Vec<f32> = self
            .frame
            .data()
            .iter()
            .map(|&s| f32::from(s) / 32768.0)
            .collect();
        // 1.x dropped the per-frame VAD flag; `OutputSpeechType` is the
        // remaining signal. Normal decoded speech counts as voice activity;
        // PLC, comfort noise and undefined (empty buffer) do not.
        let vad = matches!(self.frame.speech_type, OutputSpeechType::NormalSpeech);
        Ok((samples, vad))
    }

    /// True when NetEq's buffer has no packets queued and the next
    /// `get_audio` call would emit expand/silence. Used by the huddle
    /// playout path as part of the idle-peer gate — if a peer has gone
    /// quiet (`last_packet_at` is stale) *and* there's nothing buffered to
    /// drain, we stop appending frames to that peer's rodio Player. The
    /// check is conservative: a peer who just sent a burst then
    /// disconnected may have buffered audio that should still play out, so
    /// this method drives that decision.
    ///
    /// neteq 1.x has no public `is_empty`. `next_packet_available` is not a
    /// substitute: it only says whether a packet sits exactly at the playout
    /// timestamp, so it reports "empty" while already decoded audio is still
    /// waiting in the sync buffer (a single 20 ms packet leaves 10 ms to
    /// drain). Instead this combines the total buffered time with the sync
    /// buffer's share:
    ///
    /// * nothing buffered at all means empty;
    /// * if everything buffered is already-decoded sync-buffer audio *and*
    ///   the last frame NetEq produced was not speech, there is nothing left
    ///   worth playing — this is what lets a peer settle after loss
    ///   concealment tails instead of staying "busy" forever.
    ///
    /// The answer describes the state right after the last `get_audio` call,
    /// so the playout loop must ask it after every tick, not before the first
    /// one.
    pub fn is_empty(&self) -> bool {
        let buffered_ms = self.neteq.operations_and_state().current_buffer_size_ms;
        if buffered_ms == 0 {
            return true;
        }
        // `sync_buffer_size_ms` is an i32 but cannot go negative at 48 kHz:
        // the sync buffer is capped far below i32::MAX samples.
        let decoded_ms = u64::try_from(self.neteq.sync_buffer_size_ms()).unwrap_or(0);
        buffered_ms == decoded_ms
            && !matches!(self.frame.speech_type, OutputSpeechType::NormalSpeech)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opus_silence_frame() -> Vec<u8> {
        // Encode 20 ms of silence at 48 kHz mono so the test doesn't rely on
        // synthetic Opus byte sequences.
        let mut encoder = opus::Encoder::new(
            SAMPLE_RATE_HZ,
            opus::Channels::Mono,
            opus::Application::Voip,
        )
        .expect("opus encoder");
        let pcm = vec![0.0_f32; FRAME_TIMESTAMP_DELTA as usize];
        let mut out = vec![0u8; 4000];
        let n = encoder
            .encode_float(&pcm, &mut out)
            .expect("opus encode silence");
        out.truncate(n);
        out
    }

    #[test]
    fn jitter_buffer_construction_succeeds_for_each_peer_index() {
        for idx in [0u8, 1, 7, 42, 254] {
            let jb = PeerJitterBuffer::new(idx).expect("construct jitter buffer");
            assert!(jb.is_empty(), "peer {idx} should start empty");
            // SSRC is the peer_index as u32 — verifies the stable-identity contract.
            assert_eq!(jb.ssrc, idx as u32);
        }
    }

    #[test]
    fn insert_packet_then_get_audio_returns_playout_frame() {
        let mut jb = PeerJitterBuffer::new(3).expect("jitter buffer");
        let payload = opus_silence_frame();

        // Insert a few sequential packets so NetEq has enough buffer to start
        // emitting Normal-decoded frames instead of pure Expand/silence.
        for i in 0..6u16 {
            let ts = (i as u32) * FRAME_TIMESTAMP_DELTA;
            jb.insert_packet(i, ts, &payload).expect("insert");
        }

        // Pull a playout frame — should be 10 ms = 480 mono samples.
        let (samples, _vad) = jb.get_audio().expect("get_audio");
        assert_eq!(
            samples.len(),
            PLAYOUT_SAMPLES,
            "NetEq must emit exactly one 10 ms frame per get_audio call",
        );
    }

    #[test]
    fn empty_buffer_get_audio_still_produces_a_frame() {
        // Even with no packets inserted, NetEq's contract is to always emit
        // 10 ms — as Expand/silence — so the playout clock keeps ticking.
        let mut jb = PeerJitterBuffer::new(0).expect("jitter buffer");
        let (samples, vad) = jb.get_audio().expect("get_audio");
        assert_eq!(samples.len(), PLAYOUT_SAMPLES);
        assert!(
            !vad,
            "empty buffer should not report voice activity (Expand frame)",
        );
    }
}
