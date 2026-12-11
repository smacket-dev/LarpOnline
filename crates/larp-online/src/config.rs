//! `larp_online.ini`, beside the DLL: which server to join, and as whom.
//! Written with blank values on first run; an empty `server` keeps the mod
//! offline.

use std::path::Path;

use larp_online_net::client::Config;
use larp_online_net::tls::parse_fingerprint;

pub const FILE: &str = "larp_online.ini";

/// Which mode the game starts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Single player; the mod stays off the network.
    Story,
    /// Joined to the configured server.
    Online,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// The server to join when online; `None` if none is set.
    pub server: Option<Config>,
    pub name: String,
    pub start: Mode,
    /// Optional local JSON path or user-configured URL for `/servers`.
    pub servers_source: Option<String>,
    /// Optional user-provided TSV containing secret-zone bounds.
    pub secrets_source: Option<String>,
}

const TEMPLATE: &str = include_str!("../../../larp_online.example.ini");

/// `key = value` lines; `#` starts a comment.
pub fn parse(text: &str) -> Result<Settings, String> {
    let mut config = Config::default();
    config.name = "player".into();
    let mut start = Mode::Story;
    let mut servers_source = None;
    let mut secrets_source = None;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {}: expected key = value", n + 1));
        };
        let value = value.trim();
        match key.trim() {
            "server" => config.server = value.to_owned(),
            "name" if !value.is_empty() => config.name = value.to_owned(),
            "name" => {}
            "fingerprint" if value.is_empty() => {}
            "fingerprint" => {
                config.fingerprint =
                    Some(parse_fingerprint(value).ok_or(format!("line {}: fingerprint is not 64 hex digits", n + 1))?)
            }
            "password" if value.is_empty() => {}
            "password" => config.password = Some(value.to_owned()),
            "profile_key" if value.is_empty() => {},
            "profile_key" => {
                config.profile_key = Some(larp_online_net::profile::Key::parse(value)
                    .ok_or_else(|| format!("line {}: profile_key requires 64 hexadecimal digits", n + 1))?);
            }
            "servers" if value.is_empty() => {}
            "servers" => servers_source = Some(value.to_owned()),
            "secrets" if value.is_empty() => {}
            "secrets" => secrets_source = Some(value.to_owned()),
            "mode" => {
                start = match value {
                    "story" | "" => Mode::Story,
                    "online" => Mode::Online,
                    v => return Err(format!("line {}: mode is story or online, not {v:?}", n + 1)),
                }
            }
            other => return Err(format!("line {}: unknown key {other:?}", n + 1)),
        }
    }
    if !config.server.is_empty() {
        config = config.resolve_invite().map_err(|e| format!("server: {e}"))?;
    }
    let name = config.name.clone();
    let server = (!config.server.is_empty()).then_some(config);
    Ok(Settings { server, name, start, servers_source, secrets_source })
}

/// Reads the config in `dir`, writing the template if there is none.
pub fn load(dir: &Path) -> Result<Settings, String> {
    let path = dir.join(FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::write(&path, TEMPLATE).map_err(|e| format!("writing {}: {e}", path.display()))?;
            parse(TEMPLATE)
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_offline() {
        assert_eq!(parse(TEMPLATE), Ok(Settings { server: None, name: "player".into(), start: Mode::Story, servers_source: None, secrets_source: None }));
        assert_eq!(parse("name = Lucia").unwrap().name, "Lucia");
    }

    #[test]
    fn full_config() {
        let fp = "ab".repeat(32);
        let s = parse(&format!(
            "server = 1.2.3.4:7788  # home\nname = Jason\nfingerprint = {fp}\npassword = secret\nmode = online\n"
        ))
        .unwrap();
        assert_eq!(s.start, Mode::Online);
        let c = s.server.unwrap();
        assert_eq!(
            (c.server.as_str(), c.name.as_str(), c.fingerprint, c.password),
            ("1.2.3.4:7788", "Jason", Some(fp), Some("secret".into())),
        );
        assert_eq!(parse("server = x:1").unwrap().start, Mode::Story);
    }

    #[test]
    fn invite_and_servers_list_parse() {
        let fp = "cd".repeat(32);
        let s = parse(&format!("server = larp://relay.example.invalid:7789?pin={fp}\nservers = list.json\n")).unwrap();
        let c = s.server.unwrap();
        assert_eq!(c.server, "relay.example.invalid:7789");
        assert_eq!(c.fingerprint, Some(fp));
        assert_eq!(s.servers_source.as_deref(), Some("list.json"));
    }

    #[test]
    fn secret_zone_source_is_optional_and_preserves_windows_paths() {
        let s = parse(r"secrets = C:\Games\GTA VI\findings\secret-zone-load-bounds.tsv").unwrap();
        assert_eq!(s.secrets_source.as_deref(), Some(r"C:\Games\GTA VI\findings\secret-zone-load-bounds.tsv"));
    }

    #[test]
    fn errors() {
        assert!(parse("server 1.2.3.4").is_err());
        assert!(parse("colour = red").is_err());
        assert!(parse("server = x:1\nfingerprint = 12").is_err());
        assert!(parse("mode = arcade").is_err());
    }
}
