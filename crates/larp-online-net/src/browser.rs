//! Invite codes, lightweight UDP server status queries (`LOSTAT?`),
//! public-address IP-leak checks, and server-list parsing.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use tokio::net::UdpSocket;

use crate::proto::PROTOCOL;
use crate::tls::parse_fingerprint;

pub const STATUS_REQUEST: &[u8] = b"LOSTAT?";
pub const STATUS_REPLY_PREFIX: &[u8] = b"LOSTAT!";
const MAX_STATUS_BYTES: usize = 512;

/// Parsed `larp://HOST:PORT[?pin=<64hex>[&pw=<password>]]` invite code or plain `HOST:PORT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteCode {
    pub server: String,
    pub fingerprint: Option<String>,
    pub password: Option<String>,
}

/// Snapshot returned by a `LOSTAT?` UDP status query (strictly zero addresses).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub name: String,
    pub players: usize,
    pub max_players: usize,
    pub protocol: u16,
    pub pvp: bool,
    pub password: bool,
}

/// Entry from a user-configured server list JSON file or feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserEntry {
    pub name: String,
    pub region: String,
    pub address: String,
    pub fingerprint: String,
    pub max_players: usize,
    pub rules: String,
}

/// Returns `true` if `addr` (e.g. `1.2.3.4:7788`, `[::1]:7788`, `1.2.3.4`, `::1`)
/// contains a bare IP literal rather than a hostname/domain.
pub fn is_raw_ip_address(addr: &str) -> bool {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((host, _)) = rest.split_once(']') {
            return host.parse::<IpAddr>().is_ok();
        }
    }
    if let Some((host, _port)) = trimmed.rsplit_once(':') {
        return host.parse::<IpAddr>().is_ok();
    }
    false
}

impl InviteCode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("empty server address".into());
        }
        let Some(rest) = s.strip_prefix("larp://") else {
            return Ok(Self { server: s.to_owned(), fingerprint: None, password: None });
        };
        let (host_port, query) = rest.split_once('?').unwrap_or((rest, ""));
        let host_port = host_port.trim_end_matches('/');
        if host_port.is_empty() {
            return Err("invite missing host:port".into());
        }
        let mut fingerprint = None;
        let mut password = None;
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').ok_or_else(|| format!("malformed invite parameter {pair:?}"))?;
            match k {
                "pin" => {
                    fingerprint = parse_fingerprint(v)
                        .ok_or_else(|| "invite pin must be a 64-digit hex fingerprint".to_owned())?
                        .into();
                }
                "pw" | "pass" | "password" => {
                    password = Some(percent_decode(v));
                }
                _ => {}
            }
        }
        Ok(Self { server: host_port.to_owned(), fingerprint, password })
    }

    pub fn encode(&self) -> String {
        let mut out = format!("larp://{}", self.server);
        let mut sep = '?';
        if let Some(pin) = &self.fingerprint {
            out.push_str(&format!("{sep}pin={pin}"));
            sep = '&';
        }
        if let Some(pw) = &self.password {
            if !pw.is_empty() {
                out.push_str(&format!("{sep}pw={}", percent_encode(pw)));
            }
        }
        out
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl ServerStatus {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"name\":{},\"players\":{},\"max_players\":{},\"protocol\":{},\"pvp\":{},\"password\":{}}}",
            json_escape(&self.name),
            self.players,
            self.max_players,
            self.protocol,
            self.pvp,
            self.password
        )
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let mut p = JsonParser::new(json);
        let obj = p.object()?;
        Ok(Self {
            name: obj.str("name").unwrap_or_default(),
            players: obj.usize("players")?,
            max_players: obj.usize("max_players")?,
            protocol: obj.usize("protocol").unwrap_or(usize::from(PROTOCOL)) as u16,
            pvp: obj.bool("pvp").unwrap_or(true),
            password: obj.bool("password").unwrap_or(false),
        })
    }
}

pub fn encode_status_packet(status: &ServerStatus) -> Vec<u8> {
    let json = status.to_json();
    let mut out = Vec::with_capacity(STATUS_REPLY_PREFIX.len() + json.len());
    out.extend_from_slice(STATUS_REPLY_PREFIX);
    out.extend_from_slice(json.as_bytes());
    out
}

pub fn decode_status_packet(bytes: &[u8]) -> Result<ServerStatus, String> {
    let rest = bytes
        .strip_prefix(STATUS_REPLY_PREFIX)
        .ok_or_else(|| "missing status reply header".to_owned())?;
    let json = std::str::from_utf8(rest).map_err(|_| "invalid UTF-8 status reply".to_owned())?;
    ServerStatus::from_json(json)
}

/// Synchronous UDP `LOSTAT?` probe for callers outside a `tokio` runtime.
pub fn probe_status_blocking(addr: &str, timeout: Duration) -> Result<ServerStatus, String> {
    let invite = InviteCode::parse(addr)?;
    let target: SocketAddr = std::net::ToSocketAddrs::to_socket_addrs(&invite.server)
        .map_err(|e| format!("{}: {e}", invite.server))?
        .next()
        .ok_or_else(|| format!("{}: no address", invite.server))?;
    let bind = if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let sock = std::net::UdpSocket::bind(bind).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    sock.connect(target).map_err(|e| e.to_string())?;
    sock.send(STATUS_REQUEST).map_err(|e| e.to_string())?;
    let mut buf = [0u8; MAX_STATUS_BYTES];
    let n = sock.recv(&mut buf).map_err(|e| format!("status timeout ({e})"))?;
    decode_status_packet(&buf[..n])
}

/// Sends a lightweight unauthenticated UDP `LOSTAT?` query and returns `ServerStatus`.
pub async fn probe_status(addr: &str, timeout: Duration) -> Result<ServerStatus, String> {
    let invite = InviteCode::parse(addr)?;
    let target: SocketAddr = tokio::net::lookup_host(&invite.server)
        .await
        .map_err(|e| format!("{}: {e}", invite.server))?
        .next()
        .ok_or_else(|| format!("{}: no address", invite.server))?;
    let bind = if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let sock = UdpSocket::bind(bind).await.map_err(|e| e.to_string())?;
    sock.connect(target).await.map_err(|e| e.to_string())?;
    sock.send(STATUS_REQUEST).await.map_err(|e| e.to_string())?;
    let mut buf = [0u8; MAX_STATUS_BYTES];
    let n = tokio::time::timeout(timeout, sock.recv(&mut buf))
        .await
        .map_err(|_| format!("status timeout ({} ms)", timeout.as_millis()))?
        .map_err(|e| e.to_string())?;
    decode_status_packet(&buf[..n])
}

pub(crate) fn listed_endpoint(address: &str) -> Result<(&str, u16), &'static str> {
    if is_raw_ip_address(address) {
        return Err("use a relay or tunnel hostname in place of an IP literal");
    }
    let (hostname, port) = address.rsplit_once(':').ok_or("expected hostname:port")?;
    let dns_name = hostname.strip_suffix('.').unwrap_or(hostname);
    if dns_name.len() > 253 || !dns_name.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) {
        return Err("invalid host name");
    }
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid port");
    }
    let port = port.parse::<u16>().ok().filter(|port| *port != 0).ok_or("invalid port")?;
    Ok((hostname, port))
}

/// Parses a user-configured server list and validates the listed endpoints.
pub fn parse_server_list(json: &str) -> Result<Vec<BrowserEntry>, String> {
    let mut p = JsonParser::new(json);
    p.ws();
    let items = p.array_of_objects()?;
    if p.peek().is_some() {
        return Err("unexpected data after server list".into());
    }
    let mut out = Vec::with_capacity(items.len());
    for obj in items {
        let name = obj.str("name").ok_or_else(|| "server entry missing name".to_owned())?;
        let address = obj.str("address").ok_or_else(|| format!("{name}: missing address"))?;
        listed_endpoint(&address).map_err(|error| format!("{name}: {error} ({address})"))?;
        let fp_raw = obj.str("fingerprint").ok_or_else(|| format!("{name}: missing fingerprint"))?;
        let fingerprint = parse_fingerprint(&fp_raw)
            .ok_or_else(|| format!("{name}: invalid 64-hex fingerprint"))?;
        let region = obj.str("region").unwrap_or_default();
        let max_players = match obj.get("max_players") {
            Some(_) => obj.usize("max_players")?,
            None => crate::server::MAX_PLAYERS,
        };
        if max_players == 0 || max_players > crate::server::MAX_PLAYERS {
            return Err(format!(
                "{name}: max_players must be between 1 and {}",
                crate::server::MAX_PLAYERS
            ));
        }
        let rules = obj.str("rules").unwrap_or_default();
        out.push(BrowserEntry { name, region, address, fingerprint, max_players, rules });
    }
    Ok(out)
}

/// Resolves each public entry and rejects one that points back to the host's public IP.
pub fn validate_server_list_host_ip(json: &str, host_public_ip: IpAddr) -> Result<Vec<BrowserEntry>, String> {
    let entries = parse_server_list(json)?;
    for entry in &entries {
        let (host, port) = listed_endpoint(&entry.address).map_err(|error| format!("{}: {error}", entry.name))?;
        let resolved = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("{}: DNS lookup failed: {e}", entry.name))?;
        let mut found = false;
        for addr in resolved {
            found = true;
            if addr.ip() == host_public_ip {
                return Err(format!(
                    "{}: address resolves to the host's public IP ({host_public_ip})",
                    entry.name
                ));
            }
        }
        if !found {
            return Err(format!("{}: address has no DNS records", entry.name));
        }
    }
    Ok(entries)
}

/// Loads a server list from a local path or a URL explicitly configured by the user.
pub fn load_server_list(source: &str) -> Result<Vec<BrowserEntry>, String> {
    let src = source.trim();
    if src.is_empty() {
        return Ok(Vec::new());
    }
    let text = if let Some(path) = src.strip_prefix("file:///").or_else(|| src.strip_prefix("file://")) {
        std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?
    } else if let Some(rest) = src.strip_prefix("http://") {
        http_get_plain(rest)?
    } else if src.starts_with("https://") {
        https_get(src)?
    } else {
        std::fs::read_to_string(src).map_err(|e| format!("{src}: {e}"))?
    };
    parse_server_list(&text)
}

fn https_get(url: &str) -> Result<String, String> {
    #[cfg(windows)]
    let mut curl = {
        use std::os::windows::process::CommandExt;
        let system = std::env::var_os("SystemRoot").ok_or("Windows system directory unavailable")?;
        let mut command = std::process::Command::new(std::path::PathBuf::from(system).join("System32/curl.exe"));
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut curl = std::process::Command::new("curl");

    let output = curl
        .args([
            "--disable", "--fail", "--silent", "--show-error", "--location", "--max-redirs", "3",
            "--proto", "=https", "--proto-redir", "=https", "--max-time", "8", "--max-filesize", "262144",
            "--globoff", "--", url,
        ])
        .output()
        .map_err(|e| format!("starting curl for the server list: {e}"))?;
    if !output.status.success() {
        return Err(format!("HTTPS server list request failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    String::from_utf8(output.stdout).map_err(|_| "HTTPS server list was not UTF-8".to_owned())
}

fn http_get_plain(rest: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    let (host_port, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_owned()),
    };
    let connect_to = if host_port.contains(':') { host_port.to_owned() } else { format!("{host_port}:80") };
    let mut stream = std::net::TcpStream::connect(&connect_to).map_err(|e| format!("{connect_to}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let req = format!("GET {path} HTTP/1.0\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.take(256 * 1024).read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8(raw).map_err(|_| "HTTP response was not UTF-8".to_owned())?;
    let (_, body) = text.split_once("\r\n\r\n").ok_or_else(|| "malformed HTTP response".to_owned())?;
    Ok(body.to_owned())
}

// --- Minimal zero-dependency JSON subset parser ---

enum JVal {
    Str(String),
    Num(String),
    Bool(bool),
    Null,
}

struct JObj(Vec<(String, JVal)>);

impl JObj {
    fn get(&self, key: &str) -> Option<&JVal> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn str(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            JVal::Str(s) => Some(s.clone()),
            _ => None,
        }
    }
    fn usize(&self, key: &str) -> Result<usize, String> {
        match self.get(key) {
            Some(JVal::Num(n)) => n.parse().map_err(|_| format!("{key}: invalid integer {n:?}")),
            _ => Err(format!("missing integer {key}")),
        }
    }
    fn bool(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            JVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { src: s.as_bytes(), pos: 0 }
    }
    fn ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.src.get(self.pos).copied()
    }
    fn expect(&mut self, b: u8) -> Result<(), String> {
        self.ws();
        if self.src.get(self.pos) == Some(&b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected {:?} at byte {}", b as char, self.pos))
        }
    }
    fn array_of_objects(&mut self) -> Result<Vec<JObj>, String> {
        self.expect(b'[')?;
        let mut out = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(out);
        }
        loop {
            out.push(self.object()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(out);
                }
                _ => return Err("expected ',' or ']' in JSON array".into()),
            }
        }
    }
    fn object(&mut self) -> Result<JObj, String> {
        self.expect(b'{')?;
        let mut fields = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JObj(fields));
        }
        loop {
            let key = self.string()?;
            if fields.iter().any(|(previous, _)| previous == &key) {
                return Err(format!("duplicate JSON key {key:?}"));
            }
            self.expect(b':')?;
            let val = self.value()?;
            fields.push((key, val));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JObj(fields));
                }
                _ => return Err("expected ',' or '}' in JSON object".into()),
            }
        }
    }
    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let start = self.pos;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let esc = *self.src.get(self.pos).ok_or_else(|| "unterminated escape".to_owned())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{8}'),
                    b'f' => out.push('\u{c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => out.push(self.unicode_escape()?),
                    _ => return Err("invalid escape in JSON string".into()),
                }
            } else if b < 0x20 {
                return Err("unescaped control character in JSON string".into());
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                // Consume UTF-8 character starting at self.pos - 1.
                self.pos -= 1;
                let rest = std::str::from_utf8(&self.src[self.pos..]).map_err(|_| "invalid UTF-8 in string".to_owned())?;
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(format!("unterminated JSON string starting at {start}"))
    }
    fn hex_code_unit(&mut self) -> Result<u16, String> {
        let hex = self.src.get(self.pos..self.pos + 4).filter(|bytes| bytes.iter().all(u8::is_ascii_hexdigit))
            .ok_or("expected four hexadecimal digits in Unicode escape")?;
        self.pos += 4;
        let hex = std::str::from_utf8(hex).map_err(|error| error.to_string())?;
        u16::from_str_radix(hex, 16).map_err(|error| error.to_string())
    }
    fn unicode_escape(&mut self) -> Result<char, String> {
        let first = self.hex_code_unit()?;
        if !(0xd800..=0xdbff).contains(&first) {
            return char::from_u32(u32::from(first)).ok_or_else(|| "invalid Unicode escape".into());
        }
        if self.src.get(self.pos..self.pos + 2) != Some(b"\\u") {
            return Err("missing lower surrogate in Unicode escape".into());
        }
        self.pos += 2;
        let pair = [first, self.hex_code_unit()?];
        char::decode_utf16(pair).next().and_then(Result::ok).ok_or_else(|| "invalid Unicode surrogate pair".into())
    }
    fn value(&mut self) -> Result<JVal, String> {
        match self.peek() {
            Some(b'"') => self.string().map(JVal::Str),
            Some(b't') if self.src[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(JVal::Bool(true))
            }
            Some(b'f') if self.src[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(JVal::Bool(false))
            }
            Some(b'n') if self.src[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(JVal::Null)
            }
            Some(b) if b == b'-' || b.is_ascii_digit() => {
                let s = self.pos;
                while self.pos < self.src.len()
                    && (self.src[self.pos].is_ascii_digit() || matches!(self.src[self.pos], b'-' | b'.' | b'e' | b'E'))
                {
                    self.pos += 1;
                }
                let raw = std::str::from_utf8(&self.src[s..self.pos]).map_err(|_| "bad number".to_owned())?;
                Ok(JVal::Num(raw.to_owned()))
            }
            _ => Err(format!("unexpected JSON token at byte {}", self.pos)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_ip_detection_rejects_v4_and_v6_literals() {
        assert!(is_raw_ip_address("1.2.3.4:7788"));
        assert!(is_raw_ip_address("127.0.0.1"));
        assert!(is_raw_ip_address("[::1]:7788"));
        assert!(is_raw_ip_address("::1"));
        assert!(!is_raw_ip_address("relay.example.org:7789"));
        assert!(!is_raw_ip_address("vice-online.ts.net:7788"));
    }

    #[test]
    fn invite_round_trips_and_decodes_pin_and_password() {
        let pin = "ab".repeat(32);
        let inv = InviteCode {
            server: "relay.example.org:7789".into(),
            fingerprint: Some(pin.clone()),
            password: Some("vice 26!".into()),
        };
        let encoded = inv.encode();
        assert_eq!(InviteCode::parse(&encoded), Ok(inv));
        assert_eq!(
            InviteCode::parse(&format!("larp://my.host:7788?pin={}", pin.to_uppercase())),
            Ok(InviteCode { server: "my.host:7788".into(), fingerprint: Some(pin), password: None }),
        );
        assert_eq!(
            InviteCode::parse("127.0.0.1:7788"),
            Ok(InviteCode { server: "127.0.0.1:7788".into(), fingerprint: None, password: None }),
        );
    }

    #[test]
    fn status_packet_round_trips_without_addresses() {
        let st = ServerStatus {
            name: "Vice \"Night\"".into(),
            players: 3,
            max_players: crate::server::MAX_PLAYERS,
            protocol: PROTOCOL,
            pvp: false,
            password: true,
        };
        let pkt = encode_status_packet(&st);
        let decoded = decode_status_packet(&pkt).unwrap();
        assert_eq!(decoded, st);
    }

    #[test]
    fn server_list_rejects_raw_ips_and_parses_hostnames() {
        let pin = "cd".repeat(32);
        let ok_json = format!(
            r#"[
              {{"name":"Relay East","region":"us-east","address":"east.larp.invalid:7789","fingerprint":"{pin}","max_players":8,"rules":"no-pvp"}}
            ]"#
        );
        let entries = parse_server_list(&ok_json).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].address, "east.larp.invalid:7789");
        assert!(!entries[0].rules.is_empty());

        let bad_json = format!(
            r#"[{{"name":"Home","address":"203.0.113.5:7788","fingerprint":"{pin}"}}]"#
        );
        assert!(parse_server_list(&bad_json).is_err());
        for invalid in ["host", "host:0", "host:65536", "host name:7788", "host.: 7788", "[::1]:7788"] {
            let bad_json = format!(r#"[{{"name":"Relay","address":"{invalid}","fingerprint":"{pin}"}}]"#);
            assert!(parse_server_list(&bad_json).is_err(), "accepted {invalid}");
        }

        let over_limit = format!(
            r#"[{{"name":"Too many","address":"relay.larp.invalid:7788","fingerprint":"{pin}","max_players":9}}]"#
        );
        assert!(parse_server_list(&over_limit).unwrap_err().contains("max_players"));
    }

    #[test]
    fn public_list_validation_rejects_the_hosts_own_ip() {
        let pin = "cd".repeat(32);
        let json = format!(
            r#"[{{"name":"Self","address":"localhost:7788","fingerprint":"{pin}"}}]"#
        );
        assert!(
            validate_server_list_host_ip(&json, IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                .unwrap_err()
                .contains("host's public IP")
        );
    }
}
