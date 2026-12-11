//! The wire protocol, version [`PROTOCOL`].
//!
//! * **Control stream:** the client opens one bidirectional stream and sends
//!   [`Hello`](Control::Hello); the server answers with
//!   [`Welcome`](Control::Welcome) or [`Reject`](Control::Reject), then
//!   reports others joining and leaving and relays chat. Frames are a `u16` length, then a
//!   tag byte and the fields.
//! * **Datagrams (unreliable):** a client sends its own [`State`] about 20
//!   times a second; the server relays it to everyone else tagged with the
//!   sender's id ([`Datagram::Peer`]).
//!
//! Little-endian throughout; strings are a `u8` length and UTF-8.

pub const PROTOCOL: u16 = 18;
pub const AMBIENT_LIMIT: usize = 8;
pub const TRAFFIC_LIMIT: usize = 6;
pub const TRAFFIC_SEATS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmbientPed {
    pub id: u32,
    pub model: u64,
    pub position: [f32; 3],
    pub heading: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrafficCar {
    pub id: u32,
    pub model: u64,
    pub position: [f32; 3],
    pub quat: [f32; 4],
    pub velocity: [f32; 3],
    /// Model asset hashes indexed by seat. Zero denotes an empty seat.
    pub occupants: [u64; TRAFFIC_SEATS],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmbientFrame {
    pub seq: u32,
    pub peds: [Option<AmbientPed>; AMBIENT_LIMIT],
    pub cars: [Option<TrafficCar>; TRAFFIC_LIMIT],
}

impl AmbientFrame {
    pub fn follows(self, previous: u32) -> bool {
        let delta = self.seq.wrapping_sub(previous);
        delta != 0 && delta < 0x8000_0000
    }
}
pub const MAX_MANAGED_DOORS: usize = 16;
pub const MAX_VEHICLE_SEAT: u8 = 15;
// Keep TLS negotiation stable so older clients can receive a version rejection in Hello.
pub const ALPN: &[u8] = b"larp-online/1";
pub const MAX_NAME: usize = 32;
pub const MAX_CHAT_BYTES: usize = 200;
pub const MAX_SECRET_ZONES: usize = 512;
const MAX_CONTROL_BYTES: usize = 1 + 2 + 32 + 2 * (1 + u8::MAX as usize);

pub fn valid_chat(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_CHAT_BYTES && !text.chars().any(char::is_control)
}

pub const UNARMED_HASH: u32 = 0xa271_9263;
pub const COMBAT_AIM: u8 = 1 << 0;
pub const COMBAT_FIRE: u8 = 1 << 1;

pub fn valid_hit(target: u16, amount: f32) -> bool {
    target != 0 && amount.is_finite() && amount > 0.0 && amount <= 500.0
}

pub fn valid_secret(zone: u32) -> bool {
    zone != 0
}

/// Synced world clock and weather state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldState {
    pub hour: u8,
    pub minute: u8,
    /// Weather type JOAAT hash, or `0` to leave unchanged.
    pub weather: u32,
}

pub fn valid_world(w: WorldState) -> bool {
    w.hour < 24 && w.minute < 60
}

pub const PROLOGUE_PROGRAM: u32 = 0xb5dd_d565;
// State IDs declared by the supported build's introprologue script layout.
const PROLOGUE_PHASES: [u32; 11] = [
    0x08f2_445f, 0x2ed3_a984, 0x88de_9033, 0x0875_4e45, 0xc44a_908a, 0x3aef_206e,
    0x1e76_19cc, 0x2396_37d7, 0xe925_3f66, 0x5d40_b28d, 0xdeba_5d58,
];

/// Current phase of a native mission instance in the host's game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissionPhase {
    pub program: u32,
    pub instance: u32,
    pub phase: u32,
}

impl MissionPhase {
    pub fn is_valid(self) -> bool {
        self.program == PROLOGUE_PROGRAM && self.instance != 0 && PROLOGUE_PHASES.contains(&self.phase)
    }
}

/// A player's vehicle snapshot while riding or driving.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleState {
    pub id: u32,
    /// Stable vehicle model asset hash, or zero when unavailable.
    pub model: u64,
    pub seat: u8,
    pub position: [f32; 3],
    pub quat: [f32; 4],
    pub velocity: [f32; 3],
}

/// The local player's state sampled for network transmission.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LocalState {
    pub position: [f32; 3],
    pub heading: f32,
    /// Stable asset hash of the local character's model.
    pub model: Option<u64>,
    pub weapon: u32,
    pub health: f32,
    pub combat_flags: u8,
    pub vehicle: Option<VehicleState>,
    /// This state can replace the current online position checkpoint.
    pub save_checkpoint: bool,
    pub ambient: Option<AmbientFrame>,
}

/// A player's state as one snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct State {
    /// Increases with every snapshot a client sends; older ones are dropped.
    pub seq: u32,
    pub position: [f32; 3],
    /// Radians.
    pub heading: f32,
    /// Stable asset hash of the remote character's model.
    pub model: Option<u64>,
    pub weapon: u32,
    pub health: f32,
    pub combat_flags: u8,
    pub vehicle: Option<VehicleState>,
}

impl State {
    /// Sequence comparison with wraparound. A difference of half the range
    /// is ambiguous and does not advance the stream.
    pub fn is_newer_than(&self, previous: &Self) -> bool {
        (1..=u32::MAX / 2).contains(&self.seq.wrapping_sub(previous.seq))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Hello { protocol: u16, name: String, password: String },
    Welcome { id: u16 },
    Reject { reason: String },
    Joined { id: u16, name: String },
    Left { id: u16 },
    SendChat { text: String },
    Chat { id: u16, name: String, text: String },
    SetWorld(WorldState),
    World(WorldState),
    SendHit { target: u16, weapon: u32, amount: f32 },
    Hit { attacker: u16, target: u16, weapon: u32, amount: f32 },
    FoundSecret { zone: u32 },
    SecretFound { id: u16, zone: u32 },
    DirectoryQuery,
    DirectoryStatus { protocol: u16, players: u8, max_players: u8 },
    ProfileHello { protocol: u16, name: String, password: String, key: crate::profile::Key },
    ProfileWelcome { id: u16, position: [f32; 3] },
    Door { hash: u64, open: bool },
    AmbientSource { id: u16 },
    Arena(crate::arena::Arena),
    SetMission(Option<MissionPhase>),
    Mission { host: u16, revision: u32, phase: Option<MissionPhase>, ready: Vec<u16> },
    ObserveMission { host: u16, revision: u32, phase: Option<MissionPhase> },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Datagram {
    /// Client to server: my state.
    Own { state: State, save_checkpoint: bool },
    /// Server to client: player `id`'s state.
    Peer { id: u16, state: State },
    Ambient { source: u16, frame: AmbientFrame },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        let (head, rest) = self.0.split_first_chunk::<N>().ok_or(Malformed)?;
        self.0 = rest;
        Ok(*head)
    }
    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, Malformed> {
        Ok(u16::from_le_bytes(self.take()?))
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    fn f32(&mut self) -> Result<f32, Malformed> {
        Ok(f32::from_le_bytes(self.take()?))
    }
    fn string(&mut self) -> Result<String, Malformed> {
        let n = self.u8()? as usize;
        if self.0.len() < n {
            return Err(Malformed);
        }
        let (s, rest) = self.0.split_at(n);
        self.0 = rest;
        String::from_utf8(s.to_vec()).map_err(|_| Malformed)
    }
    fn chat(&mut self) -> Result<String, Malformed> {
        let text = self.string()?;
        valid_chat(&text).then_some(text).ok_or(Malformed)
    }
    fn world(&mut self) -> Result<WorldState, Malformed> {
        let w = WorldState { hour: self.u8()?, minute: self.u8()?, weather: self.u32()? };
        valid_world(w).then_some(w).ok_or(Malformed)
    }
    fn mission(&mut self) -> Result<Option<MissionPhase>, Malformed> {
        match self.u8()? {
            0 => Ok(None),
            1 => {
                let state = MissionPhase { program: self.u32()?, instance: self.u32()?, phase: self.u32()? };
                state.is_valid().then_some(Some(state)).ok_or(Malformed)
            }
            _ => Err(Malformed),
        }
    }
    fn state(&mut self) -> Result<State, Malformed> {
        let seq = self.u32()?;
        let position = [self.f32()?, self.f32()?, self.f32()?];
        let heading = self.f32()?;
        let model = match self.u8()? {
            0 => None,
            1 => Some(u64::from_le_bytes(self.take()?)),
            _ => return Err(Malformed),
        };
        let weapon = self.u32()?;
        let health = self.f32()?;
        let combat_flags = self.u8()?;
        if position.iter().chain([&heading, &health]).any(|f| !f.is_finite()) || health < 0.0 {
            return Err(Malformed);
        }
        let vehicle = match self.u8()? {
            0 => None,
            1 => {
                let id = self.u32()?;
                let model = u64::from_le_bytes(self.take()?);
                let seat = self.u8()?;
                let vp = [self.f32()?, self.f32()?, self.f32()?];
                let quat = [self.f32()?, self.f32()?, self.f32()?, self.f32()?];
                let velocity = [self.f32()?, self.f32()?, self.f32()?];
                if id == 0 || seat > MAX_VEHICLE_SEAT
                    || vp.iter().chain(&quat).chain(&velocity).any(|f| !f.is_finite())
                    || quat.iter().map(|q| q * q).sum::<f32>() < 1e-6
                {
                    return Err(Malformed);
                }
                Some(VehicleState { id, model, seat, position: vp, quat, velocity })
            }
            _ => return Err(Malformed),
        };
        Ok(State { seq, position, heading, model, weapon, health, combat_flags, vehicle })
    }
    fn end(&self) -> Result<(), Malformed> {
        self.0.is_empty().then_some(()).ok_or(Malformed)
    }
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    // Truncate on a character boundary to what a u8 length holds.
    let mut end = s.len().min(255);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    out.push(end as u8);
    out.extend_from_slice(&s.as_bytes()[..end]);
}

fn put_state(out: &mut Vec<u8>, s: &State) {
    out.extend_from_slice(&s.seq.to_le_bytes());
    for f in s.position.iter().chain([&s.heading]) {
        out.extend_from_slice(&f.to_le_bytes());
    }
    match s.model {
        None => out.push(0),
        Some(model) => {
            out.push(1);
            out.extend_from_slice(&model.to_le_bytes());
        }
    }
    out.extend_from_slice(&s.weapon.to_le_bytes());
    out.extend_from_slice(&s.health.to_le_bytes());
    out.push(s.combat_flags);
    match s.vehicle {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&v.id.to_le_bytes());
            out.extend_from_slice(&v.model.to_le_bytes());
            out.push(v.seat);
            for f in v.position.iter().chain(&v.quat).chain(&v.velocity) {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
    }
}

fn put_world(out: &mut Vec<u8>, w: WorldState) {
    out.push(w.hour);
    out.push(w.minute);
    out.extend_from_slice(&w.weather.to_le_bytes());
}

fn put_mission(out: &mut Vec<u8>, state: Option<MissionPhase>) {
    out.push(u8::from(state.is_some()));
    if let Some(state) = state {
        for value in [state.program, state.instance, state.phase] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
}

impl Control {
    /// The frame's body (tag and fields), without the length prefix.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Control::Hello { protocol, name, password } => {
                out.push(1);
                out.extend_from_slice(&protocol.to_le_bytes());
                put_string(&mut out, name);
                put_string(&mut out, password);
            }
            Control::Welcome { id } => {
                out.push(2);
                out.extend_from_slice(&id.to_le_bytes());
            }
            Control::Reject { reason } => {
                out.push(3);
                put_string(&mut out, reason);
            }
            Control::Joined { id, name } => {
                out.push(4);
                out.extend_from_slice(&id.to_le_bytes());
                put_string(&mut out, name);
            }
            Control::Left { id } => {
                out.push(5);
                out.extend_from_slice(&id.to_le_bytes());
            }
            Control::SendChat { text } => {
                out.push(6);
                put_string(&mut out, text);
            }
            Control::Chat { id, name, text } => {
                out.push(7);
                out.extend_from_slice(&id.to_le_bytes());
                put_string(&mut out, name);
                put_string(&mut out, text);
            }
            Control::SetWorld(w) => {
                out.push(8);
                put_world(&mut out, *w);
            }
            Control::World(w) => {
                out.push(9);
                put_world(&mut out, *w);
            }
            Control::SendHit { target, weapon, amount } => {
                out.push(10);
                out.extend_from_slice(&target.to_le_bytes());
                out.extend_from_slice(&weapon.to_le_bytes());
                out.extend_from_slice(&amount.to_le_bytes());
            }
            Control::Hit { attacker, target, weapon, amount } => {
                out.push(11);
                out.extend_from_slice(&attacker.to_le_bytes());
                out.extend_from_slice(&target.to_le_bytes());
                out.extend_from_slice(&weapon.to_le_bytes());
                out.extend_from_slice(&amount.to_le_bytes());
            }
            Control::FoundSecret { zone } => {
                out.push(12);
                out.extend_from_slice(&zone.to_le_bytes());
            }
            Control::SecretFound { id, zone } => {
                out.push(13);
                out.extend_from_slice(&id.to_le_bytes());
                out.extend_from_slice(&zone.to_le_bytes());
            }
            Control::DirectoryQuery => out.push(14),
            Control::DirectoryStatus { protocol, players, max_players } => {
                out.push(15);
                out.extend_from_slice(&protocol.to_le_bytes());
                out.extend_from_slice(&[*players, *max_players]);
            }
            Control::ProfileHello { protocol, name, password, key } => {
                out.push(16);
                out.extend_from_slice(&protocol.to_le_bytes());
                out.extend_from_slice(&key.0);
                put_string(&mut out, name);
                put_string(&mut out, password);
            }
            Control::ProfileWelcome { id, position } => {
                out.push(17);
                out.extend_from_slice(&id.to_le_bytes());
                for axis in position {
                    out.extend_from_slice(&axis.to_le_bytes());
                }
            }
            Control::Door { hash, open } => {
                out.push(18);
                out.extend_from_slice(&hash.to_le_bytes());
                out.push(u8::from(*open));
            }
            Control::AmbientSource { id } => {
                out.push(19);
                out.extend_from_slice(&id.to_le_bytes());
            }
            Control::Arena(arena) => {
                out.push(20);
                put_string(&mut out, &arena.name);
                for value in arena.min.into_iter().chain(arena.max) {
                    out.extend_from_slice(&value.to_le_bytes());
                }
            }
            Control::SetMission(phase) => {
                out.push(21);
                put_mission(&mut out, *phase);
            }
            Control::Mission { host, revision, phase, ready } => {
                out.push(22);
                out.extend_from_slice(&host.to_le_bytes());
                out.extend_from_slice(&revision.to_le_bytes());
                put_mission(&mut out, *phase);
                out.push(ready.len() as u8);
                for id in ready {
                    out.extend_from_slice(&id.to_le_bytes());
                }
            }
            Control::ObserveMission { host, revision, phase } => {
                out.push(23);
                out.extend_from_slice(&host.to_le_bytes());
                out.extend_from_slice(&revision.to_le_bytes());
                put_mission(&mut out, *phase);
            }
        }
        out
    }

    pub fn decode(body: &[u8]) -> Result<Control, Malformed> {
        let mut r = Reader(body);
        let c = match r.u8()? {
            1 => Control::Hello { protocol: r.u16()?, name: r.string()?, password: r.string()? },
            2 => Control::Welcome { id: r.u16()? },
            3 => Control::Reject { reason: r.string()? },
            4 => Control::Joined { id: r.u16()?, name: r.string()? },
            5 => Control::Left { id: r.u16()? },
            6 => Control::SendChat { text: r.chat()? },
            7 => Control::Chat { id: r.u16()?, name: r.string()?, text: r.chat()? },
            8 => Control::SetWorld(r.world()?),
            9 => Control::World(r.world()?),
            10 => {
                let target = r.u16()?;
                let weapon = r.u32()?;
                let amount = r.f32()?;
                if !valid_hit(target, amount) {
                    return Err(Malformed);
                }
                Control::SendHit { target, weapon, amount }
            }
            11 => {
                let attacker = r.u16()?;
                let target = r.u16()?;
                let weapon = r.u32()?;
                let amount = r.f32()?;
                if attacker == 0 || !valid_hit(target, amount) {
                    return Err(Malformed);
                }
                Control::Hit { attacker, target, weapon, amount }
            }
            12 => {
                let zone = r.u32()?;
                valid_secret(zone).then_some(Control::FoundSecret { zone }).ok_or(Malformed)?
            }
            13 => {
                let id = r.u16()?;
                let zone = r.u32()?;
                (id != 0 && valid_secret(zone)).then_some(Control::SecretFound { id, zone }).ok_or(Malformed)?
            }
            14 => Control::DirectoryQuery,
            15 => Control::DirectoryStatus { protocol: r.u16()?, players: r.u8()?, max_players: r.u8()? },
            16 => Control::ProfileHello { protocol: r.u16()?, key: crate::profile::Key(r.take()?), name: r.string()?, password: r.string()? },
            17 => {
                let id = r.u16()?;
                let position = [r.f32()?, r.f32()?, r.f32()?];
                if id == 0 || !crate::profile::valid_position(position) {
                    return Err(Malformed);
                }
                Control::ProfileWelcome { id, position }
            }
            18 => {
                let hash = u64::from_le_bytes(r.take()?);
                let state = r.u8()?;
                if hash == 0 || state > 1 {
                    return Err(Malformed);
                }
                Control::Door { hash, open: state == 1 }
            }
            19 => Control::AmbientSource { id: r.u16()? },
            20 => {
                let arena = crate::arena::Arena {
                    name: r.string()?,
                    min: [r.f32()?, r.f32()?, r.f32()?],
                    max: [r.f32()?, r.f32()?, r.f32()?],
                };
                if !arena.is_valid() { return Err(Malformed); }
                Control::Arena(arena)
            }
            21 => Control::SetMission(r.mission()?),
            22 => {
                let host = r.u16()?;
                if host == 0 { return Err(Malformed); }
                let revision = r.u32()?;
                let phase = r.mission()?;
                let len = usize::from(r.u8()?);
                if len >= crate::server::MAX_PLAYERS || (phase.is_none() && len != 0) {
                    return Err(Malformed);
                }
                let mut ready = Vec::with_capacity(len);
                for _ in 0..len {
                    let player = r.u16()?;
                    if player == 0 || player == host || ready.last().is_some_and(|&last| player <= last) {
                        return Err(Malformed);
                    }
                    ready.push(player);
                }
                Control::Mission { host, revision, phase, ready }
            }
            23 => {
                let host = r.u16()?;
                let revision = r.u32()?;
                if host == 0 { return Err(Malformed); }
                Control::ObserveMission { host, revision, phase: r.mission()? }
            }
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(c)
    }
}

impl Datagram {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        match self {
            Datagram::Own { state, save_checkpoint } => {
                out.push(0x10);
                put_state(&mut out, state);
                out.push(u8::from(*save_checkpoint));
            }
            Datagram::Peer { id, state } => {
                out.push(0x11);
                out.extend_from_slice(&id.to_le_bytes());
                put_state(&mut out, state);
            }
            Datagram::Ambient { source, frame } => {
                out.push(0x12);
                out.extend_from_slice(&source.to_le_bytes());
                out.extend_from_slice(&frame.seq.to_le_bytes());
                out.push(frame.peds.iter().flatten().count() as u8);
                for ped in frame.peds.iter().flatten() {
                    out.extend_from_slice(&ped.id.to_le_bytes());
                    out.extend_from_slice(&ped.model.to_le_bytes());
                    for value in ped.position.into_iter().chain([ped.heading]) {
                        out.extend_from_slice(&value.to_le_bytes());
                    }
                }
                out.push(frame.cars.iter().flatten().count() as u8);
                for car in frame.cars.iter().flatten() {
                    out.extend_from_slice(&car.id.to_le_bytes());
                    out.extend_from_slice(&car.model.to_le_bytes());
                    for value in car.position.into_iter().chain(car.quat).chain(car.velocity) {
                        out.extend_from_slice(&value.to_le_bytes());
                    }
                    let mut occupied = 0u8;
                    for (index, &model) in car.occupants.iter().enumerate() {
                        if model != 0 { occupied |= 1 << index; }
                    }
                    out.push(occupied);
                    for model in car.occupants.into_iter().filter(|&model| model != 0) {
                        out.extend_from_slice(&model.to_le_bytes());
                    }
                }
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Datagram, Malformed> {
        let mut r = Reader(bytes);
        let d = match r.u8()? {
            0x10 => {
                let state = r.state()?;
                let save_checkpoint = match r.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(Malformed),
                };
                Datagram::Own { state, save_checkpoint }
            }
            0x11 => Datagram::Peer { id: r.u16()?, state: r.state()? },
            0x12 => {
                let source = r.u16()?;
                let seq = r.u32()?;
                let count = usize::from(r.u8()?);
                if count > AMBIENT_LIMIT { return Err(Malformed); }
                let mut peds: [Option<AmbientPed>; AMBIENT_LIMIT] = [None; AMBIENT_LIMIT];
                for index in 0..count {
                    let id = r.u32()?;
                    let model = u64::from_le_bytes(r.take()?);
                    let position = [r.f32()?, r.f32()?, r.f32()?];
                    let heading = r.f32()?;
                    if id == 0 || model == 0 || !heading.is_finite()
                        || !crate::profile::valid_position(position)
                        || peds[..index].iter().flatten().any(|ped| ped.id == id)
                    {
                        return Err(Malformed);
                    }
                    peds[index] = Some(AmbientPed { id, model, position, heading });
                }
                let count = usize::from(r.u8()?);
                if count > TRAFFIC_LIMIT { return Err(Malformed); }
                let mut cars: [Option<TrafficCar>; TRAFFIC_LIMIT] = [None; TRAFFIC_LIMIT];
                for index in 0..count {
                    let id = r.u32()?;
                    let model = u64::from_le_bytes(r.take()?);
                    let position = [r.f32()?, r.f32()?, r.f32()?];
                    let quat = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
                    let velocity = [r.f32()?, r.f32()?, r.f32()?];
                    let occupied = r.u8()?;
                    let mut occupants = [0; TRAFFIC_SEATS];
                    for (seat, model) in occupants.iter_mut().enumerate() {
                        if occupied & (1 << seat) != 0 {
                            *model = u64::from_le_bytes(r.take()?);
                            if *model == 0 { return Err(Malformed); }
                        }
                    }
                    if id == 0 || model == 0 || !crate::profile::valid_position(position)
                        || quat.iter().any(|value| !value.is_finite() || value.abs() > 1.01)
                        || quat.iter().map(|value| value * value).sum::<f32>() < 0.5
                        || velocity.iter().any(|value| !value.is_finite() || value.abs() > 250.0)
                        || cars[..index].iter().flatten().any(|car| car.id == id)
                    {
                        return Err(Malformed);
                    }
                    cars[index] = Some(TrafficCar { id, model, position, quat, velocity, occupants });
                }
                Datagram::Ambient { source, frame: AmbientFrame { seq, peds, cars } }
            }
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(d)
    }
}

/// Reads one control frame from a stream.
pub async fn read_control(rx: &mut quinn::RecvStream) -> std::io::Result<Control> {
    let mut len = [0u8; 2];
    rx.read_exact(&mut len).await.map_err(std::io::Error::other)?;
    let size = usize::from(u16::from_le_bytes(len));
    if size > MAX_CONTROL_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "control frame too long"));
    }
    let mut body = vec![0u8; size];
    rx.read_exact(&mut body).await.map_err(std::io::Error::other)?;
    Control::decode(&body).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed control frame"))
}

/// Writes one control frame to a stream.
pub async fn write_control(tx: &mut quinn::SendStream, c: &Control) -> std::io::Result<()> {
    let body = c.encode();
    let mut frame = (body.len() as u16).to_le_bytes().to_vec();
    frame.extend_from_slice(&body);
    tx.write_all(&frame).await.map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: VehicleState = VehicleState {
        id: 0x0001_0007,
        model: 0xf0ab_4321_0b00_1d04,
        seat: 0,
        position: [-6727.5, 4202.25, 2.0],
        quat: [0.0, 0.0, 0.0, 1.0],
        velocity: [5.0, 0.0, 0.0],
    };
    const S: State = State {
        seq: 7,
        position: [-6727.5, 4202.25, 2.0],
        heading: 1.5,
        model: Some(0xaabb_ccdd_0000_1234),
        weapon: UNARMED_HASH,
        health: 120.0,
        combat_flags: COMBAT_AIM,
        vehicle: None,
    };
    const SV: State = State {
        seq: 8,
        position: [-6727.5, 4202.25, 2.0],
        heading: 1.5,
        model: Some(0x8877_6655_0000_5678),
        weapon: 0x1b06_d571,
        health: 95.5,
        combat_flags: COMBAT_AIM | COMBAT_FIRE,
        vehicle: Some(V),
    };

    #[test]
    fn control_round_trips() {
        for c in [
            Control::Hello { protocol: PROTOCOL, name: "Lucía".into(), password: "secret".into() },
            Control::Welcome { id: 3 },
            Control::Reject { reason: "full".into() },
            Control::Joined { id: 9, name: "b".into() },
            Control::Left { id: 9 },
            Control::SendChat { text: "Meet here".into() },
            Control::Chat { id: 9, name: "Lucía".into(), text: "I’m here".into() },
            Control::SetWorld(WorldState { hour: 21, minute: 30, weather: 0xb677829f }),
            Control::World(WorldState { hour: 6, minute: 15, weather: 0x614a1f91 }),
            Control::Door { hash: 0xdef9a8de748b891a, open: true },
            Control::SendHit { target: 2, weapon: 0x1b06_d571, amount: 25.0 },
            Control::Hit { attacker: 1, target: 2, weapon: 0x1b06_d571, amount: 25.0 },
            Control::FoundSecret { zone: 0xe36c_bedd },
            Control::SecretFound { id: 3, zone: 0xe36c_bedd },
            Control::DirectoryQuery,
            Control::DirectoryStatus { protocol: PROTOCOL, players: 2, max_players: 8 },
        ] {
            assert_eq!(Control::decode(&c.encode()), Ok(c));
        }
        assert_eq!(Control::decode(&[8, 24, 0, 0, 0, 0, 0]), Err(Malformed));
        assert_eq!(Control::decode(&[9, 12, 60, 0, 0, 0, 0]), Err(Malformed));
        assert_eq!(Control::decode(&Control::SendHit { target: 1, weapon: 0, amount: -5.0 }.encode()), Err(Malformed));
        assert_eq!(Control::decode(&Control::FoundSecret { zone: 0 }.encode()), Err(Malformed));
        assert_eq!(Control::decode(&Control::SecretFound { id: 0, zone: 1 }.encode()), Err(Malformed));
    }

    #[test]
    fn mission_control_accepts_only_authored_prologue_phases() {
        let opening = MissionPhase { program: PROLOGUE_PROGRAM, instance: 32, phase: PROLOGUE_PHASES[0] };
        for phase in PROLOGUE_PHASES {
            let state = MissionPhase { phase, ..opening };
            let frame = Control::Mission { host: 1, revision: 12, phase: Some(state), ready: vec![2, 3] };
            assert_eq!(Control::decode(&frame.encode()), Ok(frame));
        }
        for state in [
            MissionPhase { phase: 0xdead_beef, ..opening },
            MissionPhase { program: 0xf024_c932, ..opening },
            MissionPhase { instance: 0, ..opening },
        ] {
            let update = Control::SetMission(Some(state));
            assert_eq!(Control::decode(&update.encode()), Err(Malformed));
        }
        let clear = Control::Mission { host: 1, revision: 13, phase: None, ready: vec![] };
        assert_eq!(Control::decode(&clear.encode()), Ok(clear));
        let report = Control::ObserveMission { host: 1, revision: 13, phase: Some(opening) };
        assert_eq!(Control::decode(&report.encode()), Ok(report));
        for ready in [vec![0], vec![1], vec![2, 2], vec![3, 2], (2..10).collect()] {
            let frame = Control::Mission { host: 1, revision: 12, phase: Some(opening), ready };
            assert_eq!(Control::decode(&frame.encode()), Err(Malformed));
        }
    }

    #[test]
    fn datagrams_round_trip() {
        let no_model = State { model: None, ..S };
        for d in [
            Datagram::Own { state: S, save_checkpoint: true },
            Datagram::Own { state: SV, save_checkpoint: false },
            Datagram::Own { state: no_model, save_checkpoint: false },
            Datagram::Peer { id: 2, state: S },
            Datagram::Peer { id: 2, state: SV },
            Datagram::Peer { id: 2, state: no_model },
        ] {
            assert_eq!(Datagram::decode(&d.encode()), Ok(d));
        }
    }

    #[test]
    fn traffic_frame_preserves_car_model_transform_and_velocity() {
        let mut occupants = [0; TRAFFIC_SEATS];
        occupants[0] = 0xaabb_ccdd_1122_3344;
        occupants[TRAFFIC_SEATS - 1] = 0x4433_2211_ddcc_bbaa;
        let car = TrafficCar { id: 7, model: V.model, position: V.position, quat: V.quat, velocity: V.velocity, occupants };
        let mut frame = AmbientFrame { seq: 4, peds: [None; AMBIENT_LIMIT], cars: [None; TRAFFIC_LIMIT] };
        frame.cars[0] = Some(car);
        let message = Datagram::Ambient { source: 1, frame };
        assert_eq!(Datagram::decode(&message.encode()), Ok(message));

        for invalid in [
            TrafficCar { id: 0, ..car },
            TrafficCar { quat: [4.0; 4], ..car },
            TrafficCar { velocity: [f32::NAN, 0.0, 0.0], ..car },
        ] {
            frame.cars[0] = Some(invalid);
            assert_eq!(Datagram::decode(&Datagram::Ambient { source: 1, frame }.encode()), Err(Malformed));
        }
        frame.cars[0] = Some(car);
        frame.cars[1] = Some(car);
        assert_eq!(Datagram::decode(&Datagram::Ambient { source: 1, frame }.encode()), Err(Malformed));

        frame.peds = std::array::from_fn(|index| Some(AmbientPed {
            id: 1 + index as u32, model: car.model, position: car.position, heading: 0.0,
        }));
        frame.cars = std::array::from_fn(|index| Some(TrafficCar {
            id: 1 + index as u32, occupants: [car.model; TRAFFIC_SEATS], ..car
        }));
        let full = Datagram::Ambient { source: 1, frame };
        let bytes = full.encode();
        assert!(bytes.len() < 1000);
        assert_eq!(Datagram::decode(&bytes), Ok(full));
    }

    #[test]
    fn rejects_vehicle_snapshots_without_a_valid_seat_and_identity() {
        for vehicle in [VehicleState { seat: MAX_VEHICLE_SEAT + 1, ..V }, VehicleState { id: 0, ..V }] {
            let state = State { vehicle: Some(vehicle), ..SV };
            let frame = Datagram::Own { state, save_checkpoint: false };
            assert_eq!(Datagram::decode(&frame.encode()), Err(Malformed));
        }
    }

    #[test]
    fn rejects_unknown_model_presence_flag() {
        let mut bytes = Datagram::Own { state: S, save_checkpoint: false }.encode();
        bytes[21] = 2;
        assert_eq!(Datagram::decode(&bytes), Err(Malformed));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(Datagram::decode(&[]), Err(Malformed));
        assert_eq!(Datagram::decode(&[0x10, 1, 2]), Err(Malformed));
        let mut extra = Datagram::Own { state: S, save_checkpoint: false }.encode();
        extra.push(0);
        assert_eq!(Datagram::decode(&extra), Err(Malformed));
        let mut nan = Datagram::Own { state: S, save_checkpoint: false }.encode();
        nan[5..9].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(Datagram::decode(&nan), Err(Malformed));
        assert_eq!(Control::decode(&[1, 1, 0, 5, b'a']), Err(Malformed));
        assert_eq!(Control::decode(&[99]), Err(Malformed));
    }

    #[test]
    fn malformed_decode_fuzz_smoke_never_panics() {
        let mut state = 0x9e37_79b9_u32;
        for len in 0..=MAX_CONTROL_BYTES + 32 {
            let mut bytes = vec![0; len];
            for byte in &mut bytes {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                *byte = state as u8;
            }
            let _ = Control::decode(&bytes);
            let _ = Datagram::decode(&bytes);
        }
    }

    #[test]
    fn long_names_truncate_on_a_char_boundary() {
        let name = "é".repeat(200); // 400 bytes
        let Control::Hello { name: got, .. } = Control::decode(&Control::Hello { protocol: 1, name, password: String::new() }.encode()).unwrap() else {
            panic!()
        };
        assert_eq!(got.len(), 254);
    }
}
