use tokio::net::UdpSocket;
use std::borrow::Cow;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use nodetunnel_protocol::secure::{self, Hello, SecureSession};
use paperudp::channel::DecodeResult;
use paperudp::packet::PacketType;
use tracing::{debug, error, warn};
use crate::limits::{BandwidthLimiter, TrafficLimits, WIRE_OVERHEAD_ESTIMATE};
use crate::udp::error::UdpError;
use crate::udp::sessions::{ConnectionManager, CLOSING_GRACE};
use super::common::{ServerEvent, TrafficClass, TransferChannel};

const MAX_RELIABLE_SEND_BYTES: usize = 16 * 1024;

/// New encrypted connections looked at per second. Each costs a signature
/// check, so a flood of fake ones must not take all the CPU. Clients retry.
const MAX_HELLOS_PER_SEC: u64 = 500;

const DAY: Duration = Duration::from_hours(24);

pub struct PaperInterface {
    pub(crate) socket: UdpSocket,
    pub(crate) connection_manager: ConnectionManager,
    pending_events: Vec<ServerEvent>,
    /// Ignore unencrypted packets.
    pub(crate) require_encryption: bool,
    hellos: BandwidthLimiter,

    global_traffic: BandwidthLimiter,
    // Daily egress is bounded by the sum of the two.
    daily_gameplay: BandwidthLimiter,
    daily_control: BandwidthLimiter,
    /// One warning per window, not per dropped packet.
    gameplay_budget_reported: bool,
    control_budget_reported: bool,
}

impl PaperInterface {
    pub async fn new(addr: SocketAddr, limits: TrafficLimits) -> Result<Self, UdpError> {
        let socket = UdpSocket::bind(addr).await
            .map_err(|e| UdpError::BindError(e))?;

        let now = Instant::now();

        Ok(Self {
            socket,
            connection_manager: ConnectionManager::new(limits),
            pending_events: Vec::new(),
            require_encryption: false,
            hellos: BandwidthLimiter::per_window(MAX_HELLOS_PER_SEC, Duration::from_secs(1), now),
            global_traffic: BandwidthLimiter::per_second(
                limits.global_bytes_per_sec,
                limits.interval,
                now,
            ),
            daily_gameplay: BandwidthLimiter::per_window(limits.daily_bytes, DAY, now),
            daily_control: BandwidthLimiter::per_window(limits.daily_control_bytes, DAY, now),
            gameplay_budget_reported: false,
            control_budget_reported: false,
        })
    }

    pub async fn recv_events(&mut self) -> Result<Vec<ServerEvent>, UdpError> {
        // Left by `accept_hello`.
        if !self.pending_events.is_empty() {
            return Ok(std::mem::take(&mut self.pending_events));
        }

        let mut buf = [0u8; 65535];

        loop {
            self.socket.readable().await.map_err(UdpError::RecvError)?;

            loop {
                match self.socket.try_recv_from(&mut buf) {
                    Ok((len, addr)) => {
                        if len == 0 { continue; }

                        if let Some((session_id, packet)) = self.unwrap_datagram(addr, &buf[..len]) {
                            self.handle_packet(session_id, &packet).await;
                        }
                    }

                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if matches!(
                    e.kind(),
                    std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionAborted
                ) => continue,
                    Err(e) => return Err(UdpError::RecvError(e)),
                }
            }

            if !self.pending_events.is_empty() {
                return Ok(std::mem::take(&mut self.pending_events));
            }
        }
    }

    /// The session a datagram belongs to and the paperudp packet in it. `None`
    /// if there is nothing more to do.
    fn unwrap_datagram<'d>(&mut self, addr: SocketAddr, datagram: &'d [u8]) -> Option<(u64, Cow<'d, [u8]>)> {
        let kind = *datagram.first()?;
        let secure_session = self.connection_manager.get_by_addr(addr).filter(|s| s.secure.is_some());

        if let Some(session) = secure_session {
            // Anyone can send from a faked address, so what doesn't decrypt is
            // dropped without touching the session.
            let packet = session.secure.as_mut()?.open(datagram)?;
            session.last_heard_from = Instant::now();
            return Some((session.id, Cow::Owned(packet)));
        }

        match kind {
            secure::HELLO | secure::DIRECT => {
                let now = Instant::now();
                if Hello::parse(datagram).is_some() && self.hellos.would_fit(1, now) {
                    self.hellos.consume(1, now);
                    self.pending_events.push(ServerEvent::Hello { addr, datagram: datagram.to_vec() });
                }
                return None;
            }
            // For a session that is gone.
            kind if secure::is_sealed(kind) || kind == secure::REFUSED => return None,
            _ if self.require_encryption => return None,
            _ => {}
        }

        let (session, is_new) = self.connection_manager.get_or_create(addr)?;
        session.last_heard_from = Instant::now();
        let id = session.id;
        if is_new {
            self.pending_events.push(ServerEvent::ClientConnected { client_id: id });
        }
        Some((id, Cow::Borrowed(datagram)))
    }

    async fn handle_packet(&mut self, session_id: u64, packet: &[u8]) {
        let Some(session) = self.connection_manager.get_by_id(&session_id) else { return };

        // The client was told to leave: only its acks still matter.
        if session.is_closing() {
            if packet.first() == Some(&PacketType::Ack.to_byte()) {
                session.channel.decode(packet);
            }
            return;
        }

        match session.channel.decode(packet) {
            DecodeResult::Unreliable { payload } => {
                for p in payload {
                    if p == [3u8] { continue; }
                    self.pending_events.push(ServerEvent::PacketReceived {
                        client_id: session_id,
                        data: p,
                        channel: TransferChannel::Unreliable,
                    });
                }
            }
            DecodeResult::Reliable { payload, ack_packet, .. } => {
                let ack = ack_packet.map(|ack| (session.seal(ack), session.addr));
                for p in payload {
                    self.pending_events.push(ServerEvent::PacketReceived {
                        client_id: session_id,
                        data: p,
                        channel: TransferChannel::Reliable,
                    });
                }

                if let Some((ack, addr)) = ack
                    && self.charge_control(ack.len(), Instant::now())
                    && let Err(e) = self.socket.send_to(&ack, addr).await
                {
                    warn!("failed to send ack to {}: {}", addr, e);
                }
            }
            DecodeResult::Ack { .. } => {}
            DecodeResult::None => {
                debug!("unknown packet: {:?}", packet);
                self.remove_client(&session_id);
                self.pending_events.push(ServerEvent::ClientRemoved { client_id: session_id });
            }
        }
    }

    /// Opens an encrypted session, whose ticket the caller has checked, and
    /// queues the packet that came with the hello. Returns the client ID.
    pub async fn accept_hello(&mut self, addr: SocketAddr, secure: SecureSession, packet: &[u8]) -> u64 {
        let session = self.connection_manager.create_session(addr);
        session.secure = Some(secure);
        let id = session.id;
        self.handle_packet(id, packet).await;
        id
    }

    /// Answers a hello that gets no session. The answer is shorter than any
    /// hello, so it is useless for amplification.
    pub async fn refuse_hello(&mut self, addr: SocketAddr, random: &secure::Random, reason: u8) {
        let datagram = secure::refused(random, reason);
        if self.charge_control(datagram.len(), Instant::now())
            && let Err(e) = self.socket.send_to(&datagram, addr).await
        {
            debug!("failed to refuse {}: {}", addr, e);
        }
    }

    /// Limits are checked before encoding, because encoding a reliable packet
    /// queues it for resend. An over-limit packet is dropped and reported as `Ok(0)`;
    /// otherwise returns the bytes charged.
    pub async fn send(
        &mut self,
        target: u64,
        data: Vec<u8>,
        channel: TransferChannel,
        class: TrafficClass,
    ) -> Result<u64, std::io::Error> {
        if matches!(channel, TransferChannel::Reliable) && data.len() > MAX_RELIABLE_SEND_BYTES {
            error!(
                "refusing to send {} byte reliable packet to {} (max {})",
                data.len(), target, MAX_RELIABLE_SEND_BYTES
            );
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "packet exceeds maximum send size",
            ));
        }

        let now = Instant::now();
        let seal_overhead = self.connection_manager.get_by_id(&target).map_or(0, |s| s.seal_overhead());
        let charge = data.len() as u64 + WIRE_OVERHEAD_ESTIMATE + seal_overhead;
        let is_unreliable = matches!(channel, TransferChannel::Unreliable);

        if !self.global_traffic.would_fit(charge, now) {
            debug!("dropping {} byte packet to {}: global rate limit", charge, target);
            return Ok(0);
        }

        let (budget, reported, label) = match class {
            TrafficClass::Gameplay => (
                &mut self.daily_gameplay,
                &mut self.gameplay_budget_reported,
                "gameplay",
            ),
            TrafficClass::Control => (
                &mut self.daily_control,
                &mut self.control_budget_reported,
                "control",
            ),
        };

        if budget.would_fit(charge, now) {
            // Re-arm the warning for the next window.
            *reported = false;
        } else {
            if !*reported {
                warn!(
                    "daily {} egress budget of {} bytes is exhausted; \
                     dropping {} traffic until the window rolls over",
                    label,
                    budget.window_allowance(),
                    label
                );
                *reported = true;
            }
            return Ok(0);
        }

        let encoded = {
            let Some(session) = self.connection_manager.get_by_id(&target).filter(|s| !s.is_closing()) else {
                return Ok(0);
            };

            if session.traffic.would_fit(charge, now) {
                session.traffic.consume(charge, now);
                session.bytes_sent_total = session.bytes_sent_total.saturating_add(charge);

                let packet_type = if is_unreliable {
                    PacketType::Unreliable
                } else {
                    PacketType::ReliableOrdered
                };

                let packet = session.channel.encode(&data, packet_type);
                Some((session.seal(packet), session.addr))
            } else {
                // Unreliable loss is normal under load.
                if !is_unreliable {
                    session.traffic_violations = session.traffic_violations.saturating_add(1);
                }

                debug!("dropping {} byte packet to {}: client rate limit", charge, target);
                None
            }
        };

        // Charge global budgets only for packets that actually go out.
        let Some((pkt, addr)) = encoded else {
            return Ok(0);
        };

        self.global_traffic.consume(charge, now);
        match class {
            TrafficClass::Gameplay => self.daily_gameplay.consume(charge, now),
            TrafficClass::Control => self.daily_control.consume(charge, now),
        }

        self.socket.send_to(&pkt, addr).await?;
        Ok(charge)
    }

    pub async fn do_resends(&mut self, interval: Duration) {
        let now = Instant::now();

        for (addr, pkt) in self.connection_manager.get_resends(interval) {
            // Resends are egress too.
            if !self.charge_control(pkt.len(), now) {
                continue;
            }

            if let Err(e) = self.socket.send_to(&pkt, addr).await {
                warn!("failed to resend pkt {}", e);
                continue;
            }
        }

        self.connection_manager.reap_closing(CLOSING_GRACE);
    }

    /// Charges acks and resends, which bypass `send`, against the daily control
    /// budget. Not rate limited: throttling recovery traffic under load would
    /// disconnect healthy clients.
    fn charge_control(&mut self, bytes: usize, now: Instant) -> bool {
        let charge = bytes as u64 + WIRE_OVERHEAD_ESTIMATE;

        if self.daily_control.would_fit(charge, now) {
            self.daily_control.consume(charge, now);
            self.control_budget_reported = false;
            return true;
        }

        if !self.control_budget_reported {
            warn!(
                "daily control egress budget of {} bytes is exhausted; \
                 dropping acks and resends until the window rolls over",
                self.daily_control.window_allowance()
            );
            self.control_budget_reported = true;
        }

        false
    }

    pub fn remove_client(&mut self, id: &u64) {
        self.connection_manager.remove_session(id);
    }

    /// Ends a client's session after its last packets, such as `ForceDisconnect`.
    /// Unlike `remove_client`, those packets are still resent until the client
    /// acks them or `CLOSING_GRACE` passes. Nothing new is sent or taken meanwhile.
    pub fn close_client(&mut self, id: &u64) {
        self.connection_manager.close_session(id);
    }
}