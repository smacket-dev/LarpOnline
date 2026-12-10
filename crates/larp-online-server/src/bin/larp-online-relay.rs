//! larp-online-relay: zero-decryption UDP tunnel for `larp-online-server`.
//!
//! Forwards opaque QUIC packets (and `LOSTAT?` probes) between players on
//! `--public` and a host server registered outbound on `--tunnel`, hiding the
//! host's home IP from players without ever seeing TLS keys or plaintext.
//!
//! ```text
//! larp-online-relay [--public 0.0.0.0:7789] [--tunnel 0.0.0.0:7790]
//! ```

use std::net::SocketAddr;
use std::process::ExitCode;

use larp_online_net::relay;
use tokio::net::UdpSocket;

const DEFAULT_PUBLIC: &str = "0.0.0.0:7789";
const DEFAULT_TUNNEL: &str = "0.0.0.0:7790";

fn main() -> ExitCode {
    let mut public_bind = DEFAULT_PUBLIC.to_owned();
    let mut tunnel_bind = DEFAULT_TUNNEL.to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--help" | "-h" => {
                println!(
                    "usage: larp-online-relay [--public ADDR:PORT] [--tunnel ADDR:PORT]\n\
                     \x20      set LARP_ONLINE_RELAY_TOKEN to a shared secret of 32–128 bytes"
                );
                return ExitCode::SUCCESS;
            }
            "--public" => public_bind = args.next().unwrap_or_default(),
            "--tunnel" => tunnel_bind = args.next().unwrap_or_default(),
            other => {
                eprintln!("unknown option {other:?}\nusage: larp-online-relay [--public ADDR:PORT] [--tunnel ADDR:PORT]");
                return ExitCode::from(2);
            }
        }
    }

    let token = match std::env::var("LARP_ONLINE_RELAY_TOKEN") {
        Ok(token)
            if (larp_online_net::relay::MIN_RELAY_TOKEN_BYTES..=larp_online_net::relay::MAX_RELAY_TOKEN_BYTES)
                .contains(&token.len()) =>
        {
            token
        }
        Ok(_) => {
            eprintln!("LARP_ONLINE_RELAY_TOKEN must be 32–128 bytes");
            return ExitCode::from(2);
        }
        Err(_) => {
            eprintln!("set LARP_ONLINE_RELAY_TOKEN to a shared secret of 32–128 bytes");
            return ExitCode::from(2);
        }
    };

    let pub_addr: SocketAddr = match public_bind.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("--public {public_bind}: {e}");
            return ExitCode::from(2);
        }
    };
    let tun_addr: SocketAddr = match tunnel_bind.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("--tunnel {tunnel_bind}: {e}");
            return ExitCode::from(2);
        }
    };

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    rt.block_on(async {
        let pub_sock = match UdpSocket::bind(pub_addr).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("bind public {pub_addr}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let tun_sock = match UdpSocket::bind(tun_addr).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("bind tunnel {tun_addr}: {e}");
                return ExitCode::FAILURE;
            }
        };
        println!(
            "larp-online-relay public UDP {} | tunnel UDP {}",
            pub_sock.local_addr().unwrap_or(pub_addr),
            tun_sock.local_addr().unwrap_or(tun_addr)
        );
        println!("note: zero-decryption tunnel (TLS keys remain end-to-end on host & players)");
        if let Err(e) = relay::run_relay(pub_sock, tun_sock, token.as_bytes(), |line| println!("{line}")).await {
            eprintln!("relay stopped: {e}");
            return ExitCode::FAILURE;
        }
        ExitCode::SUCCESS
    })
}
