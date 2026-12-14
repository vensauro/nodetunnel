//! One remote speaker: packets in from the network, audio out at the
//! game's mix rate.

use std::time::Instant;

use crate::jitter::{JitterBuffer, JitterStats, Pull};
use crate::{VoiceDecoder, VoiceError};

pub struct VoiceReceiver {
    jitter: JitterBuffer,
    decoder: VoiceDecoder,
}

impl VoiceReceiver {
    pub fn new(output_rate: u32) -> Result<Self, VoiceError> {
        Ok(Self { jitter: JitterBuffer::new(), decoder: VoiceDecoder::new(output_rate)? })
    }

    pub fn push(&mut self, seq: u16, packet: &[u8], now: Instant) {
        self.jitter.push(seq, packet, now);
    }

    /// Decodes the next 20 ms into `output`. Returns false when there is
    /// nothing to play yet (nobody talking, or the next frame is still in
    /// flight), in which case nothing is added.
    pub fn pull(&mut self, output: &mut Vec<f32>, now: Instant) -> Result<bool, VoiceError> {
        match self.jitter.pull(now) {
            Pull::Packet(p) => self.decoder.decode(&p, output)?,
            Pull::Fec(next) => self.decoder.decode_fec(&next, output)?,
            Pull::Conceal => self.decoder.conceal(output)?,
            Pull::Wait | Pull::Idle => return Ok(false),
        }
        Ok(true)
    }

    pub fn is_playing(&self) -> bool {
        self.jitter.is_playing()
    }

    pub fn buffered_frames(&self) -> usize {
        self.jitter.buffered()
    }

    pub fn target_frames(&self) -> u32 {
        self.jitter.target_frames()
    }

    pub fn stats(&self) -> JitterStats {
        self.jitter.stats()
    }

    pub fn algorithmic_delay_ms(&self) -> f32 {
        self.decoder.algorithmic_delay_ms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EncoderConfig, VoiceEncoder};
    use std::f32::consts::TAU;

    /// Encodes a tone, drops every 7th frame and swaps neighbours, and checks
    /// the tone still comes out whole: FEC and concealment fill the holes.
    #[test]
    fn survives_loss_and_reordering() {
        let rate = 48_000;
        let mut enc = VoiceEncoder::new(rate, EncoderConfig::default()).unwrap();
        let tone: Vec<f32> = (0..rate as usize * 2)
            .map(|i| 0.3 * (TAU * 440.0 * i as f32 / rate as f32).sin())
            .collect();
        let mut packets = vec![];
        enc.push(&tone, |p| packets.push(p.to_vec())).unwrap();

        let mut arrivals: Vec<(u16, Vec<u8>)> = packets
            .into_iter()
            .enumerate()
            .filter(|(i, _)| i % 7 != 3)
            .map(|(i, p)| (i as u16, p))
            .collect();
        for pair in arrivals.chunks_mut(2).step_by(3) {
            pair.reverse();
        }

        let start = Instant::now();
        let mut rx = VoiceReceiver::new(rate).unwrap();
        let mut out = vec![];
        let mut next = 0;
        // One pull per 20 ms slot. Frame k arrives by slot k; swapped pairs
        // arrive together.
        for slot in 0..110u16 {
            let t = start + std::time::Duration::from_millis(slot as u64 * 20);
            while next < arrivals.len() && arrivals[next].0 <= slot + 1 {
                rx.push(arrivals[next].0, &arrivals[next].1, t);
                next += 1;
            }
            rx.pull(&mut out, t).unwrap();
        }

        let s = rx.stats();
        assert_eq!((s.overflow, s.late), (0, 0), "{s:?}");
        assert_eq!(s.played, arrivals.len() as u64, "{s:?}");
        assert!(s.fec >= 12, "expected FEC to recover the losses: {s:?}");
        // The tone keeps its level through the repairs (skip the start).
        let steady = &out[rate as usize / 10..rate as usize * 19 / 10];
        let rms = (steady.iter().map(|x| x * x).sum::<f32>() / steady.len() as f32).sqrt();
        assert!(rms > 0.15, "level dropped to {rms}");
    }
}
