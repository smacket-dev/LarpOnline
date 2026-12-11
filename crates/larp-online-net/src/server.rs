//! The hub server: accepts authenticated QUIC players, enforces capacity,
//! password, whitelist, bans, and per-IP handshake rate limits, answers
//! lightweight `LOSTAT?` UDP status probes with zero IP addresses, and relays
//! snapshots, chat, world state, and combat hits.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::IoSliceMut;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime, TokioRuntime, UdpPoller};
use tokio::sync::mpsc;

use crate::browser::{STATUS_REQUEST, ServerStatus, encode_status_packet, is_raw_ip_address};
use crate::combat::{SHOT_INTERVAL, aimed_target, base_damage_for_weapon};
use crate::proto::{Control, Datagram, MAX_MANAGED_DOORS, MAX_NAME, MAX_SECRET_ZONES, MissionPhase, PROTOCOL, State, WorldState, read_control, write_control};
use crate::rate_limit::IpRateLimiter;
use crate::profile;
use crate::race::{Course, Notice, Race};
use crate::relay::RelayHandle;

pub const MAX_PLAYERS: usize = 8;
const CONTROL_QUEUE: usize = 64;
const CHAT_INTERVAL: Duration = Duration::from_millis(125);
const COMBAT_STATE_LIFETIME: Duration = Duration::from_secs(1);
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(15);
const HANDSHAKE_BURST: u32 = 12;
const HANDSHAKE_REFILL_PER_SEC: f64 = 3.0;
const STATUS_BURST: u32 = 2;
const STATUS_REFILL_PER_SEC: f64 = 1.0;

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub name: String,
    pub public: bool,
    pub relay: Option<String>,
    pub tunnel_address: Option<String>,
    pub password: Option<String>,
    /// Case-insensitive allowed names; empty disables the whitelist.
    pub whitelist: HashSet<String>,
    pub banned_ips: HashSet<IpAddr>,
    pub max_players: usize,
    pub pvp: bool,
    pub max_conns_per_ip: usize,
    pub profile_directory: Option<std::path::PathBuf>,
    pub race_course: Option<Course>,
    pub shared_pedestrians: bool,
    pub arenas: Vec<crate::arena::Arena>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            name: "larp-online server".into(),
            public: false,
            relay: None,
            tunnel_address: None,
            password: None,
            whitelist: HashSet::new(),
            banned_ips: HashSet::new(),
            max_players: MAX_PLAYERS,
            pvp: true,
            max_conns_per_ip: 4,
            profile_directory: None,
            race_course: None,
            shared_pedestrians: false,
            arenas: Vec::new(),
        }
    }
}

impl ServerOptions {
    pub fn normalized_max_players(&self) -> usize {
        self.max_players.clamp(1, MAX_PLAYERS)
    }

    pub fn initial_status(&self) -> ServerStatus {
        ServerStatus {
            name: self.name.clone(),
            players: 0,
            max_players: self.normalized_max_players(),
            protocol: PROTOCOL,
            pvp: self.pvp,
            password: self.password.as_ref().is_some_and(|p| !p.is_empty()),
        }
    }
}

/// Refuses unsafe `--public` configurations that would expose the host's IP address.
pub fn validate_server_options(opts: &ServerOptions) -> Result<(), String> {
    if opts.arenas.len() > crate::arena::MAX_ARENAS || opts.arenas.iter().any(|arena| !arena.is_valid()) {
        return Err("invalid configured arenas".into());
    }
    if opts.max_players == 0 || opts.max_players > MAX_PLAYERS {
        return Err(format!("--max-players must be between 1 and {MAX_PLAYERS}"));
    }
    if opts.public {
        if opts.profile_directory.is_some() {
            return Err("persistent profiles currently require a private server".into());
        }
        if opts.relay.is_none() && opts.tunnel_address.is_none() {
            return Err(
                "refusing --public without --relay HOST:PORT or --tunnel-address HOST:PORT (would expose your home IP)"
                    .into(),
            );
        }
        if opts.pvp {
            return Err("refusing --public with PvP enabled until hit validation is server-authoritative; pass --no-pvp".into());
        }
        if let Some(tun) = &opts.tunnel_address {
            if is_raw_ip_address(tun) {
                return Err(format!(
                    "refusing bare IP literal {tun:?} in --tunnel-address with --public; use a domain/tunnel hostname or --relay"
                ));
            }
        }
    }
    Ok(())
}

/// Cleans a player's chosen name: printable, trimmed, at most [`MAX_NAME`] characters.
pub fn clean_name(name: &str, id: u16) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let name = name.trim();
    if name.is_empty() { format!("player {id}") } else { name.to_owned() }
}

fn clean_raw_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    name.trim().to_owned()
}

struct Peer {
    name: String,
    from: SocketAddr,
    conn: quinn::Connection,
    control: mpsc::Sender<Control>,
    latest_state: Option<(State, Instant)>,
    last_hit: Option<Instant>,
    profile_id: Option<String>,
    discovered_zones: HashSet<u32>,
}

impl Peer {
    fn send_control(&self, frame: Control) {
        if self.control.try_send(frame).is_err() {
            self.conn.close(1u32.into(), b"control queue unavailable");
        }
    }

    fn update_state(&mut self, state: State, now: Instant) -> bool {
        if self.latest_state.is_some_and(|(previous, _)| !state.is_newer_than(&previous)) {
            return false;
        }
        self.latest_state = Some((state, now));
        true
    }

    fn combat_state(&self, now: Instant) -> Option<State> {
        let (state, received) = self.latest_state?;
        (now.duration_since(received) < COMBAT_STATE_LIFETIME && state.health > 0.0).then_some(state)
    }
}

struct Hub {
    next_id: u16,
    peers: HashMap<u16, Peer>,
    world: Option<WorldState>,
    mission_host: Option<u16>,
    mission_phase: Option<MissionPhase>,
    mission_revision: u32,
    mission_ready: std::collections::BTreeSet<u16>,
    doors: BTreeMap<u64, bool>,
    opts: ServerOptions,
    status: Arc<Mutex<ServerStatus>>,
    relay: Option<RelayHandle>,
    active_by_ip: HashMap<IpAddr, usize>,
    rate_limit: IpRateLimiter,
    race: Option<Race>,
    ambient_source: u16,
    last_ambient: Option<(u32, Instant)>,
}

impl Hub {
    fn new(mut opts: ServerOptions, status: Arc<Mutex<ServerStatus>>, relay: Option<RelayHandle>) -> Self {
        let mut s = opts.initial_status();
        s.players = 0;
        *status.lock().unwrap() = s;
        let race = opts.race_course.take().map(Race::new);
        Self {
            next_id: 0,
            peers: HashMap::new(),
            world: None,
            mission_host: None,
            mission_phase: None,
            mission_revision: 0,
            mission_ready: std::collections::BTreeSet::new(),
            doors: BTreeMap::new(),
            opts,
            status,
            relay,
            active_by_ip: HashMap::new(),
            rate_limit: IpRateLimiter::new(HANDSHAKE_BURST, HANDSHAKE_REFILL_PER_SEC),
            race,
            ambient_source: 0,
            last_ambient: None,
        }
    }

    fn activity_notices(&self, activity: &str, notices: Vec<Notice>) {
        for notice in notices {
            let frame = Control::Chat { id: 0, name: activity.into(), text: notice.text };
            if let Some(id) = notice.recipient {
                if let Some(peer) = self.peers.get(&id) {
                    peer.send_control(frame);
                }
            } else {
                for peer in self.peers.values() {
                    peer.send_control(frame.clone());
                }
            }
        }
    }

    fn assign_ambient_source(&mut self) -> bool {
        if !self.opts.shared_pedestrians || self.peers.contains_key(&self.ambient_source) {
            return false;
        }
        self.ambient_source = self.peers.keys().copied().min().unwrap_or(0);
        self.last_ambient = None;
        for peer in self.peers.values() {
            peer.send_control(Control::AmbientSource { id: self.ambient_source });
        }
        true
    }

    fn mission_frame(&self) -> Option<Control> {
        Some(Control::Mission {
            host: self.mission_host?, revision: self.mission_revision, phase: self.mission_phase,
            ready: self.mission_ready.iter().copied().collect(),
        })
    }

    fn broadcast_mission(&self) {
        if let Some(frame) = self.mission_frame() {
            for peer in self.peers.values() {
                peer.send_control(frame.clone());
            }
        }
    }

    fn set_mission(&mut self, phase: Option<MissionPhase>) {
        self.mission_phase = phase;
        self.mission_revision = self.mission_revision.wrapping_add(1);
        self.mission_ready.clear();
        self.broadcast_mission();
    }

    fn sync_status(&self) {
        let st = ServerStatus {
            name: self.opts.name.clone(),
            players: self.peers.len(),
            max_players: self.opts.normalized_max_players(),
            protocol: PROTOCOL,
            pvp: self.opts.pvp,
            password: self.opts.password.as_ref().is_some_and(|p| !p.is_empty()),
        };
        *self.status.lock().unwrap() = st.clone();
        if let Some(relay) = &self.relay {
            relay.update_status(st);
        }
    }

    fn allow_handshake(&mut self, ip: IpAddr) -> bool {
        if self.opts.banned_ips.contains(&ip) {
            return false;
        }
        if ip.is_loopback() {
            return true;
        }
        if self.active_by_ip.get(&ip).copied().unwrap_or(0) >= self.opts.max_conns_per_ip {
            return false;
        }
        self.rate_limit.allow(ip)
    }

    fn directory_status(&self) -> Control {
        if !self.opts.public || self.opts.pvp || !self.opts.whitelist.is_empty()
            || self.opts.password.as_ref().is_some_and(|password| !password.is_empty())
        {
            return Control::Reject { reason: "server is not open for public listing".into() };
        }
        Control::DirectoryStatus {
            protocol: PROTOCOL,
            players: self.peers.len() as u8,
            max_players: self.opts.normalized_max_players() as u8,
        }
    }

    fn validate_hit(&mut self, attacker: u16, target: u16, weapon: u32, now: Instant) -> Option<Control> {
        if !self.opts.pvp {
            return None;
        }
        let peer = self.peers.get(&attacker)?;
        let shooter = peer.combat_state(now)?;
        if weapon != shooter.weapon || peer.last_hit.is_some_and(|at| now.duration_since(at) < SHOT_INTERVAL) {
            return None;
        }
        let candidates = self.peers.iter().filter_map(|(&id, peer)| {
            (id != attacker).then_some(())?;
            peer.combat_state(now).map(|state| (id, state.position))
        });
        if aimed_target(shooter.position, shooter.heading, candidates)? != target {
            return None;
        }
        if !self.opts.arenas.is_empty() {
            let victim = self.peers.get(&target)?.combat_state(now)?;
            if !self.opts.arenas.iter().any(|arena| arena.contains(shooter.position) && arena.contains(victim.position)) {
                return None;
            }
        }
        self.peers.get_mut(&attacker)?.last_hit = Some(now);
        Some(Control::Hit { attacker, target, weapon, amount: base_damage_for_weapon(weapon) })
    }
}

/// Interactive/programmatic control handle for a running server (`kick`, `ban`, `whitelist`, `say`).
#[derive(Clone)]
pub struct ServerHandle {
    hub: Arc<Mutex<Hub>>,
}

impl ServerHandle {
    pub fn status(&self) -> ServerStatus {
        self.hub.lock().unwrap().status.lock().unwrap().clone()
    }

    pub fn list_peers(&self) -> Vec<(u16, String, SocketAddr)> {
        let hub = self.hub.lock().unwrap();
        let mut out: Vec<_> = hub.peers.iter().map(|(&id, p)| (id, p.name.clone(), p.from)).collect();
        out.sort_by_key(|(id, _, _)| *id);
        out
    }

    pub fn say(&self, text: &str) -> usize {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return 0;
        }
        let hub = self.hub.lock().unwrap();
        let frame = Control::Chat { id: 0, name: "server".into(), text: trimmed.to_owned() };
        for p in hub.peers.values() {
            p.send_control(frame.clone());
        }
        hub.peers.len()
    }

    /// Sets a door from the host console and retains the requested state for later joins.
    pub fn set_door(&self, hash: u64, open: bool) -> Result<usize, &'static str> {
        if hash == 0 {
            return Err("door hash must be nonzero");
        }
        let mut hub = self.hub.lock().unwrap();
        if hub.doors.len() >= MAX_MANAGED_DOORS && !hub.doors.contains_key(&hash) {
            return Err("managed door limit reached for this server run");
        }
        hub.doors.insert(hash, open);
        for peer in hub.peers.values() {
            peer.send_control(Control::Door { hash, open });
        }
        Ok(hub.peers.len())
    }

    /// Kicks a peer by numeric id (`2`) or exact name (`Alice`). Returns matched count.
    pub fn kick(&self, target: &str) -> usize {
        let t = target.trim();
        let id_opt = t.parse::<u16>().ok();
        let hub = self.hub.lock().unwrap();
        let mut kicked = 0;
        for (&id, p) in &hub.peers {
            if id_opt == Some(id) || p.name.eq_ignore_ascii_case(t) {
                p.conn.close(2u32.into(), b"kicked by host");
                kicked += 1;
            }
        }
        kicked
    }

    /// Bans by IP literal (`1.2.3.4`), peer id, or exact player name. If the peer arrived
    /// through a `RelayHandle`, blocks the underlying relay slot without learning the peer's IP.
    pub fn ban(&self, target: &str) -> String {
        let t = target.trim();
        let mut hub = self.hub.lock().unwrap();
        if let Ok(ip) = t.parse::<IpAddr>() {
            hub.opts.banned_ips.insert(ip);
            let mut count = 0;
            for p in hub.peers.values() {
                if p.from.ip() == ip {
                    p.conn.close(3u32.into(), b"banned");
                    count += 1;
                }
            }
            return format!("banned IP {ip} ({count} disconnected)");
        }
        let id_opt = t.parse::<u16>().ok();
        let matches: Vec<(u16, String, SocketAddr, quinn::Connection)> = hub
            .peers
            .iter()
            .filter(|&(&id, p)| id_opt == Some(id) || p.name.eq_ignore_ascii_case(t))
            .map(|(&id, p)| (id, p.name.clone(), p.from, p.conn.clone()))
            .collect();
        if matches.is_empty() {
            return format!("no player matching {t:?}");
        }
        let mut report = Vec::new();
        for (id, name, from, conn) in matches {
            conn.close(3u32.into(), b"banned");
            if !from.ip().is_loopback() {
                hub.opts.banned_ips.insert(from.ip());
                report.push(format!("banned #{id} {name} (IP {})", from.ip()));
            } else if hub.relay.as_ref().is_some_and(|r| r.block_local_port(from.port(), 300)) {
                report.push(format!("banned relayed #{id} {name} via relay slot (300s)"));
            } else {
                report.push(format!("kicked loopback #{id} {name} (cannot ban loopback IP)"));
            }
        }
        report.join("; ")
    }

    pub fn unban(&self, target: &str) -> bool {
        target.trim().parse::<IpAddr>().is_ok_and(|ip| self.hub.lock().unwrap().opts.banned_ips.remove(&ip))
    }

    pub fn whitelist_add(&self, name: &str) -> bool {
        let clean = clean_raw_name(name).to_ascii_lowercase();
        if clean.is_empty() {
            return false;
        }
        self.hub.lock().unwrap().opts.whitelist.insert(clean)
    }

    pub fn whitelist_remove(&self, name: &str) -> bool {
        let clean = clean_raw_name(name).to_ascii_lowercase();
        self.hub.lock().unwrap().opts.whitelist.remove(&clean)
    }

    pub fn whitelist_list(&self) -> Vec<String> {
        let mut out: Vec<_> = self.hub.lock().unwrap().opts.whitelist.iter().cloned().collect();
        out.sort();
        out
    }
}

/// `quinn::AsyncUdpSocket` wrapper that answers unauthenticated `LOSTAT?` status
/// packets directly on the QUIC port while forwarding all QUIC traffic untouched.
#[derive(Debug)]
struct StatusUdpSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    status: Arc<Mutex<ServerStatus>>,
    status_limit: Mutex<IpRateLimiter>,
}

impl AsyncUdpSocket for StatusUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> std::io::Result<()> {
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<std::io::Result<usize>> {
        loop {
            match self.inner.poll_recv(cx, bufs, meta) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(count)) => {
                    let mut keep = 0usize;
                    for i in 0..count {
                        let len = meta[i].len.min(bufs[i].len());
                        if &bufs[i][..len] == STATUS_REQUEST {
                            if self.status_limit.lock().unwrap().allow(meta[i].addr.ip()) {
                                let reply = encode_status_packet(&self.status.lock().unwrap());
                                let _ = self.inner.try_send(&Transmit {
                                    destination: meta[i].addr,
                                    ecn: None,
                                    contents: &reply,
                                    segment_size: None,
                                    src_ip: meta[i].dst_ip,
                                });
                            }
                            continue;
                        }
                        if keep != i {
                            let (dst_slice, src_slice) = bufs.split_at_mut(i);
                            dst_slice[keep][..len].copy_from_slice(&src_slice[0][..len]);
                            meta[keep] = meta[i];
                        }
                        keep += 1;
                    }
                    if keep > 0 {
                        return Poll::Ready(Ok(keep));
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

/// Binds a QUIC server `Endpoint` whose UDP port also responds to `LOSTAT?` status probes.
pub fn bind_server_with_status(
    addr: SocketAddr,
    server_config: quinn::ServerConfig,
    initial_status: ServerStatus,
) -> std::io::Result<(quinn::Endpoint, Arc<Mutex<ServerStatus>>)> {
    let std_sock = UdpSocket::bind(addr)?;
    let inner = TokioRuntime.wrap_udp_socket(std_sock)?;
    let status = Arc::new(Mutex::new(initial_status));
    let wrapped = Arc::new(StatusUdpSocket {
        inner,
        status: status.clone(),
        status_limit: Mutex::new(IpRateLimiter::new(STATUS_BURST, STATUS_REFILL_PER_SEC)),
    });
    let endpoint = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(server_config),
        wrapped,
        Arc::new(TokioRuntime),
    )?;
    Ok((endpoint, status))
}

/// Serves until the endpoint closes using default options.
pub async fn serve(endpoint: quinn::Endpoint, log: impl Fn(String) + Send + Sync + 'static) {
    let status = Arc::new(Mutex::new(ServerOptions::default().initial_status()));
    let handle = new_handle(ServerOptions::default(), status, None);
    serve_hub(endpoint, handle, log).await;
}

pub fn new_handle(
    opts: ServerOptions,
    status: Arc<Mutex<ServerStatus>>,
    relay: Option<RelayHandle>,
) -> ServerHandle {
    ServerHandle { hub: Arc::new(Mutex::new(Hub::new(opts, status, relay))) }
}

pub async fn serve_hub(
    endpoint: quinn::Endpoint,
    handle: ServerHandle,
    log: impl Fn(String) + Send + Sync + 'static,
) {
    let hub = handle.hub;
    let log = Arc::new(log);
    let race_enabled = hub.lock().unwrap().race.is_some();
    let mut activity = tokio::time::interval(Duration::from_millis(100));
    activity.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let incoming = tokio::select! {
            incoming = endpoint.accept() => incoming,
            _ = activity.tick(), if race_enabled => {
                let mut hub = hub.lock().unwrap();
                let now = Instant::now();
                if let Some(race) = hub.race.as_mut() {
                    let notices = race.tick(now);
                    hub.activity_notices("race", notices);
                }
                continue;
            }
        };
        let Some(incoming) = incoming else { break };
        let from = incoming.remote_address();
        let allowed = hub.lock().unwrap().allow_handshake(from.ip());
        if !allowed {
            incoming.ignore();
            continue;
        }
        let (hub, log) = (hub.clone(), log.clone());
        tokio::spawn(async move {
            match incoming.await {
                Ok(conn) => {
                    let ip = from.ip();
                    {
                        let mut h = hub.lock().unwrap();
                        if !ip.is_loopback() {
                            *h.active_by_ip.entry(ip).or_default() += 1;
                        }
                    }
                    let res = player(conn, &hub, &*log).await;
                    {
                        let mut h = hub.lock().unwrap();
                        if !ip.is_loopback() {
                            if let Some(c) = h.active_by_ip.get_mut(&ip) {
                                *c = c.saturating_sub(1);
                                if *c == 0 {
                                    h.active_by_ip.remove(&ip);
                                }
                            }
                        }
                    }
                    if let Err(e) = res {
                        log(format!("{from}: {e}"));
                    }
                }
                Err(e) => log(format!("{from}: handshake failed: {e}")),
            }
        });
    }
}

async fn reject_and_close(tx: &mut quinn::SendStream, reason: &str) -> std::io::Result<()> {
    finish_reply(tx, &Control::Reject { reason: reason.to_owned() }).await
}

async fn finish_reply(tx: &mut quinn::SendStream, reply: &Control) -> std::io::Result<()> {
    write_control(tx, reply).await?;
    let _ = tx.finish();
    let _ = tokio::time::timeout(JOIN_TIMEOUT, tx.stopped()).await;
    Ok(())
}

async fn player(
    conn: quinn::Connection,
    hub: &Mutex<Hub>,
    log: &(impl Fn(String) + Send + Sync),
) -> std::io::Result<()> {
    let from = conn.remote_address();
    let (mut tx, mut rx, first) = tokio::time::timeout(JOIN_TIMEOUT, async {
        let (tx, mut rx) = conn.accept_bi().await.map_err(std::io::Error::other)?;
        let first = read_control(&mut rx).await?;
        Ok::<_, std::io::Error>((tx, rx, first))
    }).await.map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "waiting for first control frame"))??;
    let (protocol, name, password, key) = match first {
        Control::Hello { protocol, name, password } => (protocol, name, password, None),
        Control::ProfileHello { protocol, name, password, key } => (protocol, name, password, Some(key)),
        Control::DirectoryQuery => {
            let reply = hub.lock().unwrap().directory_status();
            return finish_reply(&mut tx, &reply).await;
        }
        _ => return Err(std::io::Error::other("expected hello or directory query")),
    };
    if protocol != PROTOCOL {
        return reject_and_close(&mut tx, &format!("server speaks protocol {PROTOCOL}, client {protocol}")).await;
    }

    // Join: verify password, whitelist, capacity, then assign id.
    let (control_tx, mut control_rx) = mpsc::channel(CONTROL_QUEUE);
    let attempt = (|| {
        let mut hub = hub.lock().unwrap();
        if hub.opts.banned_ips.contains(&from.ip()) {
            return Err("you are banned from this server");
        }
        if hub.opts.password.as_ref().is_some_and(|expected| !expected.is_empty() && password != *expected) {
            return Err("incorrect server password");
        }
        if !hub.opts.whitelist.is_empty()
            && !hub.opts.whitelist.contains(&clean_raw_name(&name).to_ascii_lowercase())
        {
            return Err("name is not on this server's whitelist");
        }
        if hub.peers.len() >= hub.opts.normalized_max_players() {
            return Err("server is full");
        }
        let profile = if let Some(key) = key {
            let dir = hub.opts.profile_directory.clone().ok_or("online profiles are disabled on this server")?;
            let key_id = key.id();
            if hub.peers.values().any(|peer| peer.profile_id.as_ref() == Some(&key_id)) {
                return Err("this online profile is already connected");
            }
            let position = profile::load(&dir, &key_id).map_err(|error| {
                log(format!("could not load an online profile: {error}"));
                "could not load online profile"
            })?;
            Some((dir, key_id, position))
        } else {
            None
        };
        let peer_id = profile.as_ref().map(|(_, key_id, _)| key_id.clone());
        let position = profile.as_ref().and_then(|(_, _, position)| *position);
        let (id, name) = insert_peer(&mut hub, from, &name, conn.clone(), control_tx, peer_id, position);
        Ok((id, name, profile))
    })();
    let (id, name, profile) = match attempt {
        Ok(joined) => joined,
        Err(reason) => return reject_and_close(&mut tx, reason).await,
    };
    log(format!("{from}: {name:?} joined as {id}"));

    let writer = tokio::spawn(async move {
        while let Some(c) = control_rx.recv().await {
            if write_control(&mut tx, &c).await.is_err() {
                break;
            }
        }
    });

    let mut checkpoint = None;
    let mut last_save = Instant::now();
    let snapshots = async {
        loop {
            match conn.read_datagram().await {
                Ok(bytes) => {
                    let decoded = Datagram::decode(&bytes);
                    if let Ok(Datagram::Ambient { source: 0, frame }) = decoded {
                        let mut hub = hub.lock().unwrap();
                        let now = Instant::now();
                        if id != hub.ambient_source
                            || hub.last_ambient.is_some_and(|(seq, last)| !frame.follows(seq) || now.duration_since(last) < Duration::from_millis(80))
                        {
                            continue;
                        }
                        let Some((state, arrived)) = hub.peers.get(&id).and_then(|peer| peer.latest_state) else { continue };
                        if now.duration_since(arrived) >= Duration::from_secs(1)
                            || frame.peds.iter().flatten().map(|ped| ped.position)
                                .chain(frame.cars.iter().flatten().map(|car| car.position))
                                .any(|position| position.into_iter().zip(state.position)
                                    .map(|(a, b)| (a - b).powi(2)).sum::<f32>() > 100.0_f32.powi(2))
                        {
                            continue;
                        }
                        hub.last_ambient = Some((frame.seq, now));
                        let message = Bytes::from(Datagram::Ambient { source: id, frame }.encode());
                        for (&recipient, peer) in &hub.peers {
                            if recipient != id {
                                let _ = peer.conn.send_datagram(message.clone());
                            }
                        }
                    } else if let Ok(Datagram::Own { state, save_checkpoint }) = decoded {
                        let others: Vec<_> = {
                            let mut hub = hub.lock().unwrap();
                            let Some(peer) = hub.peers.get_mut(&id) else { continue };
                            let now = Instant::now();
                            if !peer.update_state(state, now) {
                                continue;
                            }
                            if let Some(race) = hub.race.as_mut() {
                                let notices = race.movement(id, state, now);
                                hub.activity_notices("race", notices);
                            }
                            hub.peers.iter().filter(|(k, _)| **k != id).map(|(_, p)| p.conn.clone()).collect()
                        };
                        let out = Bytes::from(Datagram::Peer { id, state }.encode());
                        if let Some((dir, key_id, _)) = &profile
                            && save_checkpoint && state.vehicle.is_none() && state.health > 0.0
                            && profile::valid_position(state.position)
                        {
                            checkpoint = Some(state.position);
                            if last_save.elapsed() >= CHECKPOINT_INTERVAL {
                                last_save = Instant::now();
                                if let Err(error) = profile::save(dir, key_id, state.position) {
                                    log(format!("could not checkpoint online position: {error}"));
                                }
                            }
                        }
                        for c in others {
                            let _ = c.send_datagram(out.clone());
                        }
                    }
                }
                Err(e) => return e.to_string(),
            }
        }
    };
    let chats = async {
        loop {
            match read_control(&mut rx).await {
                Ok(Control::SendChat { text }) => {
                    {
                        let mut hub = hub.lock().unwrap();
                        let (verb, args) = text.split_once(char::is_whitespace).unwrap_or((&text, ""));
                        if verb.eq_ignore_ascii_case("/race") {
                            let notices = if args.trim().eq_ignore_ascii_case("where") {
                                let text = hub.peers.get(&id).and_then(|peer| peer.latest_state)
                                    .filter(|(_, at)| at.elapsed() < Duration::from_secs(1))
                                    .map_or_else(|| "Enter free roam to get your coordinates".into(), |(state, _)| {
                                        let [x, y, z] = state.vehicle.map_or(state.position, |vehicle| vehicle.position);
                                        format!("Current position: {x:.2} {y:.2} {z:.2}")
                                    });
                                vec![Notice { recipient: Some(id), text }]
                            } else {
                                hub.race.as_mut().map_or_else(|| vec![Notice {
                                    recipient: Some(id), text: "This server has no race course configured".into(),
                                }], |race| race.command(id, &name, args.trim(), Instant::now()))
                            };
                            hub.activity_notices("race", notices);
                        } else {
                            let frame = Control::Chat { id, name: name.clone(), text };
                            for p in hub.peers.values() {
                                p.send_control(frame.clone());
                            }
                        }
                    }
                    // Throttle chat without delaying this player's movement snapshots.
                    tokio::time::sleep(CHAT_INTERVAL).await;
                }
                Ok(Control::SetWorld(world)) => {
                    let frame = Control::World(world);
                    {
                        let mut hub = hub.lock().unwrap();
                        hub.world = Some(world);
                        for p in hub.peers.values() {
                            p.send_control(frame.clone());
                        }
                    }
                    tokio::time::sleep(CHAT_INTERVAL).await;
                }
                Ok(Control::SetMission(phase)) => {
                    {
                        let mut hub = hub.lock().unwrap();
                        if hub.mission_host == Some(id) && hub.mission_phase != phase {
                            hub.set_mission(phase);
                        }
                    }
                    tokio::time::sleep(CHAT_INTERVAL).await;
                }
                Ok(Control::ObserveMission { host, revision, phase }) => {
                    {
                        let mut hub = hub.lock().unwrap();
                        if id != host && hub.mission_host == Some(host) && hub.mission_revision == revision
                            && let Some(host_phase) = hub.mission_phase
                        {
                            let ready = phase.is_some_and(|guest| guest.program == host_phase.program && guest.phase == host_phase.phase);
                            let changed = if ready { hub.mission_ready.insert(id) } else { hub.mission_ready.remove(&id) };
                            if changed { hub.broadcast_mission(); }
                        }
                    }
                    tokio::time::sleep(CHAT_INTERVAL).await;
                }
                Ok(Control::SendHit { target, weapon, .. }) => {
                    let mut hub = hub.lock().unwrap();
                    if let Some(frame) = hub.validate_hit(id, target, weapon, Instant::now()) {
                        for p in hub.peers.values() {
                            p.send_control(frame.clone());
                        }
                    }
                }
                Ok(Control::FoundSecret { zone }) => {
                    let frame = Control::SecretFound { id, zone };
                    {
                        let mut hub = hub.lock().unwrap();
                        if let Some(peer) = hub.peers.get_mut(&id) {
                            if peer.discovered_zones.contains(&zone) {
                                peer.send_control(frame);
                            } else if peer.discovered_zones.len() < MAX_SECRET_ZONES {
                                peer.discovered_zones.insert(zone);
                                for p in hub.peers.values() {
                                    p.send_control(frame.clone());
                                }
                            }
                        }
                    }
                    tokio::time::sleep(CHAT_INTERVAL).await;
                }
                Ok(_) => return "unexpected client control frame".into(),
                Err(e) => return format!("control: {e}"),
            }
        }
    };
    let reason = tokio::select! {
        reason = snapshots => reason,
        reason = chats => reason,
    };

    // Leave.
    if let (Some((dir, key_id, _)), Some(position)) = (profile, checkpoint) {
        if let Err(error) = profile::save(&dir, &key_id, position) {
            log(format!("could not save online position on leave: {error}"));
        }
    }
    {
        let mut hub = hub.lock().unwrap();
        hub.peers.remove(&id);
        if let Some(race) = hub.race.as_mut() {
            let notices = race.depart(id);
            hub.activity_notices("race", notices);
        }
        for p in hub.peers.values() {
            p.send_control(Control::Left { id });
        }
        if hub.mission_host == Some(id) {
            hub.mission_host = hub.peers.keys().copied().min();
            hub.set_mission(None);
        } else if hub.mission_ready.remove(&id) {
            hub.broadcast_mission();
        }
        hub.assign_ambient_source();
        hub.sync_status();
    }
    writer.abort();
    log(format!("{from}: {name:?} ({id}) left: {reason}"));
    Ok(())
}

fn insert_peer(
    hub: &mut Hub,
    from: SocketAddr,
    raw_name: &str,
    conn: quinn::Connection,
    control: mpsc::Sender<Control>,
    profile_id: Option<String>,
    position: Option<[f32; 3]>,
) -> (u16, String) {
    let id = loop {
        hub.next_id = hub.next_id.wrapping_add(1);
        if hub.next_id != 0 && !hub.peers.contains_key(&hub.next_id) {
            break hub.next_id;
        }
    };
    let name = clean_name(raw_name, id);
    control.try_send(match position {
        Some(position) => Control::ProfileWelcome { id, position },
        None => Control::Welcome { id },
    }).ok();
    if let Some(world) = hub.world {
        control.try_send(Control::World(world)).ok();
    }
    for (&hash, &open) in &hub.doors {
        control.try_send(Control::Door { hash, open }).ok();
    }
    for arena in &hub.opts.arenas {
        control.try_send(Control::Arena(arena.clone())).ok();
    }
    for (&other, p) in &hub.peers {
        control.try_send(Control::Joined { id: other, name: p.name.clone() }).ok();
        p.send_control(Control::Joined { id, name: name.clone() });
    }
    hub.peers.insert(id, Peer {
        name: name.clone(), from, conn, control, latest_state: None, last_hit: None,
        profile_id, discovered_zones: HashSet::new(),
    });
    if !hub.opts.public {
        hub.mission_host.get_or_insert(id);
        if let Some(frame) = hub.mission_frame() {
            hub.peers[&id].send_control(frame);
        }
    }
    if !hub.assign_ambient_source() && hub.ambient_source != 0 {
        hub.peers[&id].send_control(Control::AmbientSource { id: hub.ambient_source });
    }
    hub.sync_status();
    (id, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(clean_name("  Lucía \n", 3), "Lucía");
        assert_eq!(clean_name("\u{7}", 3), "player 3");
        assert_eq!(clean_name(&"x".repeat(50), 1).len(), 32);
    }

    #[test]
    fn public_safeguards_reject_naked_ip_and_missing_relay() {
        let bare = ServerOptions { public: true, ..Default::default() };
        assert!(validate_server_options(&bare).is_err());

        let raw_ip = ServerOptions {
            public: true,
            tunnel_address: Some("203.0.113.10:7788".into()),
            pvp: false,
            ..Default::default()
        };
        assert!(validate_server_options(&raw_ip).is_err());

        let with_host = ServerOptions {
            public: true,
            tunnel_address: Some("online.example.invalid:7788".into()),
            pvp: false,
            ..Default::default()
        };
        assert!(validate_server_options(&with_host).is_ok());

        let with_relay = ServerOptions {
            public: true,
            relay: Some("relay.example.invalid:7790".into()),
            pvp: false,
            ..Default::default()
        };
        assert!(validate_server_options(&with_relay).is_ok());

        let public_pvp = ServerOptions {
            public: true,
            relay: Some("relay.example.invalid:7790".into()),
            ..Default::default()
        };
        assert!(validate_server_options(&public_pvp).unwrap_err().contains("--no-pvp"));
    }

    #[test]
    fn player_cap_matches_the_project_goal() {
        assert_eq!(MAX_PLAYERS, 8);
        assert!(validate_server_options(&ServerOptions { max_players: 9, ..Default::default() }).is_err());
    }
}
