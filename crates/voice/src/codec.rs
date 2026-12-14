//! Opus encoder and decoder that take and give samples at any rate.
//! Opus itself always runs at 48 kHz mono with 20 ms frames.

use opusic_c::{Application, Bitrate, Channels, Decoder, Encoder, InbandFec, SampleRate, Signal};

use crate::resample::StreamResampler;
use crate::{FRAME_SAMPLES, MAX_PACKET_BYTES, OPUS_RATE, VoiceError};

/// Encoder settings. The defaults suit voice chat in a game.
#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    /// Target bitrate in bits per second.
    pub bitrate: u32,
    /// Adds data for recovering a lost packet from the next one.
    pub fec: bool,
    /// Packet loss the FEC should plan for, 0 to 100.
    pub expected_loss_percent: u8,
    /// Sends tiny packets during silence instead of full ones.
    pub dtx: bool,
    /// CPU spent per frame, 0 to 10.
    pub complexity: u8,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self { bitrate: 24_000, fec: true, expected_loss_percent: 10, dtx: true, complexity: 8 }
    }
}

/// Packets of this size or smaller are DTX packets: the encoder signals
/// silence, and a network sender can skip them.
pub const DTX_MAX_BYTES: usize = 2;

pub fn is_dtx(packet: &[u8]) -> bool {
    packet.len() <= DTX_MAX_BYTES
}

/// Takes mono samples at `input_rate`, emits one Opus packet per 20 ms.
pub struct VoiceEncoder {
    opus: Encoder,
    resampler: StreamResampler,
    pcm48: Vec<f32>,
    resampled: Vec<f32>,
    packet: Box<[u8; MAX_PACKET_BYTES]>,
    lookahead: u32,
}

impl VoiceEncoder {
    pub fn new(input_rate: u32, config: EncoderConfig) -> Result<Self, VoiceError> {
        let mut opus = Encoder::new(Channels::Mono, SampleRate::Hz48000, Application::Voip)?;
        opus.set_signal(Signal::Voice)?;
        opus.set_bitrate(Bitrate::Value(config.bitrate.clamp(6_000, 128_000)))?;
        opus.set_complexity(config.complexity.min(10))?;
        opus.set_inband_fec(if config.fec { InbandFec::Mode1 } else { InbandFec::Off })?;
        opus.set_packet_loss(config.expected_loss_percent.min(100))?;
        opus.set_dtx(config.dtx)?;
        let lookahead = opus.get_look_ahead()?;
        Ok(Self {
            opus,
            resampler: StreamResampler::new(input_rate, OPUS_RATE),
            pcm48: Vec::with_capacity(FRAME_SAMPLES * 2),
            resampled: Vec::with_capacity(FRAME_SAMPLES * 2),
            packet: Box::new([0; MAX_PACKET_BYTES]),
            lookahead,
        })
    }

    pub fn input_rate(&self) -> u32 {
        self.resampler.input_rate()
    }

    /// Delay added by resampling and Opus's lookahead, in milliseconds.
    /// Waiting for a full 20 ms frame comes on top, see [`Self::buffered_ms`].
    pub fn algorithmic_delay_ms(&self) -> f32 {
        (self.resampler.delay_frames() as u32 + self.lookahead) as f32 * 1000.0 / OPUS_RATE as f32
    }

    /// Audio pushed but not yet encoded, in milliseconds.
    pub fn buffered_ms(&self) -> f32 {
        let in_rate = self.resampler.input_rate() as f32;
        self.pcm48.len() as f32 * 1000.0 / OPUS_RATE as f32
            + self.resampler.pending_frames() as f32 * 1000.0 / in_rate
    }

    /// Feeds mono samples and calls `on_packet` for every finished frame.
    pub fn push(&mut self, input: &[f32], mut on_packet: impl FnMut(&[u8])) -> Result<(), VoiceError> {
        self.push_frames(input, |_| (), |packet, ()| on_packet(packet))
    }

    /// Like [`Self::push`], but `prepare` sees every 20 ms frame at 48 kHz
    /// before it is encoded and may change it. What it returns is passed to
    /// `on_packet` with that frame's packet.
    pub fn push_frames<T>(
        &mut self,
        input: &[f32],
        mut prepare: impl FnMut(&mut [f32]) -> T,
        mut on_packet: impl FnMut(&[u8], T),
    ) -> Result<(), VoiceError> {
        self.resampled.clear();
        self.resampler.process(input, &mut self.resampled);
        self.pcm48.extend_from_slice(&self.resampled);
        let mut used = 0;
        while self.pcm48.len() - used >= FRAME_SAMPLES {
            let frame = &mut self.pcm48[used..used + FRAME_SAMPLES];
            let note = prepare(frame);
            let len = self.opus.encode_float_to_slice(frame, &mut self.packet[..])?;
            on_packet(&self.packet[..len], note);
            used += FRAME_SAMPLES;
        }
        self.pcm48.drain(..used);
        Ok(())
    }
}

/// Takes Opus packets, gives mono samples at `output_rate`.
pub struct VoiceDecoder {
    opus: Decoder,
    resampler: StreamResampler,
    pcm48: Vec<f32>,
}

impl VoiceDecoder {
    pub fn new(output_rate: u32) -> Result<Self, VoiceError> {
        Ok(Self {
            opus: Decoder::new(Channels::Mono, SampleRate::Hz48000)?,
            resampler: StreamResampler::new(OPUS_RATE, output_rate),
            // The longest Opus packet is 120 ms.
            pcm48: vec![0.0; FRAME_SAMPLES * 6],
        })
    }

    pub fn output_rate(&self) -> u32 {
        self.resampler.output_rate()
    }

    /// Delay added by resampling, in milliseconds.
    pub fn algorithmic_delay_ms(&self) -> f32 {
        self.resampler.delay_frames() as f32 * 1000.0 / self.resampler.output_rate() as f32
    }

    /// Decodes one packet and appends the samples that are ready to `output`.
    pub fn decode(&mut self, packet: &[u8], output: &mut Vec<f32>) -> Result<(), VoiceError> {
        if packet.is_empty() {
            return self.conceal(output);
        }
        let n = self.opus.decode_float_to_slice(packet, &mut self.pcm48, false)?;
        self.resampler.process(&self.pcm48[..n], output);
        Ok(())
    }

    /// Recovers the frame before `next_packet` from the FEC data it carries.
    pub fn decode_fec(&mut self, next_packet: &[u8], output: &mut Vec<f32>) -> Result<(), VoiceError> {
        let n = self.opus.decode_float_to_slice(next_packet, &mut self.pcm48[..FRAME_SAMPLES], true)?;
        self.resampler.process(&self.pcm48[..n], output);
        Ok(())
    }

    /// Fills in 20 ms for a packet that never arrived (packet loss concealment).
    pub fn conceal(&mut self, output: &mut Vec<f32>) -> Result<(), VoiceError> {
        let n = self.opus.decode_float_to_slice(&[], &mut self.pcm48[..FRAME_SAMPLES], false)?;
        self.resampler.process(&self.pcm48[..n], output);
        Ok(())
    }
}
