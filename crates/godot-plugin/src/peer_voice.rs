//! Voice for a `NodeTunnelPeer`: sends this player's microphone to the
//! room, and keeps a jitter buffer for every other player who talks.

use std::collections::HashMap;
use std::time::Instant;

use godot::builtin::{StringName, VarDictionary};
use godot::classes::{AudioServer, Engine, Node, SceneTree};
use godot::global::godot_error;
use godot::obj::Singleton;
use nodetunnel_voice::{is_dtx, EncoderConfig, VoiceEncoder, VoiceReceiver};

use crate::relay_client::client::RelayClient;
use crate::voice_io::{rms, smooth, MicInput, TONE_HZ};

/// What the game set on the peer, read on every poll.
pub struct VoiceSettings {
    pub enabled: bool,
    pub test_tone: bool,
    pub bitrate: i32,
}

struct Sender {
    mic: MicInput,
    encoder: VoiceEncoder,
    test_tone: bool,
    bitrate: i32,
    input: Vec<f32>,
    last_read: Instant,
}

#[derive(Default)]
struct SendStats {
    started: Option<Instant>,
    frames: u64,
    sent: u64,
    skipped_silent: u64,
    bytes: u64,
    input_rms: f32,
}

#[derive(Default)]
pub struct PeerVoice {
    sender: Option<Sender>,
    /// Next frame number. Kept when the microphone reopens, so receivers
    /// never see numbers go backwards.
    seq: u16,
    receivers: HashMap<i32, VoiceReceiver>,
    stats: SendStats,
}

impl PeerVoice {
    /// Opens or closes the microphone to match `settings`, and sends what it
    /// recorded since the last call. Only sends while `in_room`.
    pub fn update(&mut self, settings: &VoiceSettings, in_room: bool, relay: &mut RelayClient) {
        let wanted = settings.enabled && in_room;
        let stale = self
            .sender
            .as_ref()
            .is_some_and(|s| s.test_tone != settings.test_tone || s.bitrate != settings.bitrate);
        if !wanted || stale {
            if let Some(sender) = self.sender.take() {
                sender.mic.close();
            }
        }
        if wanted && self.sender.is_none() {
            self.sender = open_sender(settings);
            if self.sender.is_some() && self.stats.started.is_none() {
                self.stats.started = Some(Instant::now());
            }
        }
        let Some(sender) = self.sender.as_mut() else { return };

        let now = Instant::now();
        let delta = now.duration_since(sender.last_read).as_secs_f64();
        sender.last_read = now;
        sender.input.clear();
        sender.mic.read(delta, &mut sender.input);
        self.stats.input_rms = smooth(self.stats.input_rms, rms(&sender.input), 0.2);

        let mut frames = Vec::new();
        let Sender { encoder, input, .. } = sender;
        let seq = &mut self.seq;
        let encoded = encoder.push(input, |packet| {
            // Every frame takes a number, sent or not, so receivers can tell
            // a silent gap from a lost packet.
            let this = *seq;
            *seq = seq.wrapping_add(1);
            if !is_dtx(packet) {
                frames.push((this, packet.to_vec()));
            } else {
                frames.push((this, Vec::new()));
            }
        });
        if let Err(e) = encoded {
            godot_error!("[NodeTunnel] Voice encoder error: {}", e);
        }
        for (seq, opus) in frames {
            self.stats.frames += 1;
            if opus.is_empty() {
                self.stats.skipped_silent += 1;
                continue;
            }
            self.stats.bytes += opus.len() as u64;
            match relay.send_voice(seq, opus) {
                Ok(()) => self.stats.sent += 1,
                Err(e) => godot_error!("[NodeTunnel] Failed to send voice: {}", e),
            }
        }
    }

    pub fn receive(&mut self, speaker: i32, seq: u16, opus: &[u8]) {
        let receiver = match self.receivers.get_mut(&speaker) {
            Some(r) => r,
            None => {
                let rate = AudioServer::singleton().get_mix_rate().round() as u32;
                match VoiceReceiver::new(rate) {
                    Ok(r) => self.receivers.entry(speaker).or_insert(r),
                    Err(e) => {
                        godot_error!("[NodeTunnel] Could not create a voice decoder: {}", e);
                        return;
                    }
                }
            }
        };
        receiver.push(seq, opus, Instant::now());
    }

    pub fn peer_left(&mut self, peer_id: i32) {
        self.receivers.remove(&peer_id);
    }

    /// Closes the microphone and forgets every speaker.
    pub fn clear(&mut self) {
        if let Some(sender) = self.sender.take() {
            sender.mic.close();
        }
        self.receivers.clear();
    }

    /// Decodes the next 20 ms from `peer_id` into `out`. False while that
    /// player isn't talking.
    pub fn pull(&mut self, peer_id: i32, out: &mut Vec<f32>) -> bool {
        let Some(receiver) = self.receivers.get_mut(&peer_id) else { return false };
        match receiver.pull(out, Instant::now()) {
            Ok(playing) => playing,
            Err(e) => {
                godot_error!("[NodeTunnel] Voice decoder error: {}", e);
                false
            }
        }
    }

    pub fn is_talking(&self, peer_id: i32) -> bool {
        self.receivers.get(&peer_id).is_some_and(|r| r.is_playing())
    }

    pub fn receiver_stats(&self, peer_id: i32) -> VarDictionary {
        let mut d = VarDictionary::new();
        let Some(r) = self.receivers.get(&peer_id) else { return d };
        let s = r.stats();
        d.set("received", s.received as i64);
        d.set("played", s.played as i64);
        d.set("fec", s.fec as i64);
        d.set("concealed", s.concealed as i64);
        d.set("late", s.late as i64);
        d.set("overflow", s.overflow as i64);
        d.set("buffered_ms", (r.buffered_frames() as u32 * nodetunnel_voice::FRAME_MS) as f32);
        d.set("target_ms", (r.target_frames() * nodetunnel_voice::FRAME_MS) as f32);
        d.set("talking", r.is_playing());
        d
    }

    pub fn stats(&self) -> VarDictionary {
        let mut d = VarDictionary::new();
        let s = &self.stats;
        let seconds = s.frames as f32 * nodetunnel_voice::FRAME_MS as f32 / 1000.0;
        d.set("sending", self.sender.is_some());
        d.set("source", self.sender.as_ref().map_or("", |s| s.mic.label()));
        d.set("frames", s.frames as i64);
        d.set("sent", s.sent as i64);
        d.set("skipped_silent", s.skipped_silent as i64);
        d.set("kbps", if seconds > 0.0 { s.bytes as f32 * 8.0 / seconds / 1000.0 } else { 0.0 });
        d.set("input_level", s.input_rms);
        let mut speakers = VarDictionary::new();
        for &peer in self.receivers.keys() {
            speakers.set(peer, &self.receiver_stats(peer));
        }
        d.set("speakers", &speakers);
        d
    }
}

fn open_sender(settings: &VoiceSettings) -> Option<Sender> {
    // On Godot 4.5 and older the microphone needs a player node in the tree.
    let mut root = Engine::singleton()
        .get_main_loop()
        .and_then(|l| l.try_cast::<SceneTree>().ok())
        .and_then(|t| t.get_root())?
        .upcast::<Node>();
    let tone = settings.test_tone.then_some(TONE_HZ);
    let mic = MicInput::open(tone, &StringName::from("VoiceIn"), &mut root).ok()?;
    let config = EncoderConfig { bitrate: settings.bitrate.max(0) as u32, ..Default::default() };
    match VoiceEncoder::new(mic.rate(), config) {
        Ok(encoder) => Some(Sender {
            mic,
            encoder,
            test_tone: settings.test_tone,
            bitrate: settings.bitrate,
            input: Vec::new(),
            last_read: Instant::now(),
        }),
        Err(e) => {
            godot_error!("[NodeTunnel] Could not create the voice encoder: {}", e);
            mic.close();
            None
        }
    }
}
