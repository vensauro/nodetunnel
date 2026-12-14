use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::time::Instant;

use godot::builtin::{PackedVector2Array, StringName, VarDictionary, Vector2};
use godot::classes::{
    AudioEffectCapture, AudioServer, AudioStreamGenerator, AudioStreamGeneratorPlayback,
    AudioStreamMicrophone, AudioStreamPlayer, INode, Node, ProjectSettings,
};
use godot::classes::audio_server::SpeakerMode;
use godot::global::{godot_error, godot_warn, Error};
use godot::meta::ToGodot;
use godot::obj::{Base, Gd, NewAlloc, NewGd, Singleton, WithBaseField};
use godot::prelude::{godot_api, GodotClass};
use nodetunnel_voice::{is_dtx, EncoderConfig, VoiceDecoder, VoiceEncoder};

/// Pitch of the test tone.
const TONE_HZ: f32 = 440.0;
const TONE_AMPLITUDE: f32 = 0.3;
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

/// Where the voice comes from.
enum Source {
    /// [code]AudioServer.get_input_frames[/code] (Godot 4.6+): the raw
    /// microphone, untouched by buses and speaker layout.
    Direct,
    /// AudioStreamMicrophone into a bus with an AudioEffectCapture (older Godot).
    /// Godot runs bus effects once per speaker pair, so with surround output
    /// the capture gets the same mix several times over.
    Capture { capture: Gd<AudioEffectCapture>, player: Gd<AudioStreamPlayer> },
    Tone { phase: f32, carry: f64 },
}

struct Running {
    mix_rate: u32,
    /// Rate of the samples `source` gives, which the encoder resamples from.
    input_rate: u32,
    source: Source,
    speaker: Gd<AudioStreamPlayer>,
    playback: Gd<AudioStreamGeneratorPlayback>,
    /// The generator's ring buffer size, which Godot rounds up to a power of two.
    generator_capacity: usize,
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
    decoded_frames: u64,
    dropped_frames: u64,
    pushed_frames: u64,
    underruns: u64,
    codec_us: u64,
    /// Smoothed frames read from the capture per game frame.
    capture_chunk: f32,
    input_rms: f32,
    output_rms: f32,
    /// Output frequency from zero crossings, for the headless test.
    crossings: u64,
    crossing_frames: u64,
    last_sample: f32,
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
        let mut server = AudioServer::singleton();
        let mix_rate = server.get_mix_rate().round() as u32;
        if mix_rate == 0 {
            godot_error!("[NodeTunnel] Audio mix rate is 0; is the audio driver running?");
            return Error::ERR_UNAVAILABLE;
        }

        if server.get_bus_index(&self.output_bus) < 0 {
            godot_warn!("[NodeTunnel] Output bus {} doesn't exist; using Master", self.output_bus);
        }

        let (source, input_rate) = match self.open_source(&mut server, mix_rate) {
            Ok(x) => x,
            Err(e) => return e,
        };

        let config = EncoderConfig { bitrate: self.bitrate.max(0) as u32, ..Default::default() };
        let (encoder, decoder) = match (VoiceEncoder::new(input_rate, config), VoiceDecoder::new(mix_rate)) {
            (Ok(e), Ok(d)) => (e, d),
            (Err(e), _) | (_, Err(e)) => {
                godot_error!("[NodeTunnel] Could not create the Opus codec: {}", e);
                close_source(source);
                return Error::FAILED;
            }
        };

        let mut generator = AudioStreamGenerator::new_gd();
        generator.set_mix_rate(mix_rate as f32);
        generator.set_buffer_length(GENERATOR_BUFFER_SEC);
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
            close_source(source);
            return Error::FAILED;
        };
        let generator_capacity = playback.get_frames_available().max(0) as usize;

        self.running = Some(Running {
            mix_rate,
            input_rate,
            source,
            speaker,
            playback,
            generator_capacity,
            encoder,
            decoder,
            input: Vec::new(),
            decoded: Vec::new(),
            queue: VecDeque::new(),
            prefilling: true,
            stats: Stats { started: Some(Instant::now()), ..Default::default() },
        });
        Error::OK
    }

    /// Stops and frees the players it created. The buses stay.
    #[func]
    fn stop(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.speaker.queue_free();
            close_source(running.source);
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
        self.running.as_ref().map_or(0.0, |r| r.stats.output_rms)
    }

    /// Counters and the latency estimate, all in a dictionary:
    ///
    /// - [code]mix_rate[/code]: the project's audio rate, which the voice is resampled from and to.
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
        let seconds = s.input_frames as f32 / r.input_rate as f32;
        let sent = s.packets - s.dtx_packets;
        let latency = r.latency();
        d.set("mix_rate", r.mix_rate);
        d.set("input_rate", r.input_rate);
        d.set(
            "source",
            match r.source {
                Source::Direct => "microphone",
                Source::Capture { .. } => "microphone (capture effect)",
                Source::Tone { .. } => "test tone",
            },
        );
        d.set("seconds", seconds);
        let wall = s.started.map_or(0.0, |t| t.elapsed().as_secs_f32());
        d.set("wall_seconds", wall);
        d.set("played_ms", s.pushed_frames.saturating_sub(r.generator_queued() as u64) as f32 * 1000.0 / rate);
        d.set("packets", s.packets as i64);
        d.set("dtx_packets", s.dtx_packets as i64);
        d.set("kbps", if seconds > 0.0 { s.bytes as f32 * 8.0 / seconds / 1000.0 } else { 0.0 });
        d.set("avg_packet_bytes", if sent > 0 { s.bytes as f32 / sent as f32 } else { 0.0 });
        d.set(
            "codec_ms_per_second",
            if seconds > 0.0 { s.codec_us as f32 / 1000.0 / seconds } else { 0.0 },
        );
        d.set("decoded_ms", s.decoded_frames as f32 * 1000.0 / rate);
        d.set("dropped_ms", s.dropped_frames as f32 * 1000.0 / rate);
        d.set("underruns", s.underruns as i64);
        d.set("input_level", s.input_rms);
        d.set("output_level", s.output_rms);
        d.set(
            "output_hz",
            if s.crossing_frames > 0 { s.crossings as f32 * rate / s.crossing_frames as f32 } else { 0.0 },
        );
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
        self.read_input(delta);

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

        self.measure_output();
        self.play();
    }

    fn read_input(&mut self, delta: f64) {
        self.input.clear();
        let rate = self.input_rate;
        match &mut self.source {
            Source::Direct => {
                let mut server = AudioServer::singleton();
                let available = server.call("get_input_frames_available", &[]).to::<i32>();
                if available > 0 {
                    let frames = server
                        .call("get_input_frames", &[available.to_variant()])
                        .to::<PackedVector2Array>();
                    self.input.extend(frames.as_slice().iter().map(|v| (v.x + v.y) * 0.5));
                }
            }
            Source::Capture { capture, .. } => {
                let available = capture.get_frames_available();
                if available > 0 {
                    let frames = capture.get_buffer(available);
                    self.input.extend(frames.as_slice().iter().map(|v| (v.x + v.y) * 0.5));
                }
            }
            Source::Tone { phase, carry } => {
                *carry += delta * rate as f64;
                let n = *carry as usize;
                *carry -= n as f64;
                let step = TAU * TONE_HZ / rate as f32;
                for _ in 0..n {
                    self.input.push(TONE_AMPLITUDE * phase.sin());
                    *phase = (*phase + step) % TAU;
                }
            }
        }
        let stats = &mut self.stats;
        stats.input_frames += self.input.len() as u64;
        stats.capture_chunk = smooth(stats.capture_chunk, self.input.len() as f32, 0.05);
        stats.input_rms = smooth(stats.input_rms, rms(&self.input), 0.2);
    }

    fn measure_output(&mut self) {
        let stats = &mut self.stats;
        stats.decoded_frames += self.decoded.len() as u64;
        if !self.decoded.is_empty() {
            stats.output_rms = smooth(stats.output_rms, rms(&self.decoded), 0.2);
        }
        if stats.decoded_frames < SETTLE_MS * self.mix_rate as u64 / 1000 {
            return;
        }
        for &s in &self.decoded {
            if stats.last_sample < 0.0 && s >= 0.0 {
                stats.crossings += 1;
            }
            stats.last_sample = s;
        }
        stats.crossing_frames += self.decoded.len() as u64;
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

        let queued_in_generator = self.generator_queued();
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

        let room = self.playback.get_frames_available().max(0) as usize;
        let n = room.min(self.queue.len());
        if n == 0 {
            return;
        }
        let frames: PackedVector2Array =
            self.queue.drain(..n).map(|s| Vector2::new(s, s)).collect();
        self.playback.push_buffer(&frames);
        self.stats.pushed_frames += n as u64;
    }

    /// Frames in the generator that haven't played yet.
    fn generator_queued(&self) -> usize {
        self.generator_capacity.saturating_sub(self.playback.get_frames_available().max(0) as usize)
    }

    fn latency(&self) -> Latency {
        let rate = self.mix_rate as f32;
        Latency {
            // Samples wait half a game frame on average before being read.
            capture: self.stats.capture_chunk * 0.5 * 1000.0 / self.input_rate as f32,
            // A sample waits half a frame on average for the frame to fill.
            frame: nodetunnel_voice::FRAME_MS as f32 * 0.5,
            codec: self.encoder.algorithmic_delay_ms() + self.decoder.algorithmic_delay_ms(),
            playback: (self.queue.len() + self.generator_queued()) as f32 * 1000.0 / rate,
            output: AudioServer::singleton().get_output_latency() as f32 * 1000.0,
        }
    }
}

impl NodeTunnelVoiceLoopback {
    /// Opens the microphone (or the tone) and returns it with its sample rate.
    fn open_source(&mut self, server: &mut Gd<AudioServer>, mix_rate: u32) -> Result<(Source, u32), Error> {
        if self.test_tone {
            return Ok((Source::Tone { phase: 0.0, carry: 0.0 }, mix_rate));
        }
        if !ProjectSettings::singleton().get_setting("audio/driver/enable_input").booleanize() {
            godot_warn!(
                "[NodeTunnel] Microphone input is off. Turn on audio/driver/enable_input in the \
                 project settings, or set test_tone to hear a tone instead."
            );
        }

        if server.has_method("get_input_frames") {
            let err = server.call("set_input_device_active", &[true.to_variant()]).to::<Error>();
            if err != Error::OK {
                godot_error!("[NodeTunnel] Could not open the microphone: {:?}", err);
                return Err(err);
            }
            let rate = server.call("get_input_mix_rate", &[]).to::<f64>().round() as u32;
            // Drop what was recorded before now.
            let stale = server.call("get_input_frames_available", &[]).to::<i32>();
            if stale > 0 {
                server.call("get_input_frames", &[stale.to_variant()]);
            }
            return Ok((Source::Direct, if rate > 0 { rate } else { mix_rate }));
        }

        if server.get_speaker_mode() != SpeakerMode::STEREO {
            godot_warn!(
                "[NodeTunnel] Output isn't stereo, so on this Godot version the captured \
                 microphone repeats and sounds choppy. Use Godot 4.6 or later, or stereo output."
            );
        }
        let mut capture = ensure_input_bus(server, &self.input_bus);
        let mut player = AudioStreamPlayer::new_alloc();
        player.set_name("Microphone");
        player.set_stream(&AudioStreamMicrophone::new_gd());
        player.set_bus(&self.input_bus);
        self.base_mut().add_child(&player);
        player.play();
        capture.clear_buffer();
        Ok((Source::Capture { capture, player }, mix_rate))
    }
}

fn close_source(source: Source) {
    match source {
        Source::Direct => {
            AudioServer::singleton().call("set_input_device_active", &[false.to_variant()]);
        }
        Source::Capture { mut player, .. } => player.queue_free(),
        Source::Tone { .. } => {}
    }
}

/// Returns the capture effect on `name`, creating the bus, its muted sink and
/// the effect as needed.
fn ensure_input_bus(server: &mut Gd<AudioServer>, name: &StringName) -> Gd<AudioEffectCapture> {
    let mut index = server.get_bus_index(name);
    if index < 0 {
        let sink = StringName::from(&format!("{name}Sink"));
        let count = server.get_bus_count();
        server.add_bus();
        server.set_bus_name(count, &sink.to_string());
        server.set_bus_mute(count, true);
        server.add_bus();
        server.set_bus_name(count + 1, &name.to_string());
        server.set_bus_send(count + 1, &sink);
        index = count + 1;
    }
    for i in 0..server.get_bus_effect_count(index) {
        if let Some(effect) = server.get_bus_effect(index, i)
            && let Ok(capture) = effect.try_cast::<AudioEffectCapture>()
        {
            return capture;
        }
    }
    let mut capture = AudioEffectCapture::new_gd();
    capture.set_buffer_length(0.2);
    server.add_bus_effect(index, &capture);
    capture
}

fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
}

fn smooth(old: f32, new: f32, k: f32) -> f32 {
    old + (new - old) * k
}
