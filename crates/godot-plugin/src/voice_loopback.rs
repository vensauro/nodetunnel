use std::collections::VecDeque;
use std::time::Instant;

use godot::builtin::{StringName, VarDictionary};
use godot::classes::{AudioServer, AudioStreamGeneratorPlayback, AudioStreamPlayer, INode, Node};
use godot::global::{godot_error, godot_warn, Error};
use godot::obj::{Base, Gd, NewAlloc, Singleton, WithBaseField};
use godot::prelude::{godot_api, GodotClass};
use nodetunnel_voice::{is_dtx, EncoderConfig, VoiceDecoder, VoiceEncoder};

use crate::voice_io::{make_generator, smooth, GeneratorSink, Meter, MicInput, TONE_HZ};

/// Audio queued before playback starts, and again after it ran dry.
const PREFILL_MS: f32 = 40.0;
/// Longest the playback queue may grow before old audio is dropped.
const MAX_QUEUE_MS: f32 = 200.0;
/// The generator's own buffer. Only what is queued in it adds latency.
const GENERATOR_BUFFER_SEC: f32 = 0.1;
/// Decoded audio skipped when measuring the output frequency, while the codec settles.
const SETTLE_MS: u64 = 200;

/// Records the microphone, encodes it with Opus, decodes it and plays it
/// back, with no network. Use it to hear how voice chat will sound, try
/// voice effects, and check the latency on a machine.
///
/// Add it to a scene and run. Input needs
/// [code]audio/driver/enable_input[/code] on in the project settings.
///
/// On Godot 4.6 and later the microphone is read straight from the audio
/// server. Older versions route it through [member input_bus] and an
/// [AudioEffectCapture], which only works with stereo output. Effects on
/// [member output_bus] change the voice after decoding, like a listener's room.
///
/// ```gdscript
/// var loopback := NodeTunnelVoiceLoopback.new()
/// add_child(loopback)
/// await get_tree().create_timer(5.0).timeout
/// print(loopback.get_stats())
/// ```
#[derive(GodotClass)]
#[class(init, base=Node)]
pub struct NodeTunnelVoiceLoopback {
    /// Godot 4.5 and older only: bus the microphone plays into. Created if
    /// missing, with an [AudioEffectCapture] and a send to a muted bus so the
    /// raw microphone isn't heard.
    #[export]
    #[init(val = StringName::from("VoiceIn"))]
    input_bus: StringName,
    /// Bus the decoded voice plays on.
    #[export]
    #[init(val = StringName::from("Master"))]
    output_bus: StringName,
    /// Encode a 440 Hz tone instead of the microphone. Works without a
    /// microphone and in headless runs.
    #[export]
    test_tone: bool,
    /// Opus bitrate in bits per second. Read when starting.
    #[export]
    #[init(val = 24_000)]
    bitrate: i32,
    /// Starts when the node enters the tree.
    #[export]
    #[init(val = true)]
    autostart: bool,

    running: Option<Running>,
    base: Base<Node>,
}

struct Running {
    mix_rate: u32,
    mic: MicInput,
    speaker: Gd<AudioStreamPlayer>,
    sink: GeneratorSink,
    encoder: VoiceEncoder,
    decoder: VoiceDecoder,
    input: Vec<f32>,
    decoded: Vec<f32>,
    queue: VecDeque<f32>,
    prefilling: bool,
    stats: Stats,
}

#[derive(Default)]
struct Stats {
    started: Option<Instant>,
    packets: u64,
    dtx_packets: u64,
    bytes: u64,
    input_frames: u64,
    dropped_frames: u64,
    pushed_frames: u64,
    underruns: u64,
    codec_us: u64,
    /// Smoothed frames read from the microphone per game frame.
    capture_chunk: f32,
    input_rms: f32,
    output: Meter,
}

#[godot_api]
impl INode for NodeTunnelVoiceLoopback {
    fn ready(&mut self) {
        if self.autostart {
            self.start();
        }
    }

    fn exit_tree(&mut self) {
        self.stop();
    }

    fn process(&mut self, delta: f64) {
        if let Some(running) = self.running.as_mut() {
            running.step(delta);
        }
    }
}

#[godot_api]
impl NodeTunnelVoiceLoopback {
    /// Starts recording and playing back. Does nothing if already running.
    #[func]
    fn start(&mut self) -> Error {
        if self.running.is_some() {
            return Error::OK;
        }
        if AudioServer::singleton().get_bus_index(&self.output_bus) < 0 {
            godot_warn!("[NodeTunnel] Output bus {} doesn't exist; using Master", self.output_bus);
        }

        let tone = self.test_tone.then_some(TONE_HZ);
        let input_bus = self.input_bus.clone();
        let mut parent = self.base().clone().upcast::<Node>();
        let mic = match MicInput::open(tone, &input_bus, &mut parent, true) {
            Ok(mic) => mic,
            Err(e) => return e,
        };

        let (generator, mix_rate) = make_generator(GENERATOR_BUFFER_SEC);
        let config = EncoderConfig { bitrate: self.bitrate.max(0) as u32, ..Default::default() };
        let (encoder, decoder) = match (VoiceEncoder::new(mic.rate(), config), VoiceDecoder::new(mix_rate)) {
            (Ok(e), Ok(d)) => (e, d),
            (Err(e), _) | (_, Err(e)) => {
                godot_error!("[NodeTunnel] Could not create the Opus codec: {}", e);
                mic.close();
                return Error::FAILED;
            }
        };

        let mut speaker = AudioStreamPlayer::new_alloc();
        speaker.set_name("Speaker");
        speaker.set_stream(&generator);
        speaker.set_bus(&self.output_bus);
        self.base_mut().add_child(&speaker);
        speaker.play();
        let Some(playback) = speaker
            .get_stream_playback()
            .and_then(|p| p.try_cast::<AudioStreamGeneratorPlayback>().ok())
        else {
            godot_error!("[NodeTunnel] Could not get the generator playback");
            speaker.queue_free();
            mic.close();
            return Error::FAILED;
        };

        self.running = Some(Running {
            mix_rate,
            mic,
            speaker,
            sink: GeneratorSink::new(playback, mix_rate),
            encoder,
            decoder,
            input: Vec::new(),
            decoded: Vec::new(),
            queue: VecDeque::new(),
            prefilling: true,
            stats: Stats {
                started: Some(Instant::now()),
                output: Meter::new(SETTLE_MS * mix_rate as u64 / 1000),
                ..Default::default()
            },
        });
        Error::OK
    }

    /// Stops and frees the players it created. The buses stay.
    #[func]
    fn stop(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.speaker.queue_free();
            running.mic.close();
        }
    }

    #[func]
    fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Microphone level, 0 to 1 (RMS, smoothed). Good for a meter.
    #[func]
    fn get_input_level(&self) -> f32 {
        self.running.as_ref().map_or(0.0, |r| r.stats.input_rms)
    }

    /// Level of the decoded voice, 0 to 1 (RMS, smoothed).
    #[func]
    fn get_output_level(&self) -> f32 {
        self.running.as_ref().map_or(0.0, |r| r.stats.output.rms)
    }

    /// Counters and the latency estimate, all in a dictionary:
    ///
    /// - [code]mix_rate[/code], [code]input_rate[/code]: the rates the voice is resampled to and from.
    /// - [code]source[/code]: [code]"microphone"[/code], [code]"microphone (capture effect)"[/code] or [code]"test tone"[/code].
    /// - [code]packets[/code], [code]dtx_packets[/code]: Opus packets made, and how many were silence.
    /// - [code]kbps[/code]: average bitrate, counting what a network would send (no DTX packets).
    /// - [code]avg_packet_bytes[/code]: average size of a non-silent packet.
    /// - [code]codec_ms_per_second[/code]: CPU time spent encoding and decoding per second of audio.
    /// - [code]dropped_ms[/code], [code]underruns[/code]: audio thrown away, and times playback ran dry.
    /// - [code]output_hz[/code]: frequency of the decoded audio (for the test tone).
    /// - [code]latency_ms[/code]: estimated mouth-to-ear delay, the sum of
    ///   [code]capture_ms[/code] (waiting for the next game frame),
    ///   [code]frame_ms[/code] (waiting for a full 20 ms Opus frame),
    ///   [code]codec_ms[/code] (Opus lookahead and resampling),
    ///   [code]playback_ms[/code] (queued for the speaker) and
    ///   [code]output_ms[/code] (the audio driver). Microphone driver delay isn't known and isn't included.
    #[func]
    fn get_stats(&self) -> VarDictionary {
        let mut d = VarDictionary::new();
        let Some(r) = self.running.as_ref() else {
            return d;
        };
        let s = &r.stats;
        let rate = r.mix_rate as f32;
        let seconds = s.input_frames as f32 / r.mic.rate() as f32;
        let sent = s.packets - s.dtx_packets;
        let latency = r.latency();
        d.set("mix_rate", r.mix_rate);
        d.set("input_rate", r.mic.rate());
        d.set("source", r.mic.label());
        d.set("seconds", seconds);
        d.set("wall_seconds", s.started.map_or(0.0, |t| t.elapsed().as_secs_f32()));
        d.set("played_ms", s.pushed_frames.saturating_sub(r.sink.queued() as u64) as f32 * 1000.0 / rate);
        d.set("packets", s.packets as i64);
        d.set("dtx_packets", s.dtx_packets as i64);
        d.set("kbps", if seconds > 0.0 { s.bytes as f32 * 8.0 / seconds / 1000.0 } else { 0.0 });
        d.set("avg_packet_bytes", if sent > 0 { s.bytes as f32 / sent as f32 } else { 0.0 });
        d.set(
            "codec_ms_per_second",
            if seconds > 0.0 { s.codec_us as f32 / 1000.0 / seconds } else { 0.0 },
        );
        d.set("decoded_ms", s.output.frames as f32 * 1000.0 / rate);
        d.set("dropped_ms", s.dropped_frames as f32 * 1000.0 / rate);
        d.set("underruns", s.underruns as i64);
        d.set("input_level", s.input_rms);
        d.set("output_level", s.output.rms);
        d.set("output_hz", s.output.hz(r.mix_rate));
        d.set("capture_ms", latency.capture);
        d.set("frame_ms", latency.frame);
        d.set("codec_ms", latency.codec);
        d.set("playback_ms", latency.playback);
        d.set("output_ms", latency.output);
        d.set("latency_ms", latency.total());
        d
    }
}

struct Latency {
    capture: f32,
    frame: f32,
    codec: f32,
    playback: f32,
    output: f32,
}

impl Latency {
    fn total(&self) -> f32 {
        self.capture + self.frame + self.codec + self.playback + self.output
    }
}

impl Running {
    fn step(&mut self, delta: f64) {
        self.input.clear();
        self.mic.read(delta, &mut self.input);
        let stats = &mut self.stats;
        stats.input_frames += self.input.len() as u64;
        stats.capture_chunk = smooth(stats.capture_chunk, self.input.len() as f32, 0.05);
        stats.input_rms = smooth(stats.input_rms, crate::voice_io::rms(&self.input), 0.2);

        let started = Instant::now();
        let Self { encoder, decoder, input, decoded, stats, .. } = self;
        decoded.clear();
        let mut failed = None;
        let pushed = encoder.push(input, |packet| {
            stats.packets += 1;
            if is_dtx(packet) {
                stats.dtx_packets += 1;
            } else {
                stats.bytes += packet.len() as u64;
            }
            // A network sender would skip DTX packets; decoding them keeps
            // the decoder's comfort noise, like a receiver's concealment would.
            if let Err(e) = decoder.decode(packet, decoded) {
                failed = Some(e);
            }
        });
        if let Some(e) = pushed.err().or(failed) {
            godot_error!("[NodeTunnel] Voice codec error: {}", e);
        }
        stats.codec_us += started.elapsed().as_micros() as u64;

        self.stats.output.add(&self.decoded);
        self.play();
    }

    fn play(&mut self) {
        let rate = self.mix_rate as f32;
        self.queue.extend(self.decoded.iter().copied());
        let max = (MAX_QUEUE_MS / 1000.0 * rate) as usize;
        if self.queue.len() > max {
            let extra = self.queue.len() - max;
            self.queue.drain(..extra);
            self.stats.dropped_frames += extra as u64;
        }

        let queued_in_generator = self.sink.queued();
        if queued_in_generator == 0 && !self.prefilling && self.queue.is_empty() {
            self.stats.underruns += 1;
            self.prefilling = true;
        }
        if self.prefilling {
            if (self.queue.len() + queued_in_generator) as f32 * 1000.0 / rate < PREFILL_MS {
                return;
            }
            self.prefilling = false;
        }

        let n = self.sink.push(self.queue.iter().copied());
        self.queue.drain(..n);
        self.stats.pushed_frames += n as u64;
    }

    fn latency(&self) -> Latency {
        let rate = self.mix_rate as f32;
        Latency {
            // Samples wait half a game frame on average before being read.
            capture: self.stats.capture_chunk * 0.5 * 1000.0 / self.mic.rate() as f32,
            // A sample waits half a frame on average for the frame to fill.
            frame: nodetunnel_voice::FRAME_MS as f32 * 0.5,
            codec: self.encoder.algorithmic_delay_ms() + self.decoder.algorithmic_delay_ms(),
            playback: (self.queue.len() + self.sink.queued()) as f32 * 1000.0 / rate,
            output: AudioServer::singleton().get_output_latency() as f32 * 1000.0,
        }
    }
}
