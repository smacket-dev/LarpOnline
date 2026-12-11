//! larp-online's networking: the wire protocol ([`proto`]), TLS for QUIC
//! ([`tls`]), the relay server ([`server`]) and the client ([`client`]).
//! QUIC via `quinn`, with `ring` for cryptography.

pub mod arena;
pub mod browser;
pub mod client;
pub mod combat;
pub mod directory;
pub mod profile;
pub mod race;
pub mod mission;
pub mod proto;
pub mod relay;
pub mod server;
pub mod tls;
mod rate_limit;
