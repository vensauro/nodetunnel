use thiserror::Error;
use crate::transport::error::TransportError;

#[derive(Error, Debug)]
pub enum RelayClientError {
    #[error("Transport not initialized")]
    TransportNotInitialized,

    #[error("Failed to send packet: {0}")]
    SendPacketError(#[from] TransportError),

    #[error("Socket error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Invalid packet type")]
    InvalidPacketType,

    #[error("Packet parsing error")]
    PacketParsingError,
}