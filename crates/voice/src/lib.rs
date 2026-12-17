//! Voice pipeline for NodeTunnel, independent of Godot so it can be tested
//! with `cargo test` and reused by the relay later.
//!
//! Capture side: mono samples at the game's mix rate → [`VoiceEncoder`] →
//! one Opus packet per 20 ms. Playback side: packets → [`VoiceDecoder`] →
//! mono samples at the game's mix rate.

mod codec;
mod gate;
mod jitter;
mod receiver;
mod resample;
mod sender;

pub use codec::{DTX_MAX_BYTES, EncoderConfig, VoiceDecoder, VoiceEncoder, is_dtx};
pub use gate::{GateConfig, GateStep, TransmitGate, TransmitMode};
pub use jitter::{JitterBuffer, JitterStats, Pull};
pub use receiver::VoiceReceiver;
pub use resample::StreamResampler;
pub use sender::{Outgoing, SendStats, VoiceSender};

/// Opus runs at 48 kHz.
pub const OPUS_RATE: u32 = 48_000;
/// 20 ms at 48 kHz.
pub const FRAME_SAMPLES: usize = 960;
/// Frame length in milliseconds.
pub const FRAME_MS: u32 = 20;
/// Largest packet the encoder may produce. At 24–32 kbit/s a 20 ms frame is
/// 60–80 bytes; the cap leaves room for bursts and matches the relay's limit.
pub const MAX_PACKET_BYTES: usize = 400;

#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("opus: {0}")]
    Opus(&'static str),
}

impl From<opusic_c::ErrorCode> for VoiceError {
    fn from(e: opusic_c::ErrorCode) -> Self {
        VoiceError::Opus(e.message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn tone(rate: u32, freq: f32, seconds: f32, amp: f32) -> Vec<f32> {
        let n = (rate as f32 * seconds) as usize;
        (0..n).map(|i| amp * (TAU * freq * i as f32 / rate as f32).sin()).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    /// Frequency estimated from rising zero crossings.
    fn frequency(x: &[f32], rate: u32) -> f32 {
        let ups = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        ups as f32 * rate as f32 / x.len() as f32
    }

    /// Encodes and decodes `input` in game-sized pieces, as the plugin does.
    fn round_trip(rate: u32, input: &[f32]) -> (Vec<f32>, Vec<usize>) {
        let mut enc = VoiceEncoder::new(rate, EncoderConfig::default()).unwrap();
        let mut dec = VoiceDecoder::new(rate).unwrap();
        let mut out = Vec::new();
        let mut sizes = Vec::new();
        // ~16.7 ms per piece: a 60 fps frame, never aligned with 20 ms.
        for piece in input.chunks(rate as usize / 60) {
            let mut packets = Vec::new();
            enc.push(piece, |p| packets.push(p.to_vec())).unwrap();
            for p in packets {
                sizes.push(p.len());
                dec.decode(&p, &mut out).unwrap();
            }
        }
        (out, sizes)
    }

    #[test]
    fn tone_survives_round_trip_at_common_mix_rates() {
        for rate in [22_050, 32_000, 44_100, 48_000, 96_000] {
            let input = tone(rate, 440.0, 2.0, 0.5);
            let (out, sizes) = round_trip(rate, &input);

            // Everything but the last partial frame and the codec delay comes out.
            let missing = input.len() as f32 - out.len() as f32;
            assert!(
                (0.0..=rate as f32 * 0.03).contains(&missing),
                "{rate} Hz: {} in, {} out",
                input.len(),
                out.len()
            );

            // Skip the first 100 ms, where the codec is still settling.
            let steady = &out[rate as usize / 10..];
            let f = frequency(steady, rate);
            assert!((f - 440.0).abs() < 5.0, "{rate} Hz: came out at {f} Hz");
            let level = rms(steady) / rms(&input);
            assert!((0.7..1.3).contains(&level), "{rate} Hz: level changed by {level}");

            // 2 s is 100 frames; resampling can hold the last one back.
            assert!((99..=100).contains(&sizes.len()), "{rate} Hz: {} packets", sizes.len());
            assert!(sizes.iter().all(|&s| s <= MAX_PACKET_BYTES));
        }
    }

    #[test]
    fn bitrate_matches_the_setting() {
        let rate = 48_000;
        // A mix of tones is closer to speech than one sine.
        let a = tone(rate, 220.0, 3.0, 0.3);
        let b = tone(rate, 1_330.0, 3.0, 0.15);
        let input: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + y).collect();
        let (_, sizes) = round_trip(rate, &input);
        let kbps = sizes.iter().sum::<usize>() as f32 * 8.0 / 3.0 / 1000.0;
        assert!((15.0..40.0).contains(&kbps), "{kbps} kbit/s for a 24 kbit/s setting");
    }

    #[test]
    fn silence_becomes_tiny_dtx_packets() {
        let rate = 48_000;
        let (_, sizes) = round_trip(rate, &vec![0.0; rate as usize * 2]);
        let dtx = sizes.iter().filter(|&&s| s <= DTX_MAX_BYTES).count();
        assert!(dtx > sizes.len() / 2, "only {dtx} of {} packets were DTX", sizes.len());
    }

    #[test]
    fn delay_is_small() {
        for rate in [44_100, 48_000] {
            let enc = VoiceEncoder::new(rate, EncoderConfig::default()).unwrap();
            let dec = VoiceDecoder::new(rate).unwrap();
            let delay = enc.algorithmic_delay_ms() + dec.algorithmic_delay_ms();
            assert!(delay < 10.0, "{rate} Hz: {delay} ms of codec and resampler delay");
        }
    }

    #[test]
    fn concealment_fills_a_lost_frame() {
        let rate = 44_100;
        let mut dec = VoiceDecoder::new(rate).unwrap();
        let mut out = Vec::new();
        dec.conceal(&mut out).unwrap();
        dec.conceal(&mut out).unwrap();
        // 40 ms at 44.1 kHz, less what the resampler holds back.
        assert!(out.len() > 1_400 && out.len() <= 1_764, "{} samples", out.len());
    }
}
