//! larp-online-server: hardened QUIC online hub (`7788/UDP` by default).
//!
//! Supports optional zero-decryption UDP relaying (`--relay`), tunnel/domain
//! announcements (`--tunnel-address`), password, whitelist, `--max-players`,
//! `--no-pvp`, IP-leak safeguards for `--public`, `LOSTAT?` status probes, and
//! console commands (`status`, `list`, `kick`, `ban`, `unban`, `whitelist`, `say`).

use std::io::BufRead;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use larp_online_net::browser::InviteCode;
use larp_online_net::server::{self, ServerOptions, validate_server_options};
use larp_online_net::{relay, tls};

const DEFAULT_BIND: &str = "0.0.0.0:7788";
const DEFAULT_RELAY_LOCAL_BIND: &str = "127.0.0.1:0";

fn main() -> ExitCode {
    let mut bind: Option<String> = None;
    let mut dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default();
    let mut opts = ServerOptions::default();
    let mut profiles = false;
    let mut race_course = None;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--help" | "-h" => {
                println!(
                    "usage: larp-online-server [--bind ADDR:PORT] [--dir DIR] [--name NAME] [--public]\n\
                     \x20      [--relay TUNNEL_HOST:PORT] [--tunnel-address HOST:PORT] [--password PASS]\n\
                     \x20      [--whitelist A,B,...] [--max-players N] [--no-pvp] [--profiles]\n\
                     \x20      [--race-course COURSE_FILE] [--mission MISSION_FILE] [--arenas ARENA_FILE]\n\
                     \x20      [--shared-population]"
                );
                return ExitCode::SUCCESS;
            }
            "--bind" => bind = Some(args.next().unwrap_or_default()),
            "--dir" => dir = PathBuf::from(args.next().unwrap_or_default()),
            "--name" => opts.name = args.next().unwrap_or_default(),
            "--public" => opts.public = true,
            "--profiles" => profiles = true,
            "--shared-population" | "--shared-pedestrians" => opts.shared_pedestrians = true,
            "--arenas" => {
                let Some(path) = args.next() else {
                    eprintln!("--arenas requires a file path");
                    return ExitCode::from(2);
                };
                match larp_online_net::arena::load(std::path::Path::new(&path)) {
                    Ok(arenas) => opts.arenas = arenas,
                    Err(error) => {
                        eprintln!("arena file: {error}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--race-course" => {
                let Some(path) = args.next() else {
                    eprintln!("--race-course requires a file path");
                    return ExitCode::from(2);
                };
                race_course = Some(PathBuf::from(path));
            }
            "--mission" => {
                let Some(path) = args.next() else {
                    eprintln!("--mission requires a file path");
                    return ExitCode::from(2);
                };
                match larp_online_net::mission::MissionPlan::load(std::path::Path::new(&path)) {
                    Ok(plan) => opts.mission_plan = Some(plan),
                    Err(error) => {
                        eprintln!("mission file: {error}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--relay" => opts.relay = Some(args.next().unwrap_or_default()),
            "--tunnel-address" | "--public-address" => opts.tunnel_address = Some(args.next().unwrap_or_default()),
            "--password" => opts.password = Some(args.next().unwrap_or_default()),
            "--max-players" => {
                let raw = args.next().unwrap_or_default();
                let Ok(n) = raw.parse::<usize>() else {
                    eprintln!("--max-players: invalid integer {raw:?}");
                    return ExitCode::from(2);
                };
                opts.max_players = n;
            }
            "--whitelist" => {
                let raw = args.next().unwrap_or_default();
                for name in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    opts.whitelist.insert(name.to_ascii_lowercase());
                }
            }
            "--no-pvp" => opts.pvp = false,
            other => {
                eprintln!("unknown option {other:?}; pass --help for usage");
                return ExitCode::from(2);
            }
        }
    }

    if profiles {
        opts.profile_directory = Some(dir.join("profiles"));
    }
    if let Some(path) = race_course {
        match larp_online_net::race::Course::load(&path) {
            Ok(course) => opts.race_course = Some(course),
            Err(error) => {
                eprintln!("race course {}: {error}", path.display());
                return ExitCode::from(2);
            }
        }
    }
    if let Err(reason) = validate_server_options(&opts) {
        eprintln!("configuration error: {reason}");
        return ExitCode::from(2);
    }
    let relay_token = if opts.relay.is_some() {
        match std::env::var("LARP_ONLINE_RELAY_TOKEN") {
            Ok(token)
                if (relay::MIN_RELAY_TOKEN_BYTES..=relay::MAX_RELAY_TOKEN_BYTES).contains(&token.len()) =>
            {
                Some(token)
            }
            Ok(_) => {
                eprintln!("LARP_ONLINE_RELAY_TOKEN must be 32–128 bytes when --relay is used");
                return ExitCode::from(2);
            }
            Err(_) => {
                eprintln!("set LARP_ONLINE_RELAY_TOKEN to the relay's shared secret when --relay is used");
                return ExitCode::from(2);
            }
        }
    } else {
        None
    };

    let bind_str = bind.unwrap_or_else(|| {
        if opts.relay.is_some() { DEFAULT_RELAY_LOCAL_BIND.to_owned() } else { DEFAULT_BIND.to_owned() }
    });
    let addr: SocketAddr = match bind_str.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("--bind {bind_str}: {e}");
            return ExitCode::from(2);
        }
    };

    if let Some(directory) = &opts.profile_directory {
        if let Err(error) = std::fs::create_dir_all(directory) {
            eprintln!("creating profile directory {}: {error}", directory.display());
            return ExitCode::FAILURE;
        }
    }
    let identity = match tls::Identity::load_or_create(&dir) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("certificate in {}: {e}", dir.display());
            return ExitCode::FAILURE;
        }
    };
    let fingerprint = identity.fingerprint();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    rt.block_on(async {
        let initial_status = opts.initial_status();
        let (endpoint, status) = match server::bind_server_with_status(addr, identity.server_config(), initial_status.clone()) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("bind {addr}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let local_addr = endpoint.local_addr().unwrap_or(addr);

        let relay_handle = if let Some(relay_target) = &opts.relay {
            let resolved = tokio::net::lookup_host(relay_target).await.ok().and_then(|mut it| it.next());
            let Some(tunnel_addr) = resolved else {
                eprintln!("--relay {relay_target}: could not resolve address");
                return ExitCode::FAILURE;
            };
            let Some(token) = relay_token.as_deref() else {
                eprintln!("relay token unexpectedly unavailable");
                return ExitCode::FAILURE;
            };
            match relay::connect_relay(
                tunnel_addr,
                local_addr,
                initial_status,
                token.as_bytes(),
                |line| println!("{line}"),
            )
            .await
            {
                Ok((handle, pub_port)) => {
                    println!("relay tunnel connected to {tunnel_addr} (relay public UDP port {pub_port})");
                    Some(handle)
                }
                Err(e) => {
                    eprintln!("relay {relay_target}: {e}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };

        if opts.public {
            println!("NOTICE: --public enabled. Shares: server name, player count/max, protocol, PvP flag.");
            if opts.relay.is_some() {
                println!("NOTICE: players see the relay address only; the relay operator sees your host IP.");
            } else if let Some(tun) = &opts.tunnel_address {
                println!("NOTICE: players connect to configured tunnel hostname {tun}.");
            }
        }

        println!("larp-online-server {:?} listening on {} (UDP)", opts.name, local_addr);
        println!("fingerprint {fingerprint}");
        if let Some(tun) = &opts.tunnel_address {
            let invite = InviteCode {
                server: tun.clone(),
                fingerprint: Some(fingerprint.clone()),
                password: None,
            }
            .encode();
            println!("invite {invite}");
        }
        println!(
            "rules: max_players={} pvp={} password={} whitelist={}",
            opts.normalized_max_players(),
            opts.pvp,
            opts.password.as_ref().is_some_and(|p| !p.is_empty()),
            opts.whitelist.len(),
        );

        let handle = server::new_handle(opts, status, relay_handle);
        spawn_console(handle.clone());
        server::serve_hub(endpoint, handle, |line| println!("{line}")).await;
        ExitCode::SUCCESS
    })
}

fn spawn_console(handle: server::ServerHandle) {
    std::thread::Builder::new()
        .name("larp-online-console".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut lines = stdin.lock().lines();
            while let Some(Ok(line)) = lines.next() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let mut parts = trimmed.splitn(2, char::is_whitespace);
                let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
                let arg = parts.next().unwrap_or("").trim();
                match cmd.as_str() {
                    "help" | "?" => {
                        println!("commands: status | list | kick <id|name> | ban <id|name|ip> | unban <ip> | whitelist <add|remove|list> | say <msg> | door <hex-hash> <open|close>");
                    }
                    "status" => println!("{}", handle.status().to_json()),
                    "list" => {
                        let peers = handle.list_peers();
                        if peers.is_empty() {
                            println!("no players connected");
                        } else {
                            for (id, name, addr) in peers {
                                println!("#{id}  {name}  ({addr})");
                            }
                        }
                    }
                    "kick" if !arg.is_empty() => {
                        let n = handle.kick(arg);
                        println!("kicked {n} player(s)");
                    }
                    "ban" if !arg.is_empty() => {
                        println!("{}", handle.ban(arg));
                    }
                    "unban" if !arg.is_empty() => {
                        println!("unbanned={}", handle.unban(arg));
                    }
                    "say" if !arg.is_empty() => {
                        let n = handle.say(arg);
                        println!("broadcast to {n} player(s)");
                    }
                    "door" => {
                        let args: Vec<_> = arg.split_whitespace().collect();
                        match args.as_slice() {
                            [hash, state @ ("open" | "close")] => {
                                let hash = hash.strip_prefix("0x").or_else(|| hash.strip_prefix("0X")).unwrap_or(hash);
                                match u64::from_str_radix(hash, 16) {
                                    Ok(hash) => match handle.set_door(hash, *state == "open") {
                                        Ok(n) => println!("door {hash:#018x} {state} queued for {n} player(s)"),
                                        Err(reason) => println!("door: {reason}"),
                                    },
                                    Err(_) => println!("door: expected a hexadecimal hash"),
                                }
                            }
                            _ => println!("usage: door <hex-hash> <open|close>"),
                        }
                    }
                    "whitelist" => {
                        let mut sub = arg.splitn(2, char::is_whitespace);
                        match (sub.next().unwrap_or(""), sub.next().unwrap_or("").trim()) {
                            ("list", _) | ("", _) => println!("whitelist: {:?}", handle.whitelist_list()),
                            ("add", n) if !n.is_empty() => println!("added={}", handle.whitelist_add(n)),
                            ("remove", n) if !n.is_empty() => println!("removed={}", handle.whitelist_remove(n)),
                            _ => println!("usage: whitelist list | add <name> | remove <name>"),
                        }
                    }
                    _ => println!("unknown command {cmd:?}; type help"),
                }
            }
        })
        .ok();
}
