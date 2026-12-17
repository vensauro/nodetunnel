use std::borrow::Cow;
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};
use nodetunnel_protocol::secure::{self, DirectPublicKey, SecureSession, SessionKey};
use paperudp::channel::DecodeResult;
use paperudp::packet::PacketType;
use crate::transport::common::Channel;

/// Encryption of one connection. See `nodetunnel_protocol::secure`.
pub struct Encryption {
    session: SecureSession,
    /// A lobby ticket, or for DIRECT the session key sealed to the relay.
    ticket: Vec<u8>,
    direct: bool,
    /// Until the relay answers, every datagram carries the ticket.
    answered: bool,
}

impl Encryption {
    /// With a lobby's ticket and the session key that came with it.
    pub fn ticket(ticket: Vec<u8>, key: &SessionKey) -> Self {
        Self { session: SecureSession::client(key), ticket, direct: false, answered: false }
    }

    /// Without a lobby: a new session key, sealed to the relay's long-term key.
    /// `None` only for a key `DirectPublicKey::parse` would have refused.
    pub fn direct(relay: &DirectPublicKey) -> Option<Self> {
        let key = secure::random_key();
        let session = SecureSession::client(&key);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let ticket = relay.seal(&key, session.random(), now)?;
        Some(Self { session, ticket, direct: true, answered: false })
    }
}

pub struct ClientTransport {
    socket: UdpSocket,
    channel: paperudp::channel::Channel,
    server_addr: SocketAddr,
    pending_events: Vec<ClientEvent>,
    pending_sends: Vec<Vec<u8>>,
    last_resend_check: Instant,
    connected: bool,
    /// When set, nothing is sent or accepted unencrypted.
    encryption: Option<Encryption>,
    /// The relay refused the connection; nothing more is sent.
    refused: bool,
}

#[derive(Debug, Clone)]
pub enum ClientEvent {
    PacketReceived { data: Vec<u8>, channel: Channel },
    /// `secure::REFUSED_*`.
    Refused { reason: u8 },
}

impl ClientTransport {
    pub fn new(server_addr: SocketAddr, encryption: Option<Encryption>) -> Result<Self, std::io::Error> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_nonblocking(true)?;

        Ok(Self {
            socket,
            server_addr,
            channel: paperudp::channel::Channel::new(),
            pending_events: Vec::new(),
            pending_sends: Vec::new(),
            last_resend_check: Instant::now(),
            connected: true,
            encryption,
            refused: false,
        })
    }

    pub fn recv_packets(&mut self) -> Vec<ClientEvent> {
        let mut buf = [0u8; 65535];
        let now = Instant::now();

        self.flush_pending_packets();

        if now.duration_since(self.last_resend_check) > Duration::from_millis(50) {
            self.do_resends();
            self.last_resend_check = now;
        }

        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((len, _addr)) => {
                    if len == 0 { continue; }
                    let Some(packet) = self.unseal(&buf[..len]) else { continue };
                    let res = self.channel.decode(&packet);

                    match res {
                        DecodeResult::Unreliable { payload } => {
                            for p in payload {
                                self.pending_events.push(ClientEvent::PacketReceived {
                                    data: p,
                                    channel: Channel::Unreliable,
                                });
                            }
                        }
                        DecodeResult::Reliable { payload, ack_packet, .. } => {
                            for p in payload {
                                self.pending_events.push(ClientEvent::PacketReceived {
                                    data: p,
                                    channel: Channel::Reliable,
                                });
                            }

                            if let Some(ack) = ack_packet {
                                let _ = self.try_send_packet(ack);
                            }
                        }
                        DecodeResult::Ack { .. } => {}
                        DecodeResult::None => {}
                    }
                }
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        std::mem::take(&mut self.pending_events)
    }

    /// The paperudp packet in a datagram from the relay.
    fn unseal<'d>(&mut self, datagram: &'d [u8]) -> Option<Cow<'d, [u8]>> {
        let Some(encryption) = &mut self.encryption else {
            return Some(Cow::Borrowed(datagram));
        };
        if let Some(packet) = encryption.session.open(datagram) {
            encryption.answered = true;
            return Some(Cow::Owned(packet));
        }
        // Refusals are not authenticated, so they count only before an answer.
        if !encryption.answered && !self.refused {
            let reason = secure::parse_refused(datagram, encryption.session.random())?;
            self.refused = true;
            self.pending_sends.clear();
            self.pending_events.push(ClientEvent::Refused { reason });
        }
        None
    }

    pub fn send(&mut self, data: Vec<u8>, channel: Channel) -> Result<(), std::io::Error> {
        let packet = match channel {
            Channel::Reliable => {
                let pkt = self.channel.encode(
                    &data,
                    PacketType::ReliableOrdered,
                );
                pkt
            }
            Channel::Unreliable => {
                let pkt = self.channel.encode(
                    &data,
                    PacketType::Unreliable,
                );
                pkt
            }
        };

        self.try_send_packet(packet)?;

        Ok(())
    }

    fn try_send_packet(&mut self, packet: Vec<u8>) -> Result<(), std::io::Error> {
        if self.refused {
            return Ok(());
        }
        let packet = match &mut self.encryption {
            Some(e) if e.answered => e.session.seal(&packet),
            Some(e) if e.direct => e.session.seal_direct(&e.ticket, &packet),
            Some(e) => e.session.seal_hello(&e.ticket, &packet),
            None => packet,
        };
        match self.socket.send_to(&packet, self.server_addr) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                self.pending_sends.push(packet);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn flush_pending_packets(&mut self) {
        let mut still_pending = Vec::new();

        for packet in self.pending_sends.drain(..) {
            match self.socket.send_to(&packet, self.server_addr) {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    still_pending.push(packet);
                }
                Err(_) => {}
            }
        }

        self.pending_sends = still_pending;
    }

    fn do_resends(&mut self) {
        for packet in self.channel.collect_resends(Duration::from_millis(100)) {
            // The reliable channel keeps the packet and retries it on the next
            // round, so a failed send here only delays it.
            let _ = self.try_send_packet(packet);
        }
    }

    pub fn send_keepalive(&mut self) -> Result<(), std::io::Error> {
        let payload = vec![3u8];
        let pkt = self.channel.encode(
            &payload,
            PacketType::Unreliable,
        );
        self.try_send_packet(pkt)
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.connected
    }
}