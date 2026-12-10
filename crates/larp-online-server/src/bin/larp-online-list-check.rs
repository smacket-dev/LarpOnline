use std::net::IpAddr;
use std::process::ExitCode;

use larp_online_net::browser::{parse_server_list, validate_server_list_host_ip};
use larp_online_net::directory::{parse_registry, refresh_registry};

const USAGE: &str = "usage: larp-online-list-check (--validate | HOST_PUBLIC_IP) servers.json\n\
                    \x20      larp-online-list-check (--validate-registry | --refresh) registry.json relays.txt";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err((code, reason)) => {
            eprintln!("{reason}");
            ExitCode::from(code)
        }
    }
}

fn run(args: &[String]) -> Result<String, (u8, String)> {
    let (entries, refresh) = match args {
        [mode, registry, relays] if matches!(mode.as_str(), "--validate-registry" | "--refresh") => {
            (parse_registry(&read(registry)?, &read(relays)?), mode == "--refresh")
        }
        [mode, path] if mode == "--validate" => (parse_server_list(&read(path)?), false),
        [ip, path] if !ip.starts_with('-') => {
            let ip = ip.parse::<IpAddr>().map_err(|error| (2, format!("invalid host public IP {ip:?}: {error}")))?;
            (validate_server_list_host_ip(&read(path)?, ip), false)
        }
        _ => return Err((2, USAGE.into())),
    };
    let entries = entries.map_err(|error| (1, format!("server list rejected: {error}")))?;
    if refresh {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()
            .map_err(|error| (1, format!("starting refresh: {error}")))?;
        return runtime.block_on(refresh_registry(&entries)).map_err(|error| (1, error));
    }
    Ok(format!("validated {} server list entries\n", entries.len()))
}

fn read(path: &str) -> Result<String, (u8, String)> {
    use std::io::Read;

    const MAX_BYTES: u64 = 256 * 1024;
    let file = std::fs::File::open(path).map_err(|error| (1, format!("{path}: {error}")))?;
    let mut text = String::new();
    let received = file.take(MAX_BYTES + 1).read_to_string(&mut text)
        .map_err(|error| (1, format!("{path}: {error}")))?;
    if received as u64 > MAX_BYTES {
        return Err((1, format!("{path}: file exceeds 256 KiB")));
    }
    Ok(text)
}
