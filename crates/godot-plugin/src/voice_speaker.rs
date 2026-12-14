//! Nodes that play another player's voice.

use godot::builtin::VarDictionary;
use godot::classes::{
    AudioServer, AudioStreamGeneratorPlayback, AudioStreamPlayer, AudioStreamPlayer3D, IAudioStreamPlayer,
    IAudioStreamPlayer3D, Node,
};
use godot::global::godot_error;
use godot::obj::{Base, Gd, Singleton, WithBaseField};
use godot::prelude::{godot_api, GodotClass};

use crate::node_tunnel_peer::NodeTunnelPeer;
use crate::voice_io::{make_generator, GeneratorSink, Meter};

/// Audio kept queued in the generator at first. Each game frame tops it up,
/// so it must cover a frame at 30 fps plus one 20 ms voice frame.
const QUEUE_MS: f32 = 50.0;
/// Most the queue grows to. Some audio drivers mix in large blocks, and a
/// queue shorter than a block runs dry inside every block.
const MAX_QUEUE_MS: f32 = 200.0;
/// How much the queue grows each time it runs dry mid-voice.
const QUEUE_STEP_MS: f32 = 10.0;
/// The generator's ring buffer.
const GENERATOR_BUFFER_SEC: f32 = 0.2;
/// Decoded audio skipped when measuring the frequency, while the codec settles.
const SETTLE_MS: u64 = 200;

/// Shared by the 2D and 3D speakers.
#[derive(Default)]
struct SpeakerCore {
    sink: Option<GeneratorSink>,
    buf: Vec<f32>,
    meter: Meter,
    queue_ms: f32,
    /// Voice was pushed on the last step.
    was_playing: bool,
    underruns: u64,
}

impl SpeakerCore {
    fn started(&mut self, playback: Option<Gd<AudioStreamGeneratorPlayback>>, rate: u32) {
        match playback {
            Some(p) => {
                self.sink = Some(GeneratorSink::new(p, rate));
                self.meter = Meter::new(SETTLE_MS * rate as u64 / 1000);
                // Start above the driver's own buffer, when it reports one.
                let driver_ms = AudioServer::singleton().get_output_latency() as f32 * 1000.0;
                self.queue_ms = (driver_ms + 20.0).clamp(QUEUE_MS, MAX_QUEUE_MS);
            }
            None => godot_error!("[NodeTunnel] Voice speaker could not get its generator playback"),
        }
    }

    /// Tops up the generator with the player's voice.
    fn step(&mut self, node: &Gd<Node>, peer_id: i32) {
        let Some(sink) = self.sink.as_mut() else { return };
        let Some(mut peer) = find_peer(node) else { return };
        let mut peer = peer.bind_mut();
        if self.was_playing && sink.queued() == 0 {
            self.underruns += 1;
            self.queue_ms = (self.queue_ms + QUEUE_STEP_MS).min(MAX_QUEUE_MS);
        }
        let mut pushed = false;
        while sink.queued_ms() < self.queue_ms {
            self.buf.clear();
            if !peer.pull_voice(peer_id, &mut self.buf) {
                break;
            }
            self.meter.add(&self.buf);
            sink.push(self.buf.iter().copied());
            pushed = true;
        }
        self.was_playing = pushed || (self.was_playing && sink.queued() > 0);
    }

    fn stats(&self, node: &Gd<Node>, peer_id: i32) -> VarDictionary {
        let mut d = find_peer(node).map_or_else(VarDictionary::new, |p| p.bind().voice_receiver_stats(peer_id));
        if let Some(sink) = &self.sink {
            d.set("queued_ms", sink.queued_ms());
            d.set("queue_target_ms", self.queue_ms);
            d.set("underruns", self.underruns as i64);
            d.set("output_level", self.meter.rms);
            d.set("output_hz", self.meter.hz(sink.rate));
            d.set("decoded_ms", self.meter.frames as f32 * 1000.0 / sink.rate as f32);
        }
        d
    }
}

/// The scene's [NodeTunnelPeer], if it is the multiplayer peer.
fn find_peer(node: &Gd<Node>) -> Option<Gd<NodeTunnelPeer>> {
    node.get_multiplayer()?.get_multiplayer_peer()?.try_cast::<NodeTunnelPeer>().ok()
}

/// Plays another player's voice, without position. Set [member peer_id] to
/// their peer ID. Put effects on its bus to change how they sound.
///
/// The voice comes from [member NodeTunnelPeer.voice_enabled] on their side,
/// through the scene's [NodeTunnelPeer]. The stream is set up on ready, so
/// leave [member AudioStreamPlayer.stream] empty.
#[derive(GodotClass)]
#[class(init, base=AudioStreamPlayer)]
pub struct NodeTunnelVoiceSpeaker {
    /// The peer whose voice this plays.
    #[export]
    peer_id: i32,
    core: SpeakerCore,
    base: Base<AudioStreamPlayer>,
}

#[godot_api]
impl IAudioStreamPlayer for NodeTunnelVoiceSpeaker {
    fn ready(&mut self) {
        let (generator, rate) = make_generator(GENERATOR_BUFFER_SEC);
        let mut base = self.base_mut();
        base.set_stream(&generator);
        base.play();
        let playback = base.get_stream_playback().and_then(|p| p.try_cast().ok());
        drop(base);
        self.core.started(playback, rate);
    }

    fn process(&mut self, _delta: f64) {
        let node = self.base().clone().upcast::<Node>();
        self.core.step(&node, self.peer_id);
    }
}

#[godot_api]
impl NodeTunnelVoiceSpeaker {
    /// True while this player's voice is playing.
    #[func]
    fn is_talking(&self) -> bool {
        let node = self.base().clone().upcast::<Node>();
        find_peer(&node).is_some_and(|p| p.bind().is_peer_talking(self.peer_id))
    }

    /// The jitter buffer's counters (see [method NodeTunnelPeer.get_voice_stats]),
    /// plus [code]queued_ms[/code], [code]output_level[/code] and
    /// [code]output_hz[/code] for what this speaker played.
    #[func]
    fn get_stats(&self) -> VarDictionary {
        let node = self.base().clone().upcast::<Node>();
        self.core.stats(&node, self.peer_id)
    }
}

/// Plays another player's voice from a point in 3D: put it on their
/// character's head and set [member peer_id] to their peer ID. Distance,
/// panning and Doppler come from [AudioStreamPlayer3D]; put effects on its
/// bus to change how they sound.
///
/// ```gdscript
/// # In the player scene, for remote players:
/// $Head/NodeTunnelVoiceSpeaker3D.peer_id = player_peer_id
/// ```
#[derive(GodotClass)]
#[class(init, base=AudioStreamPlayer3D)]
pub struct NodeTunnelVoiceSpeaker3D {
    /// The peer whose voice this plays.
    #[export]
    peer_id: i32,
    core: SpeakerCore,
    base: Base<AudioStreamPlayer3D>,
}

#[godot_api]
impl IAudioStreamPlayer3D for NodeTunnelVoiceSpeaker3D {
    fn ready(&mut self) {
        let (generator, rate) = make_generator(GENERATOR_BUFFER_SEC);
        let mut base = self.base_mut();
        base.set_stream(&generator);
        base.play();
        let playback = base.get_stream_playback().and_then(|p| p.try_cast().ok());
        drop(base);
        self.core.started(playback, rate);
    }

    fn process(&mut self, _delta: f64) {
        let node = self.base().clone().upcast::<Node>();
        self.core.step(&node, self.peer_id);
    }
}

#[godot_api]
impl NodeTunnelVoiceSpeaker3D {
    /// True while this player's voice is playing.
    #[func]
    fn is_talking(&self) -> bool {
        let node = self.base().clone().upcast::<Node>();
        find_peer(&node).is_some_and(|p| p.bind().is_peer_talking(self.peer_id))
    }

    /// The jitter buffer's counters (see [method NodeTunnelPeer.get_voice_stats]),
    /// plus [code]queued_ms[/code], [code]output_level[/code] and
    /// [code]output_hz[/code] for what this speaker played.
    #[func]
    fn get_stats(&self) -> VarDictionary {
        let node = self.base().clone().upcast::<Node>();
        self.core.stats(&node, self.peer_id)
    }
}
