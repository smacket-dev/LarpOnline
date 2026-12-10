//! Zero-decryption UDP tunnel relay (`larp-online-relay`) and host-side forwarder.
//!
//! Clients send ordinary QUIC packets (and `LOSTAT?` probes) to the relay's
//! public UDP port. The relay assigns an opaque `u32` client id per remote
//! `SocketAddr` and wraps raw UDP payloads in `LCR1` tunnel frames to the host
//! server's `RelayClient`, which forwards them over dedicated `127.0.0.1`
//! sockets into the host server's `quinn::Endpoint`. Neither TLS keys nor QUIC
//! payloads are ever inspected or decrypted by the relay.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ring::{hmac, rand::SecureRandom};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::browser::{STATUS_REQUEST, ServerStatus, encode_status_packet};
use crate::rate_limit::IpRateLimiter;

const MAGIC: &[u8; 4] = b"LCR1";
const CMD_REGISTER: u8 = 1;
const CMD_REGISTERED: u8 = 2;
const CMD_STATUS_UPDATE: u8 = 3;
const CMD_PING: u8 = 4;
const CMD_DATA: u8 = 0x10;
const CMD_BLOCK_CLIENT: u8 = 0x11;
const CMD_REGISTER_CHALLENGE: u8 = 5;

const MAX_PACKET: usize = 2048;
const CLIENT_IDLE: Duration = Duration::from_secs(120);
const REGISTER_TTL: Duration = Duration::from_secs(10);
const MAX_PENDING_REGISTRATIONS: usize = 1024;
const HMAC_TAG_BYTES: usize = 32;
const MAX_FLOWS_PER_IP: usize = 8;
const MAX_TOTAL_FLOWS: usize = 8192;
const STATUS_BURST: u32 = 2;
const STATUS_REFILL_PER_SEC: f64 = 1.0;
const REGISTER_BURST: u32 = 8;
const REGISTER_REFILL_PER_SEC: f64 = 1.0;
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const MIN_RELAY_TOKEN_BYTES: usize = 32;
pub const MAX_RELAY_TOKEN_BYTES: usize = 128;
const REGISTER_CONTEXT: &[u8] = b"larp-online-relay-register-v1";

struct HostSession {
    tunnel_addr: SocketAddr,
    secret: [u8; 16],
    status: ServerStatus,
}

struct ClientFlow {
    addr: SocketAddr,
    last_seen: Instant,
}

/// Runs the public UDP relay until `public_sock` / `tunnel_sock` fail.
/// The token authenticates host registration without exposing it in the tunnel packets.
pub async fn run_relay(
    public_sock: UdpSocket,
    tunnel_sock: UdpSocket,
    token: &[u8],
    log: impl Fn(String) + Send + Sync + 'static,
) -> std::io::Result<()> {
    if !(MIN_RELAY_TOKEN_BYTES..=MAX_RELAY_TOKEN_BYTES).contains(&token.len()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("relay token must be {MIN_RELAY_TOKEN_BYTES}–{MAX_RELAY_TOKEN_BYTES} bytes"),
        ));
    }
    let registration_key = hmac::Key::new(hmac::HMAC_SHA256, token);
    let mut host: Option<HostSession> = None;
    let mut next_id: u32 = 1;
    let mut by_addr: HashMap<SocketAddr, u32> = HashMap::new();
    let mut by_id: HashMap<u32, ClientFlow> = HashMap::new();
    let mut blocked_ips: HashMap<IpAddr, Instant> = HashMap::new();
    let mut new_flow_budget = IpRateLimiter::new(12, 2.0);
    let mut status_limit = IpRateLimiter::new(STATUS_BURST, STATUS_REFILL_PER_SEC);
    let mut registration_limit = IpRateLimiter::new(REGISTER_BURST, REGISTER_REFILL_PER_SEC);
    let mut pending_registrations: HashMap<SocketAddr, ([u8; 32], Instant)> = HashMap::new();

    let mut pub_buf = [0u8; MAX_PACKET];
    let mut tun_buf = [0u8; MAX_PACKET];
    let mut gc_tick = tokio::time::interval(Duration::from_secs(15));
    gc_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            res = public_sock.recv_from(&mut pub_buf) => {
                let (n, src) = match res {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                    Err(e) => return Err(e),
                };
                let pkt = &pub_buf[..n];
                let now = Instant::now();
                if blocked_ips.get(&src.ip()).is_some_and(|&until| now < until) {
                    continue;
                }
                if pkt == STATUS_REQUEST {
                    if let Some(h) = &host
                        && status_limit.allow(src.ip())
                    {
                        let reply = encode_status_packet(&h.status);
                        let _ = public_sock.send_to(&reply, src).await;
                    }
                    continue;
                }
                let Some(h) = &host else { continue };
                let client_id = if let Some(&id) = by_addr.get(&src) {
                    if let Some(flow) = by_id.get_mut(&id) {
                        flow.last_seen = now;
                    }
                    id
                } else {
                    let ip_flows = by_id.values().filter(|f| f.addr.ip() == src.ip()).count();
                    if ip_flows >= MAX_FLOWS_PER_IP || by_id.len() >= MAX_TOTAL_FLOWS {
                        continue;
                    }
                    if !new_flow_budget.allow(src.ip()) {
                        continue;
                    }

                    let id = loop {
                        let candidate = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        if !by_id.contains_key(&candidate) {
                            break candidate;
                        }
                    };
                    by_addr.insert(src, id);
                    by_id.insert(id, ClientFlow { addr: src, last_seen: now });
                    log(format!("relay: client slot #{id} opened"));
                    id
                };
                let mut frame = Vec::with_capacity(9 + n);
                frame.extend_from_slice(MAGIC);
                frame.push(CMD_DATA);
                frame.extend_from_slice(&client_id.to_le_bytes());
                frame.extend_from_slice(pkt);
                let _ = tunnel_sock.send_to(&frame, h.tunnel_addr).await;
            }
            res = tunnel_sock.recv_from(&mut tun_buf) => {
                let (n, src) = match res {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                    Err(e) => return Err(e),
                };
                let pkt = &tun_buf[..n];
                if !pkt.starts_with(MAGIC) || pkt.len() < 5 {
                    continue;
                }
                let cmd = pkt[4];
                let body = &pkt[5..];
                match cmd {
                    CMD_REGISTER if body.is_empty() => {
                        if !registration_limit.allow(src.ip()) {
                            continue;
                        }
                        let now = Instant::now();
                        pending_registrations.retain(|_, (_, expires)| *expires > now);
                        let challenge = if let Some((challenge, expires)) = pending_registrations.get(&src)
                            && *expires > now
                        {
                            *challenge
                        } else {
                            if pending_registrations.len() >= MAX_PENDING_REGISTRATIONS {
                                continue;
                            }
                            let mut challenge = [0u8; 32];
                            if ring::rand::SystemRandom::new().fill(&mut challenge).is_err() {
                                return Err(std::io::Error::other("could not generate relay challenge"));
                            }
                            pending_registrations.insert(src, (challenge, now + REGISTER_TTL));
                            challenge
                        };
                        let mut reply = Vec::with_capacity(37);
                        reply.extend_from_slice(MAGIC);
                        reply.push(CMD_REGISTER_CHALLENGE);
                        reply.extend_from_slice(&challenge);
                        let _ = tunnel_sock.send_to(&reply, src).await;
                    }
                    CMD_REGISTER if body.len() >= 80 => {
                        let Some((expected, expires)) = pending_registrations.remove(&src) else {
                            continue;
                        };
                        if Instant::now() >= expires {
                            continue;
                        }
                        let Some((secret, status)) = verify_registration(&registration_key, &expected, body) else {
                            continue;
                        };
                        let same_session = host.as_ref().is_some_and(|h| h.secret == secret);
                        if !same_session {
                            by_addr.clear();
                            by_id.clear();
                            log(format!("relay: host tunnel registered from {src}"));
                        }
                        host = Some(HostSession { tunnel_addr: src, secret, status });
                        let mut ack = Vec::with_capacity(7);
                        ack.extend_from_slice(MAGIC);
                        ack.push(CMD_REGISTERED);
                        let pub_port = public_sock.local_addr().map(|a| a.port()).unwrap_or(0);
                        ack.extend_from_slice(&pub_port.to_le_bytes());
                        let _ = tunnel_sock.send_to(&ack, src).await;
                    }
                    CMD_STATUS_UPDATE if body.len() >= 16 => {
                        if let Some(h) = &mut host {
                            if h.tunnel_addr == src && body[..16] == h.secret {
                                if let Ok(Ok(st)) = std::str::from_utf8(&body[16..]).map(ServerStatus::from_json) {
                                    h.status = st;
                                }
                            }
                        }
                    }
                    CMD_PING if body.len() >= 16 => {
                        if let Some(h) = &mut host {
                            if h.tunnel_addr == src && body[..16] == h.secret {
                                h.tunnel_addr = src;
                            }
                        }
                    }
                    CMD_BLOCK_CLIENT if body.len() == 24 => {
                        if let Some(h) = &host {
                            if h.tunnel_addr == src && body[..16] == h.secret {
                                let cid = u32::from_le_bytes(body[16..20].try_into().unwrap());
                                let secs = u32::from_le_bytes(body[20..24].try_into().unwrap()).min(86_400);
                                if let Some(flow) = by_id.remove(&cid) {
                                    by_addr.remove(&flow.addr);
                                    blocked_ips.insert(flow.addr.ip(), Instant::now() + Duration::from_secs(u64::from(secs)));
                                    log(format!("relay: blocked slot #{cid} for {secs}s"));
                                }
                            }
                        }
                    }
                    CMD_DATA if body.len() >= 4 => {
                        if host.as_ref().is_none_or(|h| h.tunnel_addr != src) {
                            continue;
                        }
                        let cid = u32::from_le_bytes(body[..4].try_into().unwrap());
                        if let Some(flow) = by_id.get_mut(&cid) {
                            flow.last_seen = Instant::now();
                            let _ = public_sock.send_to(&body[4..], flow.addr).await;
                        }
                    }
                    _ => {}
                }
            }
            _ = gc_tick.tick() => {
                let now = Instant::now();
                by_id.retain(|_, flow| {
                    let keep = now.duration_since(flow.last_seen) < CLIENT_IDLE;
                    if !keep {
                        by_addr.remove(&flow.addr);
                    }
                    keep
                });
                blocked_ips.retain(|_, until| *until > now);
            }
        }
    }
}

enum RelayCmd {
    Status(ServerStatus),
    BlockPort { local_port: u16, secs: u32 },
}

/// Control handle used by `server` to push status updates and client-slot bans over a relay tunnel.
#[derive(Clone)]
pub struct RelayHandle {
    tx: mpsc::UnboundedSender<RelayCmd>,
    ports: Arc<Mutex<HashMap<u16, u32>>>,
}

impl RelayHandle {
    pub fn update_status(&self, status: ServerStatus) {
        let _ = self.tx.send(RelayCmd::Status(status));
    }

    /// Blocks whichever relayed client slot maps to `local_port` on loopback. Returns true if known.
    pub fn block_local_port(&self, local_port: u16, secs: u32) -> bool {
        let known = self.ports.lock().unwrap().contains_key(&local_port);
        if known {
            let _ = self.tx.send(RelayCmd::BlockPort { local_port, secs });
        }
        known
    }
}

fn new_secret() -> std::io::Result<[u8; 16]> {
    let mut s = [0u8; 16];
    ring::rand::SystemRandom::new()
        .fill(&mut s)
        .map_err(|_| std::io::Error::other("could not generate relay session secret"))?;
    Ok(s)
}

fn registration_auth_data(challenge: &[u8; 32], secret: &[u8; 16], status: &[u8]) -> Vec<u8> {
    let mut authenticated = Vec::with_capacity(REGISTER_CONTEXT.len() + 48 + status.len());
    authenticated.extend_from_slice(REGISTER_CONTEXT);
    authenticated.extend_from_slice(challenge);
    authenticated.extend_from_slice(secret);
    authenticated.extend_from_slice(status);
    authenticated
}

fn verify_registration(key: &hmac::Key, expected: &[u8; 32], body: &[u8]) -> Option<([u8; 16], ServerStatus)> {
    if body.len() < 48 + HMAC_TAG_BYTES || body[..32] != expected[..] {
        return None;
    }
    let tag_at = body.len() - HMAC_TAG_BYTES;
    let challenge: &[u8; 32] = body[..32].try_into().ok()?;
    let secret: &[u8; 16] = body[32..48].try_into().ok()?;
    let status_bytes = &body[48..tag_at];
    let authenticated = registration_auth_data(challenge, secret, status_bytes);
    hmac::verify(key, &authenticated, &body[tag_at..]).ok()?;
    let status = ServerStatus::from_json(std::str::from_utf8(status_bytes).ok()?).ok()?;
    Some((*secret, status))
}

/// Connects to a `larp-online-relay` tunnel port and forwards all client QUIC packets
/// transparently to the local `quinn` server socket at `server_local`.
pub async fn connect_relay(
    relay_tunnel: SocketAddr,
    server_local: SocketAddr,
    initial_status: ServerStatus,
    token: &[u8],
    log: impl Fn(String) + Send + Sync + 'static,
) -> std::io::Result<(RelayHandle, u16)> {
    if !(MIN_RELAY_TOKEN_BYTES..=MAX_RELAY_TOKEN_BYTES).contains(&token.len()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("relay token must be {MIN_RELAY_TOKEN_BYTES}–{MAX_RELAY_TOKEN_BYTES} bytes"),
        ));
    }
    let tun_sock = Arc::new(UdpSocket::bind(if relay_tunnel.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await?);
    tun_sock.connect(relay_tunnel).await?;

    let mut request = Vec::with_capacity(5);
    request.extend_from_slice(MAGIC);
    request.push(CMD_REGISTER);
    tun_sock.send(&request).await?;

    let mut challenge_packet = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), tun_sock.recv(&mut challenge_packet))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "relay challenge timed out"))??;
    if n != 37 || !challenge_packet.starts_with(MAGIC) || challenge_packet[4] != CMD_REGISTER_CHALLENGE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad relay registration challenge"));
    }
    let challenge: [u8; 32] = challenge_packet[5..37].try_into().unwrap();
    let secret = new_secret()?;
    let status = initial_status.to_json();
    let authenticated = registration_auth_data(&challenge, &secret, status.as_bytes());
    let registration_key = hmac::Key::new(hmac::HMAC_SHA256, token);
    let tag = hmac::sign(&registration_key, &authenticated);
    let mut reg = Vec::with_capacity(5 + 48 + status.len() + tag.as_ref().len());
    reg.extend_from_slice(MAGIC);
    reg.push(CMD_REGISTER);
    reg.extend_from_slice(&challenge);
    reg.extend_from_slice(&secret);
    reg.extend_from_slice(status.as_bytes());
    reg.extend_from_slice(tag.as_ref());
    tun_sock.send(&reg).await?;

    let mut ack = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(5), tun_sock.recv(&mut ack))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "relay registration timed out"))??;
    if n < 7 || !ack.starts_with(MAGIC) || ack[4] != CMD_REGISTERED {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad relay registration ack"));
    }
    let public_port = u16::from_le_bytes([ack[5], ack[6]]);

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let ports = Arc::new(Mutex::new(HashMap::new()));
    let ports_bg = ports.clone();

    tokio::spawn(async move {
        let mut client_socks: HashMap<u32, mpsc::Sender<Vec<u8>>> = HashMap::new();
        let (down_tx, mut down_rx) = mpsc::channel::<(u32, Vec<u8>)>(256);
        let mut buf = [0u8; MAX_PACKET];
        let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
        keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                res = tun_sock.recv(&mut buf) => {
                    let n = match res {
                        Ok(n) => n,
                        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                        Err(_) => break,
                    };
                    let pkt = &buf[..n];
                    if n >= 9 && pkt.starts_with(MAGIC) && pkt[4] == CMD_DATA {
                        let cid = u32::from_le_bytes(pkt[5..9].try_into().unwrap());
                        let payload = pkt[9..].to_vec();
                        let tx = match client_socks.get(&cid) {
                            Some(tx) if !tx.is_closed() => tx.clone(),
                            _ => {
                                let bind = if server_local.is_ipv4() { "127.0.0.1:0" } else { "[::1]:0" };
                                let Ok(sock) = UdpSocket::bind(bind).await else { continue };
                                if sock.connect(server_local).await.is_err() {
                                    continue;
                                }
                                let local_port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                                ports_bg.lock().unwrap().insert(local_port, cid);
                                let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
                                let dtx = down_tx.clone();
                                let ports_cleanup = ports_bg.clone();
                                tokio::spawn(async move {
                                    let mut rbuf = [0u8; MAX_PACKET];
                                    loop {
                                        tokio::select! {
                                            msg = in_rx.recv() => {
                                                let Some(bytes) = msg else { break };
                                                let _ = sock.send(&bytes).await;
                                            }
                                            res = tokio::time::timeout(CLIENT_IDLE, sock.recv(&mut rbuf)) => {
                                                match res {
                                                    Ok(Ok(rn)) => {
                                                        if dtx.send((cid, rbuf[..rn].to_vec())).await.is_err() {
                                                            break;
                                                        }
                                                    }
                                                    _ => break,
                                                }
                                            }
                                        }
                                    }
                                    ports_cleanup.lock().unwrap().remove(&local_port);
                                });
                                client_socks.insert(cid, in_tx.clone());
                                in_tx
                            }
                        };
                        let _ = tx.try_send(payload);
                    }
                }
                Some((cid, payload)) = down_rx.recv() => {
                    let mut frame = Vec::with_capacity(9 + payload.len());
                    frame.extend_from_slice(MAGIC);
                    frame.push(CMD_DATA);
                    frame.extend_from_slice(&cid.to_le_bytes());
                    frame.extend_from_slice(&payload);
                    let _ = tun_sock.send(&frame).await;
                }
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        RelayCmd::Status(st) => {
                            let mut frame = Vec::with_capacity(21 + 256);
                            frame.extend_from_slice(MAGIC);
                            frame.push(CMD_STATUS_UPDATE);
                            frame.extend_from_slice(&secret);
                            frame.extend_from_slice(st.to_json().as_bytes());
                            let _ = tun_sock.send(&frame).await;
                        }
                        RelayCmd::BlockPort { local_port, secs } => {
                            let cid = ports_bg.lock().unwrap().remove(&local_port);
                            if let Some(cid) = cid {
                                client_socks.remove(&cid);
                                let mut frame = Vec::with_capacity(29);
                                frame.extend_from_slice(MAGIC);
                                frame.push(CMD_BLOCK_CLIENT);
                                frame.extend_from_slice(&secret);
                                frame.extend_from_slice(&cid.to_le_bytes());
                                frame.extend_from_slice(&secs.to_le_bytes());
                                let _ = tun_sock.send(&frame).await;
                            }
                        }
                    }
                }
                _ = keepalive.tick() => {
                    let mut ping = Vec::with_capacity(21);
                    ping.extend_from_slice(MAGIC);
                    ping.push(CMD_PING);
                    ping.extend_from_slice(&secret);
                    let _ = tun_sock.send(&ping).await;
                    let _ = &log;
                }
            }
        }
    });

    Ok((RelayHandle { tx: cmd_tx, ports }, public_port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_authentication_binds_challenge_and_server_status() {
        let token = b"test relay token with enough entropy bytes";
        let key = hmac::Key::new(hmac::HMAC_SHA256, token);
        let challenge = [0x5a; 32];
        let secret = [0xa5; 16];
        let status = br#"{"name":"test","players":0,"max_players":8,"protocol":7,"pvp":false,"password":false}"#;
        let data = registration_auth_data(&challenge, &secret, status);
        let tag = hmac::sign(&key, &data);
        let mut body = Vec::new();
        body.extend_from_slice(&challenge);
        body.extend_from_slice(&secret);
        body.extend_from_slice(status);
        body.extend_from_slice(tag.as_ref());

        assert_eq!(verify_registration(&key, &challenge, &body).map(|(s, st)| (s, st.protocol)), Some((secret, 7)));
        assert!(verify_registration(&hmac::Key::new(hmac::HMAC_SHA256, b"wrong token"), &challenge, &body).is_none());
        assert!(verify_registration(&key, &[0x5b; 32], &body).is_none());
        *body.last_mut().unwrap() ^= 1;
        assert!(verify_registration(&key, &challenge, &body).is_none());
        let changed = registration_auth_data(&[0x5b; 32], &secret, status);
        assert!(hmac::verify(&key, &changed, tag.as_ref()).is_err());
        let changed = registration_auth_data(&challenge, &secret, b"{\"players\":999}");
        assert!(hmac::verify(&key, &changed, tag.as_ref()).is_err());
    }
}
