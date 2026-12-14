//! Audio in and out for voice, shared by the loopback, the peer (sending)
//! and the speaker nodes (receiving).

use std::f32::consts::TAU;

use godot::builtin::{PackedVector2Array, StringName, Vector2};
use godot::classes::audio_server::SpeakerMode;
use godot::classes::{
    AudioEffectCapture, AudioServer, AudioStreamGenerator, AudioStreamGeneratorPlayback,
    AudioStreamMicrophone, AudioStreamPlayer, Node, ProjectSettings,
};
use godot::global::{godot_error, godot_warn, Error};
use godot::meta::ToGodot;
use godot::obj::{Gd, NewAlloc, NewGd, Singleton};

/// Pitch of the test tone.
pub const TONE_HZ: f32 = 440.0;
const TONE_AMPLITUDE: f32 = 0.3;

/// Where voice comes from.
enum Source {
    /// [code]AudioServer.get_input_frames[/code] (Godot 4.6+): the raw
    /// microphone, untouched by buses and speaker layout.
    Direct,
    /// AudioStreamMicrophone into a bus with an AudioEffectCapture (older Godot).
    /// Godot runs bus effects once per speaker pair, so with surround output
    /// the capture gets the same mix several times over.
    Capture { capture: Gd<AudioEffectCapture>, player: Gd<AudioStreamPlayer> },
    Tone { phase: f32, carry: f64, hz: f32 },
}

/// The microphone, or a test tone, as mono samples.
pub struct MicInput {
    source: Source,
    rate: u32,
}

impl MicInput {
    /// Opens the microphone, or a tone of `tone_hz` when that is set.
    /// `parent` holds the microphone player on Godot versions that need one.
    /// Problems are logged only when `report` is set, so callers that retry
    /// don't repeat them.
    pub fn open(tone_hz: Option<f32>, input_bus: &StringName, parent: &mut Gd<Node>, report: bool) -> Result<Self, Error> {
        let mut server = AudioServer::singleton();
        let mix_rate = server.get_mix_rate().round() as u32;
        if mix_rate == 0 && report {
            godot_error!("[NodeTunnel] Audio mix rate is 0; is the audio driver running?");
        }
        if mix_rate == 0 {
            return Err(Error::ERR_UNAVAILABLE);
        }
        if let Some(hz) = tone_hz {
            return Ok(Self { source: Source::Tone { phase: 0.0, carry: 0.0, hz }, rate: mix_rate });
        }
        if report && !ProjectSettings::singleton().get_setting("audio/driver/enable_input").booleanize() {
            godot_warn!(
                "[NodeTunnel] Microphone input is off. Turn on audio/driver/enable_input in the \
                 project settings, or use a test tone instead."
            );
        }

        if server.has_method("get_input_frames") {
            let err = server.call("set_input_device_active", &[true.to_variant()]).to::<Error>();
            if err != Error::OK {
                if report {
                    godot_error!("[NodeTunnel] Could not open the microphone: {:?}", err);
                }
                return Err(err);
            }
            let rate = server.call("get_input_mix_rate", &[]).to::<f64>().round() as u32;
            // Drop what was recorded before now.
            let stale = server.call("get_input_frames_available", &[]).to::<i32>();
            if stale > 0 {
                server.call("get_input_frames", &[stale.to_variant()]);
            }
            return Ok(Self { source: Source::Direct, rate: if rate > 0 { rate } else { mix_rate } });
        }

        if report && server.get_speaker_mode() != SpeakerMode::STEREO {
            godot_warn!(
                "[NodeTunnel] Output isn't stereo, so on this Godot version the captured \
                 microphone repeats and sounds choppy. Use Godot 4.6 or later, or stereo output."
            );
        }
        let mut capture = ensure_input_bus(&mut server, input_bus);
        let mut player = AudioStreamPlayer::new_alloc();
        player.set_name("NodeTunnelMicrophone");
        player.set_stream(&AudioStreamMicrophone::new_gd());
        player.set_bus(input_bus);
        parent.add_child(&player);
        player.play();
        capture.clear_buffer();
        Ok(Self { source: Source::Capture { capture, player }, rate: mix_rate })
    }

    /// Sample rate of what [`Self::read`] returns.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn label(&self) -> &'static str {
        match self.source {
            Source::Direct => "microphone",
            Source::Capture { .. } => "microphone (capture effect)",
            Source::Tone { .. } => "test tone",
        }
    }

    /// Appends what was recorded since the last call. `delta` paces the tone.
    pub fn read(&mut self, delta: f64, out: &mut Vec<f32>) {
        let rate = self.rate;
        match &mut self.source {
            Source::Direct => {
                let mut server = AudioServer::singleton();
                let available = server.call("get_input_frames_available", &[]).to::<i32>();
                if available > 0 {
                    let frames = server
                        .call("get_input_frames", &[available.to_variant()])
                        .to::<PackedVector2Array>();
                    out.extend(frames.as_slice().iter().map(|v| (v.x + v.y) * 0.5));
                }
            }
            Source::Capture { capture, .. } => {
                let available = capture.get_frames_available();
                if available > 0 {
                    let frames = capture.get_buffer(available);
                    out.extend(frames.as_slice().iter().map(|v| (v.x + v.y) * 0.5));
                }
            }
            Source::Tone { phase, carry, hz } => {
                // Long stalls (loading, a breakpoint) would make a burst; cap at 200 ms.
                *carry = (*carry + delta * rate as f64).min(rate as f64 * 0.2);
                let n = *carry as usize;
                *carry -= n as f64;
                let step = TAU * *hz / rate as f32;
                for _ in 0..n {
                    out.push(TONE_AMPLITUDE * phase.sin());
                    *phase = (*phase + step) % TAU;
                }
            }
        }
    }

    pub fn close(self) {
        match self.source {
            Source::Direct => {
                AudioServer::singleton().call("set_input_device_active", &[false.to_variant()]);
            }
            Source::Capture { mut player, .. } => player.queue_free(),
            Source::Tone { .. } => {}
        }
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

/// A generator stream at the project's mix rate, for a player to play.
pub fn make_generator(buffer_sec: f32) -> (Gd<AudioStreamGenerator>, u32) {
    let rate = AudioServer::singleton().get_mix_rate().round() as u32;
    let mut generator = AudioStreamGenerator::new_gd();
    generator.set_mix_rate(rate as f32);
    generator.set_buffer_length(buffer_sec);
    (generator, rate)
}

/// Pushes mono samples into a playing generator.
pub struct GeneratorSink {
    playback: Gd<AudioStreamGeneratorPlayback>,
    /// The ring buffer size, which Godot rounds up to a power of two.
    capacity: usize,
    pub rate: u32,
}

impl GeneratorSink {
    /// `playback` must be fresh (nothing pushed yet), to read its capacity.
    pub fn new(playback: Gd<AudioStreamGeneratorPlayback>, rate: u32) -> Self {
        let capacity = playback.get_frames_available().max(0) as usize;
        Self { playback, capacity, rate }
    }

    /// Frames waiting to be played.
    pub fn queued(&self) -> usize {
        self.capacity.saturating_sub(self.room())
    }

    pub fn queued_ms(&self) -> f32 {
        self.queued() as f32 * 1000.0 / self.rate as f32
    }

    /// Frames that can be pushed now.
    pub fn room(&self) -> usize {
        self.playback.get_frames_available().max(0) as usize
    }

    /// Pushes up to [`Self::room`] samples; returns how many went in.
    pub fn push(&mut self, samples: impl Iterator<Item = f32>) -> usize {
        let frames: PackedVector2Array = samples.take(self.room()).map(|s| Vector2::new(s, s)).collect();
        let n = frames.len();
        if n > 0 {
            self.playback.push_buffer(&frames);
        }
        n
    }
}

/// Level and pitch of audio passing through, for meters and tests.
#[derive(Default)]
pub struct Meter {
    pub rms: f32,
    pub frames: u64,
    crossings: u64,
    crossing_frames: u64,
    last: f32,
    settle_frames: u64,
}

impl Meter {
    /// Skips the first `settle_frames` when measuring frequency.
    pub fn new(settle_frames: u64) -> Self {
        Self { settle_frames, ..Default::default() }
    }

    pub fn add(&mut self, samples: &[f32]) {
        self.frames += samples.len() as u64;
        if !samples.is_empty() {
            self.rms = smooth(self.rms, rms(samples), 0.2);
        }
        if self.frames < self.settle_frames {
            return;
        }
        for &s in samples {
            if self.last < 0.0 && s >= 0.0 {
                self.crossings += 1;
            }
            self.last = s;
        }
        self.crossing_frames += samples.len() as u64;
    }

    /// Frequency from rising zero crossings, 0 before any audio.
    pub fn hz(&self, rate: u32) -> f32 {
        if self.crossing_frames == 0 {
            return 0.0;
        }
        self.crossings as f32 * rate as f32 / self.crossing_frames as f32
    }
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
}

pub fn smooth(old: f32, new: f32, k: f32) -> f32 {
    old + (new - old) * k
}
