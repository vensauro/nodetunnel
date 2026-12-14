//! Voice for a `NodeTunnelPeer`: sends this player's microphone to the
//! room, and keeps a jitter buffer for every other player who talks.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use godot::builtin::{StringName, VarDictionary};
use godot::classes::{AudioServer, Engine, Node, SceneTree};
use godot::global::godot_error;
use godot::obj::Singleton;
use nodetunnel_voice::{EncoderConfig, GateConfig, Outgoing, SendStats, TransmitMode, VoiceReceiver, VoiceSender};

use crate::relay_client::client::RelayClient;
use crate::voice_io::{smooth, MicInput, TONE_HZ};

/// A player counts as talking until this long after their last packet.
/// Senders stop sending in pauses, so this is also how a pause is noticed.
const TALK_HOLD: Duration = Duration::from_millis(250);
/// After the microphone failed to open, how long before trying again. Only
/// the first failure is logged.
const MIC_RETRY: Duration = Duration::from_secs(5);

/// What the game set on the peer, read on every poll.
pub struct VoiceSettings {
    pub enabled: bool,
    pub test_tone: bool,
    pub bitrate: i32,
    pub mode: TransmitMode,
    pub transmit: bool,
    pub activity_threshold: f32,
}

struct Sender {
    mic: MicInput,
    voice: VoiceSender,
    test_tone: bool,
    bitrate: i32,
    input: Vec<f32>,
    out: Vec<Outgoing>,
    last_read: Instant,
}

#[derive(Default)]
pub struct PeerVoice {
    sender: Option<Sender>,
    /// Next frame number, kept while the microphone is closed so receivers
    /// never see numbers go backwards.
    seq: u16,
    /// Counters of senders already closed.
    closed_stats: SendStats,
    started: Option<Instant>,
    input_rms: f32,
    receivers: HashMap<i32, VoiceReceiver>,
    /// When each player's last voice packet arrived.
    last_heard: HashMap<i32, Instant>,
    /// Players currently talking, this player included.
    talking: HashSet<i32>,
    /// Talking changes not yet announced: (player, talking).
    changes: Vec<(i32, bool)>,
    /// When opening the microphone last failed, while it keeps failing, and
    /// whether that was for the test tone.
    mic_failed: Option<(Instant, bool)>,
}

impl PeerVoice {
    /// Opens or closes the microphone to match `settings`, and sends what it
    /// recorded since the last call. Only sends while `in_room`. `me` is this
    /// player's ID, for the talking signals.
    pub fn update(&mut self, settings: &VoiceSettings, in_room: bool, me: i32, relay: &mut RelayClient) {
        let wanted = settings.enabled && in_room;
        let stale = self
            .sender
            .as_ref()
            .is_some_and(|s| s.test_tone != settings.test_tone || s.bitrate != settings.bitrate);
        if !wanted || stale {
            self.close_sender();
        }
        // Turning voice off and on, joining a room or switching to the tone
        // tries the microphone again right away.
        if !wanted || self.mic_failed.is_some_and(|(_, tone)| tone != settings.test_tone) {
            self.mic_failed = None;
        }
        let retry_due = self.mic_failed.is_none_or(|(at, _)| at.elapsed() >= MIC_RETRY);
        if wanted && self.sender.is_none() && retry_due {
            self.sender = open_sender(settings, self.seq, self.mic_failed.is_none());
            self.mic_failed = if self.sender.is_some() { None } else { Some((Instant::now(), settings.test_tone)) };
            if self.sender.is_some() && self.started.is_none() {
                self.started = Some(Instant::now());
            }
        }

        if let Some(sender) = self.sender.as_mut() {
            let gate = &mut sender.voice.gate;
            gate.config.mode = settings.mode;
            gate.config.threshold = settings.activity_threshold.max(0.0);
            gate.transmit = settings.transmit;

            let now = Instant::now();
            let delta = now.duration_since(sender.last_read).as_secs_f64();
            sender.last_read = now;
            sender.input.clear();
            sender.out.clear();
            sender.mic.read(delta, &mut sender.input);
            if let Err(e) = sender.voice.push(&sender.input, &mut sender.out) {
                godot_error!("[NodeTunnel] Voice encoder error: {}", e);
            }
            self.input_rms = smooth(self.input_rms, sender.voice.gate.level(), 0.2);
            for packet in sender.out.drain(..) {
                if let Err(e) = relay.send_voice(packet.seq, packet.opus) {
                    godot_error!("[NodeTunnel] Failed to send voice: {}", e);
                }
            }
        }

        let me_talking = self.sender.as_ref().is_some_and(|s| s.voice.is_transmitting());
        self.set_talking(me, me_talking);
        let now = Instant::now();
        let quiet: Vec<i32> = self
            .last_heard
            .iter()
            .filter(|(_, at)| now.duration_since(**at) > TALK_HOLD)
            .map(|(&id, _)| id)
            .collect();
        for id in quiet {
            self.last_heard.remove(&id);
            self.set_talking(id, false);
        }
    }

    fn close_sender(&mut self) {
        if let Some(sender) = self.sender.take() {
            sender.mic.close();
            self.seq = sender.voice.next_seq();
            let s = sender.voice.stats();
            let c = &mut self.closed_stats;
            c.frames += s.frames;
            c.sent += s.sent;
            c.gated += s.gated;
            c.silent += s.silent;
            c.bytes += s.bytes;
        }
    }

    fn set_talking(&mut self, id: i32, on: bool) {
        let changed = if on { self.talking.insert(id) } else { self.talking.remove(&id) };
        if changed {
            self.changes.push((id, on));
        }
    }

    /// Talking changes since the last call, oldest first.
    pub fn take_talking_changes(&mut self) -> Vec<(i32, bool)> {
        std::mem::take(&mut self.changes)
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
        let now = Instant::now();
        receiver.push(seq, opus, now);
        self.last_heard.insert(speaker, now);
        self.set_talking(speaker, true);
    }

    pub fn peer_left(&mut self, peer_id: i32) {
        self.receivers.remove(&peer_id);
        self.last_heard.remove(&peer_id);
        self.set_talking(peer_id, false);
    }

    /// Closes the microphone and forgets every speaker.
    pub fn clear(&mut self) {
        self.close_sender();
        self.receivers.clear();
        self.last_heard.clear();
        let mut ids: Vec<i32> = self.talking.iter().copied().collect();
        ids.sort();
        for id in ids {
            self.set_talking(id, false);
        }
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

    /// True while `peer_id` is talking: packets from them are arriving, or,
    /// for this player, the microphone is being sent.
    pub fn is_talking(&self, peer_id: i32) -> bool {
        self.talking.contains(&peer_id)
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
        let mut s = self.closed_stats;
        if let Some(sender) = &self.sender {
            let c = sender.voice.stats();
            s.frames += c.frames;
            s.sent += c.sent;
            s.gated += c.gated;
            s.silent += c.silent;
            s.bytes += c.bytes;
        }
        let seconds = s.sent as f32 * nodetunnel_voice::FRAME_MS as f32 / 1000.0;
        d.set("sending", self.sender.is_some());
        d.set("transmitting", self.sender.as_ref().is_some_and(|s| s.voice.is_transmitting()));
        d.set("source", self.sender.as_ref().map_or("", |s| s.mic.label()));
        d.set("frames", s.frames as i64);
        d.set("sent", s.sent as i64);
        d.set("gated", s.gated as i64);
        d.set("skipped_silent", s.silent as i64);
        // While transmitting: idle time doesn't lower it.
        d.set("kbps", if seconds > 0.0 { s.bytes as f32 * 8.0 / seconds / 1000.0 } else { 0.0 });
        d.set("input_level", self.input_rms);
        d.set("noise_floor", self.sender.as_ref().map_or(0.0, |s| s.voice.gate.noise_floor()));
        let mut speakers = VarDictionary::new();
        for &peer in self.receivers.keys() {
            speakers.set(peer, &self.receiver_stats(peer));
        }
        d.set("speakers", &speakers);
        d
    }
}

fn open_sender(settings: &VoiceSettings, first_seq: u16, report: bool) -> Option<Sender> {
    // On Godot 4.5 and older the microphone needs a player node in the tree.
    let mut root = Engine::singleton()
        .get_main_loop()
        .and_then(|l| l.try_cast::<SceneTree>().ok())
        .and_then(|t| t.get_root())?
        .upcast::<Node>();
    let tone = settings.test_tone.then_some(TONE_HZ);
    let mic = MicInput::open(tone, &StringName::from("VoiceIn"), &mut root, report).ok()?;
    let config = EncoderConfig { bitrate: settings.bitrate.max(0) as u32, ..Default::default() };
    let gate = GateConfig { mode: settings.mode, ..Default::default() };
    match VoiceSender::new(mic.rate(), config, gate, first_seq) {
        Ok(voice) => Some(Sender {
            mic,
            voice,
            test_tone: settings.test_tone,
            bitrate: settings.bitrate,
            input: Vec::new(),
            out: Vec::new(),
            last_read: Instant::now(),
        }),
        Err(e) => {
            godot_error!("[NodeTunnel] Could not create the voice encoder: {}", e);
            mic.close();
            None
        }
    }
}
