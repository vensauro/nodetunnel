//! Jitter buffer for one speaker: holds frames that arrive early, late or
//! out of order, and hands them out one per 20 ms in sequence.
//!
//! The playback side drives it: each [`JitterBuffer::pull`] is one frame of
//! audio leaving the speaker, so the receiver's audio clock paces it and
//! drift between the two machines shows up as the buffer slowly filling or
//! emptying.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::FRAME_MS;

/// Frames buffered before a talk spurt starts playing, at first.
const START_TARGET: u32 = 3;
const MIN_TARGET: u32 = 2;
const MAX_TARGET: u32 = 6;
/// Buffered frames past which the oldest are dropped to cut the delay.
const MAX_FRAMES: usize = 12;
/// Missing frames in a row, with nothing newer buffered, that end a talk spurt.
const END_OF_SPURT: u32 = 5;
/// Missing frames in a row after which playback jumps to the next frame buffered.
const RESYNC_AFTER: u32 = 3;
/// Pulls without a late frame before the target shrinks by one frame (10 s).
const CALM_PULLS: u32 = 500;

/// What to play for the next 20 ms.
#[derive(Debug, PartialEq, Eq)]
pub enum Pull {
    /// Decode this packet.
    Packet(Vec<u8>),
    /// The frame was lost, but the next packet carries a lower-quality copy:
    /// decode this packet with FEC on.
    Fec(Vec<u8>),
    /// The frame was lost: let the decoder conceal it.
    Conceal,
    /// The next frame hasn't arrived and isn't overdue yet. Play nothing
    /// new now and pull again later; don't conceal.
    Wait,
    /// Nothing is playing. Output silence and pull again later.
    Idle,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct JitterStats {
    pub received: u64,
    pub played: u64,
    pub fec: u64,
    pub concealed: u64,
    /// Arrived after their turn to play.
    pub late: u64,
    /// Dropped because the buffer grew too long.
    pub overflow: u64,
    pub duplicates: u64,
}

pub struct JitterBuffer {
    packets: BTreeMap<u64, (Vec<u8>, Instant)>,
    /// Highest sequence number seen, unwrapped. Used to unwrap the next ones.
    highest: Option<u64>,
    /// When the highest frame arrived. Frames after it are due 20 ms apart.
    highest_arrival: Option<Instant>,
    /// Next frame to play; `None` while idle.
    next: Option<u64>,
    missing_run: u32,
    target: u32,
    calm_pulls: u32,
    stats: JitterStats,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            packets: BTreeMap::new(),
            highest: None,
            highest_arrival: None,
            next: None,
            missing_run: 0,
            target: START_TARGET,
            calm_pulls: 0,
            stats: JitterStats::default(),
        }
    }

    pub fn stats(&self) -> JitterStats {
        self.stats
    }

    /// Frames waiting to play.
    pub fn buffered(&self) -> usize {
        self.packets.len()
    }

    /// Frames buffered before a talk spurt starts.
    pub fn target_frames(&self) -> u32 {
        self.target
    }

    pub fn is_playing(&self) -> bool {
        self.next.is_some()
    }

    /// Adds a frame that arrived from the network.
    pub fn push(&mut self, seq: u16, packet: &[u8], now: Instant) {
        let before = self.highest;
        let seq = self.unwrap(seq);
        if before.is_none_or(|h| seq > h) {
            self.highest_arrival = Some(now);
        }
        self.stats.received += 1;
        if self.next.is_some_and(|next| seq < next) {
            self.stats.late += 1;
            self.calm_pulls = 0;
            self.target = (self.target + 1).min(MAX_TARGET);
            return;
        }
        if self.packets.contains_key(&seq) {
            self.stats.duplicates += 1;
            return;
        }
        self.packets.insert(seq, (packet.to_vec(), now));
        while self.packets.len() > MAX_FRAMES {
            self.packets.pop_first();
            self.stats.overflow += 1;
            if let (Some(next), Some((&first, _))) = (self.next, self.packets.first_key_value()) {
                self.next = Some(next.max(first));
            }
        }
    }

    /// The frame to play for the next 20 ms.
    pub fn pull(&mut self, now: Instant) -> Pull {
        let Some(next) = self.next.or_else(|| self.start(now)) else {
            return Pull::Idle;
        };

        self.calm_pulls += 1;
        if self.calm_pulls >= CALM_PULLS {
            self.calm_pulls = 0;
            self.target = (self.target - 1).max(MIN_TARGET);
        }

        if let Some((packet, _)) = self.packets.remove(&next) {
            self.next = Some(next + 1);
            self.missing_run = 0;
            self.stats.played += 1;
            return Pull::Packet(packet);
        }

        // Nothing newer has arrived either: the frame may just be in flight.
        // Wait until it is overdue (due 20 ms after the frame before it, plus
        // the buffer's target) before calling it lost.
        if self.packets.is_empty()
            && let (Some(high), Some(arrived)) = (self.highest, self.highest_arrival)
        {
            let frames_after = next.saturating_sub(high) as u32 + self.target;
            if now < arrived + Duration::from_millis((frames_after * FRAME_MS) as u64) {
                return Pull::Wait;
            }
        }

        self.missing_run += 1;
        match self.packets.first_key_value().map(|(&k, _)| k) {
            None if self.missing_run >= END_OF_SPURT => {
                self.next = None;
                self.missing_run = 0;
                return Pull::Idle;
            }
            Some(first) if first > next + 1 && self.missing_run >= RESYNC_AFTER => {
                // A long gap (the sender went quiet) and a new spurt is waiting.
                self.next = Some(first);
                self.missing_run = 0;
                return self.pull(now);
            }
            _ => {}
        }

        self.next = Some(next + 1);
        if let Some((packet, _)) = self.packets.get(&(next + 1)) {
            self.stats.fec += 1;
            Pull::Fec(packet.clone())
        } else {
            self.stats.concealed += 1;
            Pull::Conceal
        }
    }

    /// Starts a talk spurt once enough is buffered, or once the oldest frame
    /// has waited as long as that would take.
    fn start(&mut self, now: Instant) -> Option<u64> {
        let (&first, (_, arrived)) = self.packets.first_key_value()?;
        let wait = Duration::from_millis((self.target * FRAME_MS) as u64);
        if self.packets.len() >= self.target as usize || now.duration_since(*arrived) >= wait {
            self.next = Some(first);
            self.missing_run = 0;
        }
        self.next
    }

    /// Turns a 16-bit sequence number into a 64-bit one, choosing the value
    /// closest to the highest seen.
    fn unwrap(&mut self, seq: u16) -> u64 {
        const SPAN: u64 = 1 << 16;
        let value = match self.highest {
            // Start well above zero so frames just before the first stay positive.
            None => SPAN + seq as u64,
            Some(high) => {
                let base = (high & !(SPAN - 1)) | seq as u64;
                [base.wrapping_sub(SPAN), base, base + SPAN]
                    .into_iter()
                    .min_by_key(|v| v.abs_diff(high))
                    .unwrap()
            }
        };
        self.highest = Some(self.highest.map_or(value, |h| h.max(value)));
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u16) -> Vec<u8> {
        seq.to_be_bytes().to_vec()
    }

    fn seq_of(pull: &Pull) -> Option<u16> {
        match pull {
            Pull::Packet(p) | Pull::Fec(p) => Some(u16::from_be_bytes([p[0], p[1]])),
            _ => None,
        }
    }

    #[test]
    fn waits_for_the_target_then_plays_in_order() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        jb.push(11, &frame(11), t);
        jb.push(10, &frame(10), t);
        assert_eq!(jb.pull(t), Pull::Idle);
        jb.push(12, &frame(12), t);
        let order: Vec<_> = (0..3).map(|_| seq_of(&jb.pull(t)).unwrap()).collect();
        assert_eq!(order, vec![10, 11, 12]);
    }

    #[test]
    fn starts_a_short_spurt_after_waiting() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        jb.push(5, &frame(5), t);
        assert_eq!(jb.pull(t), Pull::Idle);
        assert_eq!(jb.pull(t + Duration::from_millis(60)), Pull::Packet(frame(5)));
    }

    #[test]
    fn uses_fec_from_the_next_frame_then_conceals() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in [0u16, 2, 3] {
            jb.push(s, &frame(s), t);
        }
        assert_eq!(jb.pull(t), Pull::Packet(frame(0)));
        assert_eq!(jb.pull(t), Pull::Fec(frame(2))); // 1 was lost
        assert_eq!(jb.pull(t), Pull::Packet(frame(2)));
        assert_eq!(jb.pull(t), Pull::Packet(frame(3)));
        assert_eq!(jb.pull(t), Pull::Wait); // 4 may still be in flight
        assert_eq!(jb.pull(t + Duration::from_millis(200)), Pull::Conceal); // now it's overdue
    }

    #[test]
    fn waits_for_a_frame_in_flight_instead_of_concealing_it() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in 0u16..3 {
            jb.push(s, &frame(s), t);
        }
        for _ in 0..3 {
            assert!(matches!(jb.pull(t), Pull::Packet(_)));
        }
        // The player asks for more before frame 3 is due: wait, don't conceal.
        assert_eq!(jb.pull(t + Duration::from_millis(10)), Pull::Wait);
        jb.push(3, &frame(3), t + Duration::from_millis(20));
        assert_eq!(jb.pull(t + Duration::from_millis(25)), Pull::Packet(frame(3)));
        assert_eq!(jb.stats().concealed, 0);
    }

    #[test]
    fn ends_the_spurt_when_the_sender_goes_quiet() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in 0u16..3 {
            jb.push(s, &frame(s), t);
        }
        for _ in 0..3 {
            assert!(matches!(jb.pull(t), Pull::Packet(_)));
        }
        let later = t + Duration::from_secs(1);
        let pulls: Vec<_> = (0..END_OF_SPURT).map(|_| jb.pull(later)).collect();
        assert!(pulls[..END_OF_SPURT as usize - 1].iter().all(|p| *p == Pull::Conceal));
        assert_eq!(pulls.last(), Some(&Pull::Idle));
        assert!(!jb.is_playing());
    }

    #[test]
    fn jumps_over_a_silent_gap_to_the_next_spurt() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in 0u16..3 {
            jb.push(s, &frame(s), t);
        }
        for _ in 0..3 {
            jb.pull(t);
        }
        // The sender skipped 100 silent frames, then talks again.
        for s in 103u16..106 {
            jb.push(s, &frame(s), t);
        }
        let mut played = vec![];
        for _ in 0..10 {
            if let Some(s) = seq_of(&jb.pull(t)) {
                played.push(s);
            }
        }
        assert_eq!(played, vec![103, 104, 105]);
    }

    #[test]
    fn late_frames_are_dropped_and_raise_the_target() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in [0u16, 1, 2, 4] {
            jb.push(s, &frame(s), t);
        }
        for _ in 0..4 {
            jb.pull(t); // 0, 1, 2, then 3 is concealed via FEC from 4
        }
        jb.push(3, &frame(3), t);
        assert_eq!(jb.stats().late, 1);
        assert_eq!(jb.target_frames(), START_TARGET + 1);
        assert_eq!(jb.pull(t), Pull::Packet(frame(4)));
    }

    #[test]
    fn sequence_numbers_wrap() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in [65534u16, 65535, 0, 1] {
            jb.push(s, &frame(s), t);
        }
        let order: Vec<_> = (0..4).map(|_| seq_of(&jb.pull(t)).unwrap()).collect();
        assert_eq!(order, vec![65534, 65535, 0, 1]);
    }

    #[test]
    fn overflow_drops_the_oldest() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        for s in 0u16..20 {
            jb.push(s, &frame(s), t);
        }
        assert_eq!(jb.buffered(), MAX_FRAMES);
        assert_eq!(jb.stats().overflow, 20 - MAX_FRAMES as u64);
        assert_eq!(seq_of(&jb.pull(t)), Some(8));
    }

    #[test]
    fn duplicates_are_ignored() {
        let t = Instant::now();
        let mut jb = JitterBuffer::new();
        jb.push(1, &frame(1), t);
        jb.push(1, &frame(1), t);
        assert_eq!(jb.buffered(), 1);
        assert_eq!(jb.stats().duplicates, 1);
    }
}
