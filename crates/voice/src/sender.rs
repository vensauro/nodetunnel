//! The sending half of voice chat: microphone samples in, numbered Opus
//! packets out, only while the transmit gate is open.

use std::collections::VecDeque;

use crate::codec::{EncoderConfig, VoiceEncoder, is_dtx};
use crate::gate::{GateConfig, GateStep, TransmitGate};
use crate::VoiceError;

/// One packet to send to the room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub seq: u16,
    pub opus: Vec<u8>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SendStats {
    /// Frames encoded.
    pub frames: u64,
    /// Packets handed out to send.
    pub sent: u64,
    /// Frames not sent because the gate was closed.
    pub gated: u64,
    /// Frames not sent because Opus marked them silent (DTX).
    pub silent: u64,
    pub bytes: u64,
}

pub struct VoiceSender {
    encoder: VoiceEncoder,
    pub gate: TransmitGate,
    /// Next frame number. Every frame takes one, sent or not, so receivers
    /// can tell a pause from a lost packet.
    seq: u16,
    /// The last frames encoded while closed, sent when the gate opens.
    preroll: VecDeque<Outgoing>,
    stats: SendStats,
}

impl VoiceSender {
    /// `first_seq` continues the numbering of a previous sender, so
    /// receivers never see numbers go backwards when the microphone reopens.
    pub fn new(input_rate: u32, encoder: EncoderConfig, gate: GateConfig, first_seq: u16) -> Result<Self, VoiceError> {
        Ok(Self {
            encoder: VoiceEncoder::new(input_rate, encoder)?,
            gate: TransmitGate::new(gate),
            seq: first_seq,
            preroll: VecDeque::new(),
            stats: SendStats::default(),
        })
    }

    pub fn next_seq(&self) -> u16 {
        self.seq
    }

    pub fn stats(&self) -> SendStats {
        self.stats
    }

    /// True while frames are being sent.
    pub fn is_transmitting(&self) -> bool {
        self.gate.is_open()
    }

    /// Feeds microphone samples and appends the packets to send to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<Outgoing>) -> Result<(), VoiceError> {
        let Self { encoder, gate, seq, preroll, stats } = self;
        let keep = gate.config.preroll_frames;
        encoder.push_frames(
            input,
            |frame| {
                let step = gate.step(rms(frame));
                if step == GateStep::Closing {
                    fade_out(frame);
                }
                step
            },
            |packet, step| {
                let this = Outgoing { seq: *seq, opus: packet.to_vec() };
                *seq = seq.wrapping_add(1);
                stats.frames += 1;
                if step == GateStep::Opening {
                    for early in preroll.drain(..) {
                        send(early, out, stats);
                    }
                }
                if step.sends() {
                    send(this, out, stats);
                } else {
                    stats.gated += 1;
                    preroll.push_back(this);
                    while preroll.len() > keep {
                        preroll.pop_front();
                    }
                }
            },
        )
    }
}

fn send(packet: Outgoing, out: &mut Vec<Outgoing>, stats: &mut SendStats) {
    if is_dtx(&packet.opus) {
        stats.silent += 1;
        return;
    }
    stats.sent += 1;
    stats.bytes += packet.opus.len() as u64;
    out.push(packet);
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// Ramps the frame down to silence, so the last packet doesn't end in a click.
fn fade_out(frame: &mut [f32]) {
    let n = frame.len() as f32;
    for (i, s) in frame.iter_mut().enumerate() {
        *s *= 1.0 - i as f32 / n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FRAME_SAMPLES, TransmitMode, VoiceDecoder};
    use std::f32::consts::TAU;

    const RATE: u32 = 48_000;

    fn tone(frames: usize, amp: f32) -> Vec<f32> {
        (0..frames * FRAME_SAMPLES).map(|i| amp * (TAU * 300.0 * i as f32 / RATE as f32).sin()).collect()
    }

    fn sender(mode: TransmitMode) -> VoiceSender {
        let gate = GateConfig { mode, ..Default::default() };
        VoiceSender::new(RATE, EncoderConfig::default(), gate, 0).unwrap()
    }

    #[test]
    fn activity_sends_speech_with_preroll_and_numbers_every_frame() {
        let mut s = sender(TransmitMode::Activity);
        let mut out = Vec::new();
        // 1 s of quiet noise, then 0.5 s of "speech", then 1 s quiet.
        let quiet: Vec<f32> = (0..RATE as usize).map(|i| 0.0005 * ((i * 7919 % 200) as f32 / 100.0 - 1.0)).collect();
        s.push(&quiet, &mut out).unwrap();
        assert!(out.is_empty(), "sent {} packets of quiet noise", out.len());
        s.push(&tone(25, 0.3), &mut out).unwrap();
        s.push(&quiet, &mut out).unwrap();

        // Speech is sent, with the pre-roll before it and the hangover after.
        let seqs: Vec<u16> = out.iter().map(|p| p.seq).collect();
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "not consecutive: {seqs:?}");
        let first_loud = 50u16; // 1 s of quiet is 50 frames
        assert!(seqs[0] <= first_loud - 2 + 1, "pre-roll missing: starts at {}", seqs[0]);
        // 25 frames of speech + ~15 of hangover; DTX may skip a few silent ones.
        assert!((25..=45).contains(&out.len()), "{} packets", out.len());
        // Every frame got a number: 50 + 25 + 50, less what the resampler holds back.
        assert!(s.next_seq() >= 124, "{}", s.next_seq());
        assert!(!s.is_transmitting());
    }

    #[test]
    fn manual_sends_only_while_transmit_is_on() {
        let mut s = sender(TransmitMode::Manual);
        let mut out = Vec::new();
        s.push(&tone(10, 0.3), &mut out).unwrap();
        assert!(out.is_empty());
        s.gate.transmit = true;
        s.push(&tone(10, 0.3), &mut out).unwrap();
        assert!(s.is_transmitting());
        s.gate.transmit = false;
        s.push(&tone(30, 0.3), &mut out).unwrap();
        // 2 pre-roll + 10 held + 10 of release.
        assert_eq!(out.len(), 22, "{:?}", out.iter().map(|p| p.seq).collect::<Vec<_>>());
        assert_eq!(s.stats().sent, 22);
    }

    #[test]
    fn the_last_frame_fades_out() {
        let mut s = VoiceSender::new(
            RATE,
            EncoderConfig { dtx: false, ..Default::default() },
            GateConfig { mode: TransmitMode::Manual, release_ms: 0, preroll_frames: 0, ..Default::default() },
            0,
        )
        .unwrap();
        let mut out = Vec::new();
        s.gate.transmit = true;
        s.push(&tone(20, 0.3), &mut out).unwrap();
        s.gate.transmit = false;
        s.push(&tone(5, 0.3), &mut out).unwrap();
        // Decode everything sent: the last frame ends much quieter than it starts.
        let mut dec = VoiceDecoder::new(RATE).unwrap();
        let mut pcm = Vec::new();
        for p in &out {
            dec.decode(&p.opus, &mut pcm).unwrap();
        }
        let last = &pcm[pcm.len() - FRAME_SAMPLES..];
        let head = rms(&last[..FRAME_SAMPLES / 4]);
        let tail = rms(&last[FRAME_SAMPLES * 3 / 4..]);
        assert!(tail < head * 0.5, "head {head}, tail {tail}");
    }

    #[test]
    fn numbering_continues_from_first_seq() {
        let gate = GateConfig { mode: TransmitMode::Always, ..Default::default() };
        let mut s = VoiceSender::new(RATE, EncoderConfig { dtx: false, ..Default::default() }, gate, 65_534).unwrap();
        let mut out = Vec::new();
        s.push(&tone(4, 0.3), &mut out).unwrap();
        assert_eq!(out.iter().map(|p| p.seq).collect::<Vec<_>>(), [65_534, 65_535, 0, 1]);
    }
}
