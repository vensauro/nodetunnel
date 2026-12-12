use crate::limits::{BandwidthLimiter, MAX_TRAFFIC_VIOLATIONS, TrafficLimits};
use nodetunnel_protocol::secure::{SecureSession, SEALED_OVERHEAD};
use paperudp::channel::Channel;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tracing::warn;

const MAX_RESEND_ROUNDS: u32 = 20;

const MAX_SESSIONS: usize = 8192;

pub const SESSION_LIMIT_REASON: &str = "Session limit reached";
const TIMED_OUT_REASON: &str = "Connection timed out due being idle";

/// How long a closed session keeps resending what the client has not acked,
/// e.g. the `ForceDisconnect` that closed it.
pub const CLOSING_GRACE: Duration = Duration::from_secs(3);

pub struct ClientSession {
    pub id: u64,
    pub addr: SocketAddr,
    pub channel: Channel,
    /// Set on encrypted connections, which take and send nothing else.
    pub(crate) secure: Option<SecureSession>,
    pub last_heard_from: Instant,

    pub(crate) traffic: BandwidthLimiter,
    pub(crate) bytes_sent_total: u64,
    /// Reliable sends refused by the rate limit.
    pub(crate) traffic_violations: u32,
    created: Instant,

    /// Consecutive resends without the channel clearing.
    resend_rounds: u32,
    last_resend_at: Option<Instant>,

    /// When the relay closed the session. A closing session belongs to no
    /// client: it only resends and takes acks, until `reap_closing` removes it.
    closing_since: Option<Instant>,
    /// Closing, and the client has acked everything.
    drained: bool,
}

impl ClientSession {
    /// The datagram to send for a paperudp packet.
    pub(crate) fn seal(&mut self, packet: Vec<u8>) -> Vec<u8> {
        match &mut self.secure {
            Some(secure) => secure.seal(&packet),
            None => packet,
        }
    }

    /// Bytes `seal` adds.
    pub(crate) fn seal_overhead(&self) -> u64 {
        if self.secure.is_some() { SEALED_OVERHEAD as u64 } else { 0 }
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing_since.is_some()
    }

    fn resend_budget_spent(&self) -> bool {
        self.resend_rounds > MAX_RESEND_ROUNDS
    }

    fn traffic_budget_spent(&self, limits: &TrafficLimits, now: Instant) -> bool {
        self.bytes_sent_total > limits.max_session_bytes
            || now.duration_since(self.created) > limits.max_session_duration
            || self.traffic_violations > MAX_TRAFFIC_VIOLATIONS
    }
}

pub struct ConnectionManager {
    id_to_session: HashMap<u64, ClientSession>,
    addr_to_id: HashMap<SocketAddr, u64>,
    next_client_id: u64,
    limits: TrafficLimits,
}

impl ConnectionManager {
    pub fn new(limits: TrafficLimits) -> Self {
        Self {
            id_to_session: HashMap::new(),
            addr_to_id: HashMap::new(),
            next_client_id: 1,
            limits,
        }
    }

    /// Returns the session and whether it was just created. `None` at the session cap.
    pub fn get_or_create(&mut self, addr: SocketAddr) -> Option<(&mut ClientSession, bool)> {
        if let Some(id) = self.addr_to_id.get(&addr) {
            // TODO: get rid of expect
            let s = self
                .id_to_session
                .get_mut(id)
                .expect("session exists in both maps");
            return Some((s, false));
        }

        if self.is_full() {
            warn!(
                "refusing a session for {}: at the {} session cap",
                addr, MAX_SESSIONS
            );
            return None;
        }

        Some((self.create_session(addr), true))
    }

    pub fn is_full(&self) -> bool {
        self.id_to_session.len() >= MAX_SESSIONS
    }

    pub fn get_by_addr(&mut self, addr: SocketAddr) -> Option<&mut ClientSession> {
        self.id_to_session.get_mut(self.addr_to_id.get(&addr)?)
    }

    pub fn create_session(&mut self, addr: SocketAddr) -> &mut ClientSession {
        let id = self.next_client_id;
        self.next_client_id += 1;

        let now = Instant::now();
        let session = ClientSession {
            id,
            addr,
            channel: Channel::new(),
            secure: None,
            last_heard_from: now,
            traffic: BandwidthLimiter::per_second(
                self.limits.client_bytes_per_sec,
                self.limits.interval,
                now,
            ),
            bytes_sent_total: 0,
            traffic_violations: 0,
            created: now,
            resend_rounds: 0,
            last_resend_at: None,
            closing_since: None,
            drained: false,
        };

        self.id_to_session.insert(id, session);
        self.addr_to_id.insert(addr, id);

        self.id_to_session.get_mut(&id).expect("session exists")
    }

    /// Lowers one client's egress rate, e.g. from its ticket's limits.
    /// Never raises it above the relay's own per-client limit.
    pub fn set_client_rate(&mut self, id: u64, bytes_per_sec: u64) {
        let rate = bytes_per_sec.clamp(1, self.limits.client_bytes_per_sec);
        if let Some(session) = self.id_to_session.get_mut(&id) {
            session.traffic = BandwidthLimiter::per_second(rate, self.limits.interval, Instant::now());
        }
    }

    pub fn get_by_id(&mut self, id: &u64) -> Option<&mut ClientSession> {
        self.id_to_session.get_mut(id)
    }

    pub fn get_resends(&mut self, interval: Duration) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        let now = Instant::now();

        for session in self.id_to_session.values_mut() {
            // Otherwise a spoofed address turns the relay into a flood.
            if session.resend_budget_spent() {
                continue;
            }

            let packets = session.channel.collect_resends(interval);

            if packets.is_empty() {
                // Runs more often than `interval`; an empty round may not mean clear.
                if session
                    .last_resend_at
                    .is_none_or(|t| now.duration_since(t) > interval)
                {
                    session.resend_rounds = 0;
                    // Nothing is sent after closing, so once the last send is
                    // older than `interval` too, an empty round means all acked.
                    if session.closing_since.is_some_and(|t| now.duration_since(t) > interval) {
                        session.drained = true;
                    }
                }
                continue;
            }

            session.last_resend_at = Some(now);
            session.resend_rounds += 1;

            for pkt in packets {
                out.push((session.addr, session.seal(pkt)));
            }
        }

        out
    }

    /// Finds idle and over-budget sessions, with the reason to give each client.
    /// Sessions stay registered so the server loop can still send that reason.
    pub fn expired_sessions(&mut self, timeout: Duration) -> Vec<(u64, &'static str)> {
        let now = Instant::now();
        let mut expired = Vec::new();

        for (&id, session) in &mut self.id_to_session {
            // Already dropped; `reap_closing` removes it.
            if session.is_closing() {
                continue;
            }

            if session.traffic_budget_spent(&self.limits, now) {
                warn!(
                    "dropping session {} ({}): {} bytes sent over {}s, {} reliable violations",
                    id,
                    session.addr,
                    session.bytes_sent_total,
                    now.duration_since(session.created).as_secs(),
                    session.traffic_violations
                );
                expired.push((id, SESSION_LIMIT_REASON));
                continue;
            }

            if now.duration_since(session.last_heard_from) > timeout {
                expired.push((id, TIMED_OUT_REASON));
                continue;
            }

            session.traffic_violations = session.traffic_violations.saturating_sub(1);
        }

        expired
    }

    /// Closes a session the client was told to leave. It stays only to resend
    /// what the client has not acked, so a lost `ForceDisconnect` still arrives.
    pub fn close_session(&mut self, id: &u64) {
        if let Some(session) = self.id_to_session.get_mut(id)
            && session.closing_since.is_none()
        {
            session.closing_since = Some(Instant::now());
        }
    }

    /// Removes closing sessions that are acked, given up on, or older than `grace`.
    pub fn reap_closing(&mut self, grace: Duration) {
        let now = Instant::now();
        let done: Vec<u64> = self.id_to_session.values()
            .filter(|s| s.closing_since.is_some_and(|t| {
                s.drained || s.resend_budget_spent() || now.duration_since(t) > grace
            }))
            .map(|s| s.id)
            .collect();

        for id in done {
            self.remove_session(&id);
        }
    }

    pub fn remove_session(&mut self, id: &u64) {
        if let Some(session) = self.id_to_session.remove(id) {
            self.addr_to_id.remove(&session.addr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paperudp::packet::PacketType;

    fn manager() -> ConnectionManager {
        ConnectionManager::new(TrafficLimits {
            client_bytes_per_sec: 65536,
            global_bytes_per_sec: 2_000_000,
            daily_bytes: 5_000_000_000,
            daily_control_bytes: 250_000_000,
            interval: Duration::from_millis(250),
            max_session_bytes: 2_000_000_000,
            max_session_duration: Duration::from_secs(4 * 60 * 60),
        })
    }

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn ticket_rates_lower_a_client_but_never_raise_it() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;
        let default = cm.get_by_id(&id).unwrap().traffic.window_allowance();

        cm.set_client_rate(id, 32768);
        assert_eq!(cm.get_by_id(&id).unwrap().traffic.window_allowance(), default / 2);

        cm.set_client_rate(id, 10_000_000);
        assert_eq!(cm.get_by_id(&id).unwrap().traffic.window_allowance(), default, "capped at the relay limit");
    }

    #[test]
    fn a_spent_resend_budget_does_not_disconnect_a_live_session() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;

        let session = cm.get_by_id(&id).unwrap();
        session.resend_rounds = MAX_RESEND_ROUNDS + 1;
        session.last_heard_from = Instant::now();

        // Resends stop, but the session survives until the idle timeout.
        assert!(cm.get_resends(Duration::from_millis(100)).is_empty());
        assert!(cm.expired_sessions(TIMEOUT).is_empty());
        assert!(cm.get_by_id(&id).is_some());
    }

    #[test]
    fn violations_decay_one_per_cleanup_pass() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;

        cm.get_by_id(&id).unwrap().traffic_violations = 5;

        cm.expired_sessions(TIMEOUT);
        assert_eq!(cm.get_by_id(&id).unwrap().traffic_violations, 4);

        cm.expired_sessions(TIMEOUT);
        assert_eq!(cm.get_by_id(&id).unwrap().traffic_violations, 3);
    }

    #[test]
    fn a_closing_session_is_reaped_after_the_grace_period() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;
        cm.get_by_id(&id).unwrap().channel.encode(b"bye", PacketType::ReliableOrdered);
        cm.close_session(&id);

        cm.reap_closing(CLOSING_GRACE);
        assert!(cm.get_by_id(&id).is_some(), "still unacked");

        cm.get_by_id(&id).unwrap().closing_since = Some(Instant::now() - CLOSING_GRACE - Duration::from_millis(1));
        cm.reap_closing(CLOSING_GRACE);
        assert!(cm.get_by_id(&id).is_none());
    }

    #[test]
    fn a_closing_session_with_nothing_unacked_goes_soon() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;
        cm.close_session(&id);
        let interval = Duration::from_millis(5);

        cm.get_resends(interval);
        cm.reap_closing(CLOSING_GRACE);
        assert!(cm.get_by_id(&id).is_some(), "too early to tell");

        std::thread::sleep(interval * 2);
        cm.get_resends(interval);
        cm.reap_closing(CLOSING_GRACE);
        assert!(cm.get_by_id(&id).is_none());
    }

    #[test]
    fn a_closing_session_does_not_expire_again() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;
        cm.get_by_id(&id).unwrap().last_heard_from = Instant::now() - TIMEOUT * 2;
        cm.close_session(&id);

        assert!(cm.expired_sessions(TIMEOUT).is_empty());
    }

    #[test]
    fn a_sustained_overrun_still_expires_the_session() {
        let mut cm = manager();
        let id = cm.create_session("1.2.3.4:5000".parse().unwrap()).id;

        cm.get_by_id(&id).unwrap().traffic_violations = MAX_TRAFFIC_VIOLATIONS + 1;

        assert_eq!(
            cm.expired_sessions(TIMEOUT),
            vec![(id, SESSION_LIMIT_REASON)]
        );
    }
}
