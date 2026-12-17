//! Decides, frame by frame, whether the microphone is sent: always, while
//! the player speaks (voice activity), or while the game says so (push to
//! talk). Policy such as which key to hold stays in the game.

use crate::FRAME_MS;

/// When the microphone is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransmitMode {
    /// Every frame. Opus still skips silence it recognizes (DTX).
    Always,
    /// While the input is louder than the threshold and the background noise.
    Activity,
    /// While the game sets `transmit`, for push to talk.
    Manual,
}

#[derive(Debug, Clone, Copy)]
pub struct GateConfig {
    pub mode: TransmitMode,
    /// Activity mode: the quietest level that counts as speech, as RMS of a
    /// 20 ms frame (full scale is 1.0).
    pub threshold: f32,
    /// Activity mode: speech must also be this many times louder than the
    /// background noise, which the gate keeps measuring.
    pub above_noise: f32,
    /// Activity mode: keeps sending this long after the last loud frame, so
    /// pauses between words don't cut.
    pub hangover_ms: u32,
    /// Manual mode: keeps sending this long after `transmit` turns off, so a
    /// key released on the last syllable doesn't cut it.
    pub release_ms: u32,
    /// Frames from just before the gate opens, sent with the first one, so
    /// the start of a word isn't lost while the gate decides.
    pub preroll_frames: usize,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            mode: TransmitMode::Activity,
            threshold: 0.01,
            above_noise: 3.0,
            hangover_ms: 300,
            release_ms: 200,
            preroll_frames: 2,
        }
    }
}

/// What to do with one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateStep {
    /// Not sent.
    Closed,
    /// The first frame sent: send the pre-roll before it.
    Opening,
    /// Sent.
    Open,
    /// The last frame sent: fade it out so the cut doesn't click.
    Closing,
}

impl GateStep {
    pub fn sends(self) -> bool {
        self != GateStep::Closed
    }
}

/// Starting guess for the background noise, before any frame was measured.
const START_NOISE: f32 = 0.002;
/// How fast the noise estimate falls to a quieter frame, per frame.
const NOISE_FALL: f32 = 0.2;
/// How fast it rises to a louder one, per frame, while nothing is sent:
/// ~5 s to follow a fan turned on.
const NOISE_RISE: f32 = 0.004;
/// The same while sending, much slower, so long speech isn't learned as
/// noise. A loud fan that opened the gate is still learned, in ~15 s.
const NOISE_RISE_SENDING: f32 = 0.0005;

pub struct TransmitGate {
    pub config: GateConfig,
    /// Set by the game in manual mode.
    pub transmit: bool,
    open: bool,
    /// Frames left to send after the reason to send ended.
    tail: u32,
    noise: f32,
    level: f32,
}

impl TransmitGate {
    pub fn new(config: GateConfig) -> Self {
        Self { config, transmit: false, open: false, tail: 0, noise: START_NOISE, level: 0.0 }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// RMS of the last frame.
    pub fn level(&self) -> f32 {
        self.level
    }

    /// Estimated background noise, as RMS.
    pub fn noise_floor(&self) -> f32 {
        self.noise
    }

    /// Decides for one 20 ms frame with the given RMS.
    pub fn step(&mut self, rms: f32) -> GateStep {
        self.level = rms;
        let rate = match (rms < self.noise, self.open) {
            (true, _) => NOISE_FALL,
            (false, false) => NOISE_RISE,
            (false, true) => NOISE_RISE_SENDING,
        };
        self.noise += (rms - self.noise) * rate;

        let c = &self.config;
        let (wanted, tail_ms) = match c.mode {
            TransmitMode::Always => (true, 0),
            TransmitMode::Manual => (self.transmit, c.release_ms),
            TransmitMode::Activity => (rms >= c.threshold.max(self.noise * c.above_noise), c.hangover_ms),
        };
        if wanted {
            self.tail = tail_ms / FRAME_MS;
        }
        let sending = wanted || self.tail > 0;
        if !wanted && self.tail > 0 {
            self.tail -= 1;
        }

        let step = match (self.open, sending) {
            (false, true) => GateStep::Opening,
            (true, true) if !wanted && self.tail == 0 => GateStep::Closing,
            (true, true) => GateStep::Open,
            (true, false) => GateStep::Closing,
            (false, false) => GateStep::Closed,
        };
        self.open = matches!(step, GateStep::Opening | GateStep::Open);
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(mode: TransmitMode) -> TransmitGate {
        TransmitGate::new(GateConfig { mode, ..Default::default() })
    }

    fn run(g: &mut TransmitGate, levels: &[f32]) -> Vec<GateStep> {
        levels.iter().map(|&l| g.step(l)).collect()
    }

    #[test]
    fn always_sends_every_frame() {
        let mut g = gate(TransmitMode::Always);
        let steps = run(&mut g, &[0.0, 0.0, 0.5, 0.0]);
        assert_eq!(steps, [GateStep::Opening, GateStep::Open, GateStep::Open, GateStep::Open]);
    }

    #[test]
    fn activity_opens_on_speech_and_holds_through_pauses() {
        let mut g = gate(TransmitMode::Activity);
        let quiet = 0.001;
        assert_eq!(run(&mut g, &[quiet; 50]), [GateStep::Closed; 50]);
        assert_eq!(g.step(0.1), GateStep::Opening);
        // A 200 ms pause between words is inside the 300 ms hangover.
        let pause = run(&mut g, &[quiet; 10]);
        assert!(pause.iter().all(|&s| s == GateStep::Open), "{pause:?}");
        assert_eq!(g.step(0.1), GateStep::Open);
        // Then silence: 15 more frames (300 ms), the last one fading out.
        let end = run(&mut g, &[quiet; 20]);
        assert_eq!(end.iter().filter(|s| s.sends()).count(), 15, "{end:?}");
        assert_eq!(end[14], GateStep::Closing);
        assert_eq!(end[15], GateStep::Closed);
    }

    #[test]
    fn activity_learns_steady_noise_and_ignores_it() {
        let mut g = gate(TransmitMode::Activity);
        // A fan at 0.02, above the 0.01 threshold: opens at first...
        let fan = run(&mut g, &[0.02; 1500]);
        assert!(fan[0].sends());
        // ...but after a while it's background, and the gate closes.
        assert!(fan[1000..].iter().all(|&s| s == GateStep::Closed));
        assert!((0.015..0.025).contains(&g.noise_floor()), "{}", g.noise_floor());
        // Speech over the fan still opens it.
        assert_eq!(g.step(0.15), GateStep::Opening);
    }

    #[test]
    fn long_speech_is_not_learned_as_noise() {
        let mut g = gate(TransmitMode::Activity);
        run(&mut g, &[0.001; 50]);
        // 10 s of steady loud input, like the test tone.
        let talk = run(&mut g, &[0.2; 500]);
        assert!(talk.iter().all(|s| s.sends()));
    }

    #[test]
    fn manual_follows_transmit_with_a_short_release() {
        let mut g = gate(TransmitMode::Manual);
        assert_eq!(g.step(0.5), GateStep::Closed); // loud, but the key is up
        g.transmit = true;
        assert_eq!(g.step(0.0), GateStep::Opening);
        assert_eq!(g.step(0.0), GateStep::Open);
        g.transmit = false;
        // 200 ms more, then closed.
        let release = run(&mut g, &[0.0; 12]);
        assert_eq!(release.iter().filter(|s| s.sends()).count(), 10, "{release:?}");
        assert_eq!(release[9], GateStep::Closing);
    }

    #[test]
    fn closing_right_after_opening_still_fades() {
        let mut g = TransmitGate::new(GateConfig { mode: TransmitMode::Manual, release_ms: 0, ..Default::default() });
        g.transmit = true;
        assert_eq!(g.step(0.0), GateStep::Opening);
        g.transmit = false;
        assert_eq!(g.step(0.0), GateStep::Closing);
        assert_eq!(g.step(0.0), GateStep::Closed);
    }
}
