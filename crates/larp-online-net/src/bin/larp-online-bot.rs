//! larp-online-bot: a stand-in player for testing without a second copy of
//! the game. It walks a 5 m circle around a point and prints what it hears.
//!
//! ```text
//! larp-online-bot SERVER:PORT [--name NAME] [--pin FINGERPRINT] [--password PASS] [--at X Y Z] [--demo] [--away M] [--pause START SECONDS]
//! larp-online-bot SERVER:PORT --probe --pin FINGERPRINT
//! larp-online-bot SERVER:PORT --status
//! ```
//!
//! With `--demo`, cycles 6 s walk (~1.5 m/s) -> 5 s idle -> 6 s sprint (~5.5 m/s).
//! With `--away M`, the circle moves M metres east for 20 s of every 40 (first 20 s at home),
//! for testing what the game does as a player leaves range and comes back.
//! With `--pause START SECONDS`, it withholds position updates for that interval while connected.
//! With `--chat-stdin`, each input line is sent as chat or a slash command.

use std::collections::HashMap;
use std::io::{self, BufRead};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use larp_online_net::browser;
use larp_online_net::client::{self, Config, Event};
use larp_online_net::proto::{AMBIENT_LIMIT, TRAFFIC_LIMIT, TRAFFIC_SEATS, AmbientFrame, AmbientPed, LocalState, TrafficCar, VehicleState};
use larp_online_net::tls::parse_fingerprint;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

fn probe(config: &Config) -> ExitCode {
    if config.fingerprint.is_none() {
        let resolved_pin = config.resolve_invite().ok().and_then(|c| c.fingerprint);
        if resolved_pin.is_none() {
            eprintln!("--probe requires --pin with the server's fingerprint, or a pinned invite");
            return ExitCode::from(2);
        }
    }

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    let result = runtime.block_on(async {
        let stop = AtomicBool::new(false);
        let report = |event| {
            if matches!(event, Event::Connected { .. }) {
                stop.store(true, Ordering::Release);
            }
        };
        let attempt = client::session_until(config, &|| None, &report, &stop);
        tokio::pin!(attempt);
        let outcome = tokio::time::timeout(PROBE_TIMEOUT, &mut attempt).await;
        let welcomed = stop.load(Ordering::Acquire);
        if outcome.is_err() {
            stop.store(true, Ordering::Release);
            attempt.await;
        }
        match outcome {
            _ if welcomed => Ok(()),
            Ok(reason) => Err(reason),
            Err(_) => Err(format!("no server welcome within {} seconds", PROBE_TIMEOUT.as_secs())),
        }
    });
    runtime.shutdown_background();

    match result {
        Ok(()) => {
            println!("Joined {}. Certificate fingerprint verified.", config.server);
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("Join check failed for {}: {reason}", config.server);
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(server) = args.next() else {
        eprintln!("usage: larp-online-bot SERVER:PORT [--name NAME] [--pin FINGERPRINT] [--password PASS] [--at X Y Z] [--demo] [--away M] [--pause START SECONDS] [--model HEX] [--switch-model SECONDS HEX] [--veh | --vehicle-model HEX] [--switch-seat SECONDS SEAT]");
        eprintln!("       larp-online-bot SERVER:PORT --probe --pin FINGERPRINT");
        eprintln!("       larp-online-bot SERVER:PORT --status");
        eprintln!("       Add --chat-stdin to send chat or slash commands from standard input");
        eprintln!("       larp-online-bot SERVER:PORT [--pedestrian-model HEX] [--traffic-model HEX] [--at X Y Z]");
        eprintln!("       Add --traffic-driver-model HEX or --traffic-passenger-model HEX with --traffic-model");
        return ExitCode::from(2);
    };
    let mut config = Config { server, name: "bot".into(), ..Default::default() };
    let mut at = [-6720.0f32, 4190.0, 3.0];
    let mut demo = false;
    let mut away = 0.0f32;
    let mut pause = None;
    let mut veh_model = None;
    let mut model = None;
    let mut switch_model = None;
    let mut switch_seat = None;
    let mut pedestrian_model = None;
    let mut traffic_model = None;
    let mut occupants = [0; TRAFFIC_SEATS];
    let parse_model = |value: String| u64::from_str_radix(value.trim_start_matches("0x"), 16).expect("hex model asset hash");
    let mut probe_only = false;
    let mut chat_stdin = false;
    let mut status_only = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--name" => config.name = args.next().expect("NAME"),
            "--pin" => {
                let Some(pin) = args.next().and_then(|value| parse_fingerprint(&value)) else {
                    eprintln!("--pin requires a 64-digit hexadecimal fingerprint");
                    return ExitCode::from(2);
                };
                config.fingerprint = Some(pin);
            }
            "--password" => config.password = Some(args.next().expect("PASSWORD")),
            "--probe" => probe_only = true,
            "--chat-stdin" => chat_stdin = true,
            "--status" => status_only = true,
            "--at" => at = [0, 1, 2].map(|_| args.next().and_then(|v| v.parse().ok()).expect("X Y Z")),
            "--demo" => demo = true,
            "--away" => away = args.next().and_then(|v| v.parse().ok()).expect("M"),
            "--veh" => { veh_model.get_or_insert(0); }
            "--vehicle-model" => veh_model = Some(parse_model(args.next().expect("HEX"))),
            "--switch-seat" => {
                let seconds = args.next().and_then(|v| v.parse::<u64>().ok()).expect("SECONDS");
                let seat = args.next().and_then(|v| v.parse::<u8>().ok()).filter(|&seat| seat <= 15).expect("seat 0 through 15");
                switch_seat = Some((Duration::from_secs(seconds), seat));
            }
            "--model" => model = Some(parse_model(args.next().expect("HEX"))),
            "--pedestrian-model" => pedestrian_model = Some(parse_model(args.next().expect("HEX"))),
            "--traffic-model" => traffic_model = Some(parse_model(args.next().expect("HEX"))),
            "--traffic-driver-model" => occupants[0] = parse_model(args.next().expect("HEX")),
            "--traffic-passenger-model" => occupants[1] = parse_model(args.next().expect("HEX")),
            "--switch-model" => {
                let seconds: u64 = args.next().and_then(|v| v.parse().ok()).expect("SECONDS");
                switch_model = Some((Duration::from_secs(seconds), parse_model(args.next().expect("HEX"))));
            }
            "--pause" => {
                let start: u64 = args.next().and_then(|v| v.parse().ok()).expect("START in seconds");
                let length = args.next().and_then(|v| v.parse().ok()).expect("SECONDS");
                let end = start.checked_add(length).filter(|&end| end > start).expect("positive pause duration");
                pause = Some(start..end);
            }
            other => panic!("unknown argument {other}"),
        }
    }
    if status_only {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
        let res = rt.block_on(browser::probe_status(&config.server, PROBE_TIMEOUT));
        rt.shutdown_background();
        return match res {
            Ok(st) => {
                println!("{}", st.to_json());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("status query failed for {}: {e}", config.server);
                ExitCode::FAILURE
            }
        };
    }
    if probe_only {
        return probe(&config);
    }

    let start = Instant::now();
    let was_paused = AtomicBool::new(false);
    let local = move || {
        let elapsed = start.elapsed();
        if let Some(pause) = &pause {
            let paused = pause.contains(&elapsed.as_secs());
            if was_paused.swap(paused, Ordering::Relaxed) != paused {
                let action = if paused { "paused" } else { "resumed" };
                println!("position updates {action} at {:.3} s", elapsed.as_secs_f32());
            }
            if paused {
                return None;
            }
        }
        let model = switch_model.filter(|(when, _)| elapsed >= *when).map(|(_, hash)| hash).or(model);
        let seat = switch_seat.filter(|(when, _)| elapsed >= *when).map_or(0, |(_, seat)| seat);
        let elapsed = elapsed.as_secs_f32();
        let angle = if !demo {
            elapsed * 0.3 // about 1.5 m/s on a 5 m circle
        } else {
            let cyc = elapsed % 17.0;
            let laps = (elapsed / 17.0).floor();
            // 6 s walk @ 0.3 rad/s (= 1.8 rad) + 5 s idle + 6 s sprint @ 1.1 rad/s (= 6.6 rad)
            let lap_angle = 1.8 + 6.6;
            let phase_angle = if cyc < 6.0 {
                cyc * 0.3
            } else if cyc < 11.0 {
                1.8
            } else {
                1.8 + (cyc - 11.0) * 1.1
            };
            laps * lap_angle + phase_angle
        };
        let east = if (elapsed % 40.0) >= 20.0 { away } else { 0.0 };
        let radius = if veh_model.is_some() { 10.0 } else { 5.0 };
        let position = [at[0] + east + radius * angle.cos(), at[1] + radius * angle.sin(), at[2]];
        let heading = angle + std::f32::consts::FRAC_PI_2;
        let vehicle = veh_model.map(|model| {
            let hz = heading - std::f32::consts::FRAC_PI_2;
            let (s, c) = (hz * 0.5).sin_cos();
            let spd = radius * if demo { 0.6 } else { 0.3 };
            VehicleState {
                id: 0x7000_0001,
                model,
                seat,
                position,
                quat: [0.0, 0.0, s, c],
                velocity: [-spd * angle.sin(), spd * angle.cos(), 0.0],
            }
        });
        let ambient = (pedestrian_model.is_some() || traffic_model.is_some()).then(|| {
            let mut peds = [None; AMBIENT_LIMIT];
            peds[0] = pedestrian_model.map(|model| AmbientPed { id: 1, model, position: [position[0] + 4.0, position[1], position[2]], heading });
            let mut cars = [None; TRAFFIC_LIMIT];
            let (s, c) = (angle * 0.5).sin_cos();
            cars[0] = traffic_model.map(|model| TrafficCar {
                id: 2, model, position: [position[0] - 5.0, position[1], position[2]],
                quat: [0.0, 0.0, s, c], velocity: [-1.5 * angle.sin(), 1.5 * angle.cos(), 0.0],
                occupants,
            });
            AmbientFrame { seq: (elapsed * 2.5) as u32, peds, cars }
        });
        Some(LocalState { position, heading, model, vehicle, ambient, health: 100.0, ..Default::default() })
    };
    let last_print: Mutex<HashMap<u16, Instant>> = Mutex::default();
    let events = move |e: Event| match e {
        Event::Peer { id, state } => {
            let mut last = last_print.lock().unwrap();
            if last.get(&id).is_none_or(|t| t.elapsed().as_secs() >= 1) {
                last.insert(id, Instant::now());
                let [x, y, z] = state.position;
                if let Some(v) = state.vehicle {
                    println!("player {id} at {x:.2} {y:.2} {z:.2} (seq {}, vehicle {:#010x}, model {:#018x}, seat {})",
                        state.seq, v.id, v.model, v.seat);
                } else {
                    println!("player {id} at {x:.2} {y:.2} {z:.2} (seq {})", state.seq);
                }
            }
        }
        other => println!("{other:?}"),
    };
    let client = client::spawn(config, Box::new(local), Box::new(events)).expect("thread");
    if chat_stdin {
        for line in io::stdin().lock().lines() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    eprintln!("Could not read chat input: {error}");
                    client.stop();
                    return ExitCode::FAILURE;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            if let Err(error) = client.send_chat(line.trim()) {
                eprintln!("Could not send chat: {error}");
            }
        }
        client.stop();
        return ExitCode::SUCCESS;
    }
    loop {
        std::thread::park();
    }
}
