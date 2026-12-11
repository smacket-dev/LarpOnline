//! The client: connects, says hello, sends the local player's state 20
//! times a second, and reports what the server says. [`spawn`] runs it on
//! a thread of its own and reconnects after a drop.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc;

use crate::browser::InviteCode;
use crate::proto::{AmbientFrame, Control, Datagram, LocalState, MissionPhase, PROTOCOL, State, WorldState, read_control, valid_chat, valid_hit, valid_secret, valid_world, write_control};
use crate::tls;

pub const SEND_INTERVAL: Duration = Duration::from_millis(50);
const CLOSE_GRACE: Duration = Duration::from_millis(750);
const OUTGOING_QUEUE: usize = 32;
type ControlOutbox = Mutex<Option<mpsc::Sender<Control>>>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// `host:port` or `larp://host:port?pin=...`.
    pub server: String,
    pub name: String,
    /// The server's certificate fingerprint; `None` accepts any (and
    /// reports it in [`Event::Connected`]).
    pub fingerprint: Option<String>,
    /// Optional server join password.
    pub password: Option<String>,
    /// Optional personal checkpoint key for the explicitly pinned server.
    pub profile_key: Option<crate::profile::Key>,
}

impl Config {
    /// Resolves any `larp://` invite URL embedded in `server` while preserving explicit pins/passwords.
    pub fn resolve_invite(&self) -> Result<Self, String> {
        let inv = InviteCode::parse(&self.server)?;
        Ok(Self {
            server: inv.server,
            name: self.name.clone(),
            fingerprint: self.fingerprint.clone().or(inv.fingerprint),
            password: self.password.clone().or(inv.password),
            profile_key: self.profile_key,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Connecting(SocketAddr),
    Connected { id: u16, fingerprint: String, pinned: bool },
    ProfilePosition([f32; 3]),
    Joined { id: u16, name: String },
    Left { id: u16 },
    Chat { id: u16, name: String, text: String },
    World(WorldState),
    Door { hash: u64, open: bool },
    AmbientSource(u16),
    Ambient { source: u16, frame: AmbientFrame },
    Arena(crate::arena::Arena),
    Mission { host: u16, revision: u32, phase: Option<MissionPhase>, ready: Vec<u16> },
    Hit { attacker: u16, target: u16, weapon: u32, amount: f32 },
    SecretFound { id: u16, zone: u32 },
    Peer { id: u16, state: State },
    Disconnected(String),
}

/// The local player: position, heading, and optional vehicle, or `None` while loading.
pub type Local = dyn Fn() -> Option<LocalState> + Send + Sync;

/// One connection, from connect to drop. Returns why it ended.
pub async fn session(config: &Config, local: &Local, events: &(dyn Fn(Event) + Send + Sync)) -> String {
    session_until(config, local, events, &AtomicBool::new(false)).await
}

async fn wait_for_stop(stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        tokio::time::sleep(SEND_INTERVAL).await;
    }
}

/// [`session`], ending cleanly (the server tells the others) once `stop` is set.
pub async fn session_until(
    config: &Config,
    local: &Local,
    events: &(dyn Fn(Event) + Send + Sync),
    stop: &AtomicBool,
) -> String {
    session_with_chat(config, local, events, stop, None).await
}

async fn session_with_chat(
    config: &Config,
    local: &Local,
    events: &(dyn Fn(Event) + Send + Sync),
    stop: &AtomicBool,
    outbox: Option<&ControlOutbox>,
) -> String {
    let effective = match config.resolve_invite() {
        Ok(c) => c,
        Err(e) => return format!("invite: {e}"),
    };
    if effective.profile_key.is_some() && effective.fingerprint.is_none() {
        return "online profiles require a pinned server fingerprint".into();
    }
    let resolved = tokio::select! {
        biased;
        _ = wait_for_stop(stop) => return "left".into(),
        result = tokio::net::lookup_host(&effective.server) => result,
    };
    let addr = match resolved.map(|mut addresses| addresses.next()) {
        Ok(Some(a)) => a,
        Ok(None) => return format!("{}: no address", effective.server),
        Err(e) => return format!("{}: {e}", effective.server),
    };
    events(Event::Connecting(addr));
    let bind: SocketAddr = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }.parse().unwrap();
    let mut endpoint = match quinn::Endpoint::client(bind) {
        Ok(e) => e,
        Err(e) => return format!("socket: {e}"),
    };
    let seen = Arc::new(Mutex::new(None));
    endpoint.set_default_client_config(tls::client_config(effective.fingerprint.clone(), seen.clone()));
    let connecting = match endpoint.connect(addr, tls::SERVER_NAME) {
        Ok(connecting) => connecting,
        Err(e) => return format!("connect: {e}"),
    };
    let connected = tokio::select! {
        biased;
        _ = wait_for_stop(stop) => Err("left".into()),
        result = connecting => result.map_err(|e| format!("connect: {e}")),
    };
    let result = match connected {
        Ok(conn) => {
            let fingerprint = seen.lock().unwrap().clone().unwrap_or_default();
            let reason = tokio::select! {
                biased;
                _ = wait_for_stop(stop) => "left".into(),
                reason = run(&conn, &effective, local, events, fingerprint, outbox) => reason,
            };
            if let Some(outbox) = outbox {
                *outbox.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            conn.close(0u32.into(), b"bye");
            reason
        }
        Err(reason) => reason,
    };
    endpoint.close(0u32.into(), b"bye");
    let _ = tokio::time::timeout(CLOSE_GRACE, endpoint.wait_idle()).await;
    result
}

async fn run(
    conn: &quinn::Connection,
    config: &Config,
    local: &Local,
    events: &(dyn Fn(Event) + Send + Sync),
    fingerprint: String,
    outbox: Option<&ControlOutbox>,
) -> String {
    let (mut tx, mut rx) = match conn.open_bi().await {
        Ok(s) => s,
        Err(e) => return format!("stream: {e}"),
    };
    let hello = match config.profile_key {
        Some(key) => Control::ProfileHello {
            protocol: PROTOCOL,
            name: config.name.clone(),
            password: config.password.clone().unwrap_or_default(),
            key,
        },
        None => Control::Hello {
            protocol: PROTOCOL,
            name: config.name.clone(),
            password: config.password.clone().unwrap_or_default(),
        },
    };
    if let Err(e) = write_control(&mut tx, &hello).await {
        return format!("hello: {e}");
    }
    let (id, position) = match read_control(&mut rx).await {
        Ok(Control::Welcome { id }) => (id, None),
        Ok(Control::ProfileWelcome { id, position }) if config.profile_key.is_some() => (id, Some(position)),
        Ok(Control::Reject { reason }) => return format!("rejected: {reason}"),
        Ok(_) => return "unexpected welcome frame".into(),
        Err(e) => return format!("welcome: {e}"),
    };
    let (out_tx, mut out_rx) = mpsc::channel(OUTGOING_QUEUE);
    if let Some(outbox) = outbox {
        *outbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(out_tx);
    }
    events(Event::Connected { id, fingerprint, pinned: config.fingerprint.is_some() });
    if let Some(position) = position {
        events(Event::ProfilePosition(position));
    }
    // Keep a partially read frame intact across snapshot ticks and datagrams.
    // The control reader is dropped only when the entire connection ends.
    let controls = async {
        loop {
            match read_control(&mut rx).await {
                Ok(Control::Joined { id, name }) => events(Event::Joined { id, name }),
                Ok(Control::Left { id }) => events(Event::Left { id }),
                Ok(Control::Chat { id, name, text }) => events(Event::Chat { id, name, text }),
                Ok(Control::World(world)) => events(Event::World(world)),
                Ok(Control::Door { hash, open }) => events(Event::Door { hash, open }),
                Ok(Control::AmbientSource { id }) => events(Event::AmbientSource(id)),
                Ok(Control::Arena(arena)) => events(Event::Arena(arena)),
                Ok(Control::Mission { host, revision, phase, ready }) => events(Event::Mission { host, revision, phase, ready }),
                Ok(Control::Hit { attacker, target, weapon, amount }) => {
                    events(Event::Hit { attacker, target, weapon, amount });
                }
                Ok(Control::SecretFound { id, zone }) => events(Event::SecretFound { id, zone }),
                Ok(_) => {}
                Err(e) => return format!("control: {e}"),
            }
        }
    };
    let snapshots = async {
        let mut seq = 0u32;
        let mut last_ambient = None;
        let mut send = tokio::time::interval(SEND_INTERVAL);
        send.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = send.tick() => {
                    if let Some(l) = local() {
                        seq = seq.wrapping_add(1);
                        let state = State {
                            seq,
                            position: l.position,
                            heading: l.heading,
                            model: l.model,
                            weapon: l.weapon,
                            health: l.health,
                            combat_flags: l.combat_flags,
                            vehicle: l.vehicle,
                        };
                        let d = Datagram::Own { state, save_checkpoint: l.save_checkpoint };
                        let _ = conn.send_datagram(Bytes::from(d.encode()));
                        if let Some(frame) = l.ambient
                            && last_ambient != Some(frame.seq)
                        {
                            last_ambient = Some(frame.seq);
                            let message = Datagram::Ambient { source: 0, frame };
                            let _ = conn.send_datagram(Bytes::from(message.encode()));
                        }
                    }
                }
                d = conn.read_datagram() => match d {
                    Ok(bytes) => {
                        match Datagram::decode(&bytes) {
                            Ok(Datagram::Peer { id, state }) => events(Event::Peer { id, state }),
                            Ok(Datagram::Ambient { source, frame }) if source != 0 => events(Event::Ambient { source, frame }),
                            _ => {}
                        }
                    }
                    Err(e) => return e.to_string(),
                }
            }
        }
    };
    let outgoing = async {
        while let Some(frame) = out_rx.recv().await {
            if let Err(e) = write_control(&mut tx, &frame).await {
                return format!("control send: {e}");
            }
        }
        // No sender means this connection only receives control events.
        std::future::pending().await
    };
    tokio::select! {
        reason = controls => reason,
        reason = snapshots => reason,
        reason = outgoing => reason,
    }
}

/// A client running on its own thread; [`Client::stop`] leaves the server.
pub struct Client {
    stop: Arc<AtomicBool>,
    outbox: Arc<ControlOutbox>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Client {
    fn queue_control(&self, frame: Control) -> Result<(), &'static str> {
        let outbox = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sender) = outbox.as_ref() else { return Err("the relay is not connected") };
        sender.try_send(frame).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => "the control queue is full",
            mpsc::error::TrySendError::Closed(_) => "the relay is not connected",
        })
    }

    /// Queues a chat line for the current connection only.
    pub fn send_chat(&self, text: &str) -> Result<(), &'static str> {
        if !valid_chat(text) {
            return Err("chat must be printable, non-empty, and at most 200 UTF-8 bytes");
        }
        self.queue_control(Control::SendChat { text: text.to_owned() })
    }

    /// Queues a world time/weather update for all players in the session.
    pub fn send_world(&self, world: WorldState) -> Result<(), &'static str> {
        if !valid_world(world) {
            return Err("clock hour must be 0..23 and minute 0..59");
        }
        self.queue_control(Control::SetWorld(world))
    }

    pub fn send_mission(&self, phase: Option<MissionPhase>) -> Result<(), &'static str> {
        if phase.is_some_and(|phase| !phase.is_valid()) {
            return Err("invalid native mission phase");
        }
        self.queue_control(Control::SetMission(phase))
    }

    pub fn observe_mission(&self, host: u16, revision: u32, phase: Option<MissionPhase>) -> Result<(), &'static str> {
        if phase.is_some_and(|phase| !phase.is_valid()) {
            return Err("invalid observed mission phase");
        }
        self.queue_control(Control::ObserveMission { host, revision, phase })
    }

    /// Reports a weapon hit on remote peer `target`.
    pub fn send_hit(&self, target: u16, weapon: u32, amount: f32) -> Result<(), &'static str> {
        if !valid_hit(target, amount) {
            return Err("hit requires a valid target id and positive finite damage");
        }
        self.queue_control(Control::SendHit { target, weapon, amount })
    }

    /// Reports discovery of a configured secret zone to the current session.
    pub fn send_secret(&self, zone: u32) -> Result<(), &'static str> {
        if !valid_secret(zone) {
            return Err("secret zone requires a non-zero id");
        }
        self.queue_control(Control::FoundSecret { zone })
    }

    /// Leaves the server and waits for the thread to end.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Runs the client on a thread of its own, reconnecting with backoff, until stopped.
pub fn spawn(config: Config, local: Box<Local>, events: Box<dyn Fn(Event) + Send + Sync>) -> std::io::Result<Client> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let outbox = Arc::new(Mutex::new(None));
    let outbox_ref = outbox.clone();
    let thread = std::thread::Builder::new().name("larp-online net".into()).spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
        rt.block_on(async {
            let mut backoff = Duration::from_secs(2);
            while !flag.load(Ordering::Acquire) {
                let started = tokio::time::Instant::now();
                let why = session_with_chat(&config, &*local, &*events, &flag, Some(&outbox_ref)).await;
                events(Event::Disconnected(why));
                if started.elapsed() > Duration::from_secs(30) {
                    backoff = Duration::from_secs(2);
                }
                if tokio::time::timeout(backoff, wait_for_stop(&flag)).await.is_ok() {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        });
        // The system resolver can still be running after its async wait is cancelled.
        rt.shutdown_background();
    })?;
    Ok(Client { stop, outbox, thread: Some(thread) })
}
