//! Verification and feed generation for the public server directory.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::browser::{BrowserEntry, json_escape, listed_endpoint, parse_server_list};
use crate::proto::{Control, PROTOCOL, read_control, write_control};
use crate::server::MAX_PLAYERS;
use crate::tls;

const MAX_ENTRIES: usize = 64;
const PROBES_IN_FLIGHT: usize = 8;
const DNS_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

fn relay_endpoint(address: &str) -> Result<(String, u16), &'static str> {
    let (host, port) = listed_endpoint(address)?;
    let name = host.trim_end_matches('.');
    if !name.contains('.') || !name.rsplit('.').next().unwrap_or_default().bytes().any(|b| b.is_ascii_alphabetic()) {
        return Err("public relays require a fully qualified DNS name");
    }
    Ok((name.to_ascii_lowercase(), port))
}

/// Accepts only exact relay endpoints independently approved by directory maintainers.
/// This check does not resolve endpoints or contact proposed servers.
pub fn parse_registry(json: &str, relay_allowlist: &str) -> Result<Vec<BrowserEntry>, String> {
    let mut approved = HashSet::new();
    for (index, line) in relay_allowlist.lines().enumerate() {
        let address = line.split('#').next().unwrap_or_default().trim();
        if !address.is_empty() {
            let relay = relay_endpoint(address).map_err(|error| format!("relay line {}: {error}", index + 1))?;
            if !approved.insert(relay) {
                return Err(format!("relay line {}: duplicate relay endpoint", index + 1));
            }
        }
    }

    let entries = parse_server_list(json)?;
    if entries.len() > MAX_ENTRIES {
        return Err(format!("directory accepts at most {MAX_ENTRIES} entries"));
    }
    let mut registered = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let index = index + 1;
        if entry.name.trim().is_empty() || ![(&entry.name, 80), (&entry.region, 32), (&entry.rules, 240)]
            .into_iter().all(|(field, limit)| field.len() <= limit && !field.chars().any(char::is_control))
        {
            return Err(format!("entry {index}: invalid name, region, or rules"));
        }
        let relay = relay_endpoint(&entry.address).map_err(|error| format!("entry {index}: {error}"))?;
        if !approved.contains(&relay) {
            return Err(format!("entry {index}: relay endpoint is not approved"));
        }
        if !registered.insert(relay) {
            return Err(format!("entry {index}: duplicate relay endpoint"));
        }
    }
    Ok(entries)
}

// The workflow contacts exactly the approved endpoint at an address it already
// resolved and classified. It never passes a DNS name back to the socket layer.
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => match v4.octets() {
            [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _] => false,
            _ => true,
        },
        IpAddr::V6(v6) => match v6.segments() {
            [0x2001, 0..=0x01ff | 0x0db8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..] => false,
            [0x2000..=0x3fff, ..] => true,
            _ => false,
        },
    }
}

/// Query an opted-in server over pinned QUIC without taking a player slot.
pub async fn query(
    target: SocketAddr,
    fingerprint: &str,
    expected_capacity: usize,
) -> Result<(), String> {
    let pin = tls::parse_fingerprint(fingerprint).ok_or("invalid server fingerprint")?;
    let bind = if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let mut endpoint = quinn::Endpoint::client(bind.parse().unwrap()).map_err(|error| error.to_string())?;
    endpoint.set_default_client_config(tls::client_config(Some(pin), Arc::new(Mutex::new(None))));
    let response = tokio::time::timeout(PROBE_TIMEOUT, async {
        let conn = endpoint.connect(target, tls::SERVER_NAME).map_err(std::io::Error::other)?
            .await.map_err(std::io::Error::other)?;
        let (mut send, mut receive) = conn.open_bi().await.map_err(std::io::Error::other)?;
        write_control(&mut send, &Control::DirectoryQuery).await?;
        send.finish().map_err(std::io::Error::other)?;
        read_control(&mut receive).await
    }).await;
    endpoint.close(0u32.into(), b"directory check finished");
    let _ = tokio::time::timeout(Duration::from_millis(100), endpoint.wait_idle()).await;

    let response = response.map_err(|_| "directory query timed out")?.map_err(|error| error.to_string())?;
    validate_status(response, expected_capacity)
}

fn validate_status(response: Control, expected_capacity: usize) -> Result<(), String> {
    // Playtest 4 still uses protocol 16 and the same pinned directory query.
    match response {
        Control::DirectoryStatus { protocol, .. } if !matches!(protocol, 16 | PROTOCOL) => {
            Err(format!("protocol {protocol} is unsupported by the directory"))
        }
        Control::DirectoryStatus { players, max_players, .. } => {
            let max_players = usize::from(max_players);
            if !(1..=MAX_PLAYERS).contains(&max_players) || max_players != expected_capacity
                || usize::from(players) > max_players
            {
                return Err("server capacity differs from registry or is invalid".into());
            }
            Ok(())
        }
        Control::Reject { .. } => Err("server declined public listing".into()),
        _ => Err("server returned an unexpected directory response".into()),
    }
}

async fn check_entry(entry: &BrowserEntry) -> Result<(), String> {
    let (host, port) = relay_endpoint(&entry.address)?;
    // Use an absolute DNS name, with no resolver search suffixes.
    let absolute_host = format!("{host}.");
    let mut addresses = tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((absolute_host.as_str(), port)))
        .await.map_err(|_| "relay DNS resolution timed out")?.map_err(|error| error.to_string())?;
    let target = addresses.next().ok_or("relay hostname has no address")?;
    if !public_ip(target.ip()) || addresses.any(|address| !public_ip(address.ip())) {
        return Err("relay DNS must resolve only to public addresses".into());
    }
    query(target, &entry.fingerprint, entry.max_players).await
}

/// Builds the published feed from entries validated by `parse_registry`.
pub async fn refresh_registry(entries: &[BrowserEntry]) -> Result<String, String> {
    let mut live = Vec::new();
    for batch in entries.chunks(PROBES_IN_FLIGHT) {
        let mut checks = tokio::task::JoinSet::new();
        for (index, entry) in batch.iter().cloned().enumerate() {
            checks.spawn(async move { (index, check_entry(&entry).await) });
        }
        let mut ready = Vec::new();
        while let Some(result) = checks.join_next().await {
            let (index, result) = result.map_err(|error| error.to_string())?;
            let entry = &batch[index];
            match result {
                Ok(()) => ready.push(index),
                Err(error) => eprintln!("Omitting {}: {error}", entry.address),
            }
        }
        ready.sort_unstable();
        live.extend(ready.into_iter().map(|index| &batch[index]));
    }
    Ok(format_feed(live))
}

fn format_feed(entries: Vec<&BrowserEntry>) -> String {
    let lines: Vec<_> = entries.into_iter().map(|entry| format!(
        "  {{\"name\":{},\"address\":{},\"fingerprint\":{},\"region\":{},\"max_players\":{},\"rules\":{}}}",
        json_escape(&entry.name), json_escape(&entry.address), json_escape(&entry.fingerprint),
        json_escape(&entry.region), entry.max_players, json_escape(&entry.rules),
    )).collect();
    if lines.is_empty() { "[]\n".into() } else { format!("[\n{}\n]\n", lines.join(",\n")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_keeps_currently_released_playtest_servers_listed() {
        let status = |protocol| Control::DirectoryStatus { protocol, players: 1, max_players: 4 };
        assert!(validate_status(status(16), 4).is_ok());
        assert!(validate_status(status(PROTOCOL), 4).is_ok());
        assert!(validate_status(status(15), 4).is_err());
        assert!(validate_status(status(16), 8).is_err());
    }

    #[test]
    fn registry_only_accepts_approved_endpoints_and_formats_a_normal_browser_feed() {
        let pin = "cd".repeat(32);
        let doc = format!(r#"[{{"name":"Café East","address":"East.larp.example:7789","fingerprint":"{pin}","rules":"Be \"excellent\""}}]"#);
        let entries = parse_registry(&doc, "# Public relay\neast.larp.example.:7789\n").unwrap();
        assert_eq!(parse_server_list(&format_feed(entries.iter().collect())).unwrap(), entries);
        assert!(parse_registry(&doc, "east.larp.example:7788").is_err());
        assert!(parse_registry(&doc.replace("East.larp.example", "east.larp.example.fake"), "east.larp.example:7789").is_err());
        assert!(parse_registry(&doc.replace("East.larp.example", "127.1"), "127.1:7789").is_err());
        assert!(parse_registry(&format!("{doc} invalid"), "east.larp.example:7789").is_err());
        let repeated = doc.trim_start_matches('[').trim_end_matches(']');
        assert!(parse_registry(&format!("[{repeated}, {repeated}]"), "east.larp.example:7789").is_err());
    }

    #[test]
    fn directory_probes_only_public_addresses() {
        for ip in ["127.0.0.1", "0.1.2.3", "100.64.0.1", "10.3.2.1", "169.254.169.254", "172.20.0.1",
                   "192.168.0.1", "192.0.2.1", "198.18.0.1", "224.0.0.1", "240.0.0.1", "::1", "::ffff:8.8.8.8",
                   "fc00::1", "fe80::1", "ff02::1", "2001:db8::1", "2002::1", "3fff::1"] {
            assert!(!public_ip(ip.parse().unwrap()), "accepted {ip}");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "2606:4700::1", "2001:4860::1"] {
            assert!(public_ip(ip.parse().unwrap()), "rejected {ip}");
        }
    }
}
