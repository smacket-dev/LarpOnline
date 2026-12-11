//! End to end on loopback: a server and two clients; each sees the other
//! join, receives the other's states, and sees it leave.

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use larp_online_net::client::{self, Config, Event};
use larp_online_net::proto::{Control, LocalState, PROTOCOL, VehicleState, read_control, write_control};
use larp_online_net::{browser, directory, relay, server, tls};

fn events() -> (Arc<Mutex<Vec<Event>>>, impl Fn(Event) + Send + Sync + Clone) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    (log, move |e| l.lock().unwrap().push(e))
}

#[tokio::test]
async fn private_mission_follows_host_and_clears_on_handoff() {
    use larp_online_net::proto::{MissionPhase, PROLOGUE_PROGRAM};

    let identity = tls::Identity::generate();
    let opts = server::ServerOptions::default();
    let (endpoint, status) = server::bind_server_with_status(
        "127.0.0.1:0".parse().unwrap(), identity.server_config(), opts.initial_status(),
    ).unwrap();
    let handle = server::new_handle(opts, status, None);
    tokio::spawn(server::serve_hub(endpoint.clone(), handle, |_| {}));

    let spawn = |name: &str| {
        let (log, listener) = events();
        let config = Config {
            server: endpoint.local_addr().unwrap().to_string(),
            fingerprint: Some(identity.fingerprint()), name: name.into(), ..Default::default()
        };
        let client = client::spawn(config, Box::new(|| None), Box::new(listener)).unwrap();
        (client, log)
    };
    async fn wait(log: &Mutex<Vec<Event>>, check: impl Fn(&Event) -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !log.lock().unwrap().iter().any(&check) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("expected private mission event");
    }
    let mission = |host, revision, phase, ready: &[u16]| Event::Mission { host, revision, phase, ready: ready.to_vec() };
    let (host, host_log) = spawn("Host");
    wait(&host_log, |e| *e == mission(1, 0, None, &[])).await;

    let opening = MissionPhase { program: PROLOGUE_PROGRAM, instance: 44, phase: 0x2ed3_a984 };
    let next = MissionPhase { phase: 0x88de_9033, ..opening };
    host.send_mission(Some(opening)).unwrap();
    wait(&host_log, |e| *e == mission(1, 1, Some(opening), &[])).await;

    let (guest, guest_log) = spawn("Guest");
    wait(&guest_log, |e| *e == mission(1, 1, Some(opening), &[])).await;
    guest.send_mission(Some(next)).unwrap();
    let guest_opening = MissionPhase { instance: 92, ..opening };
    let guest_next = MissionPhase { instance: 92, ..next };
    guest.observe_mission(1, 1, Some(guest_next)).unwrap();
    guest.send_chat("mismatched phase processed").unwrap();
    wait(&host_log, |e| matches!(e, Event::Chat { text, .. } if text == "mismatched phase processed")).await;
    assert!(!host_log.lock().unwrap().contains(&mission(1, 1, Some(opening), &[2])));
    guest.observe_mission(1, 1, Some(guest_opening)).unwrap();
    wait(&host_log, |e| *e == mission(1, 1, Some(opening), &[2])).await;
    assert!(!guest_log.lock().unwrap().iter().any(|e| matches!(e,
        Event::Mission { host: 1, phase: Some(phase), .. } if *phase == next
    )));

    let (observer, observer_log) = spawn("Observer");
    wait(&observer_log, |e| *e == mission(1, 1, Some(opening), &[2])).await;
    host.send_mission(Some(next)).unwrap();
    wait(&guest_log, |e| *e == mission(1, 2, Some(next), &[])).await;
    guest.observe_mission(1, 1, Some(guest_next)).unwrap();
    guest.send_chat("stale readiness processed").unwrap();
    wait(&host_log, |e| matches!(e, Event::Chat { text, .. } if text == "stale readiness processed")).await;
    assert!(!host_log.lock().unwrap().contains(&mission(1, 2, Some(next), &[2])));
    guest.observe_mission(1, 2, Some(guest_next)).unwrap();
    wait(&observer_log, |e| *e == mission(1, 2, Some(next), &[2])).await;
    observer_log.lock().unwrap().retain(|e| *e != mission(1, 2, Some(next), &[]));
    guest.observe_mission(1, 2, None).unwrap();
    wait(&observer_log, |e| *e == mission(1, 2, Some(next), &[])).await;
    guest.observe_mission(1, 2, Some(guest_next)).unwrap();
    observer.observe_mission(1, 2, Some(MissionPhase { instance: 13, ..next })).unwrap();
    wait(&host_log, |e| *e == mission(1, 2, Some(next), &[2, 3])).await;
    tokio::task::spawn_blocking(move || observer.stop()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let restored = host_log.lock().unwrap().iter()
                .skip_while(|e| **e != Event::Left { id: 3 })
                .any(|e| *e == mission(1, 2, Some(next), &[2]));
            if restored { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("departed guest removed from mission roster");
    host.send_mission(None).unwrap();
    wait(&guest_log, |e| *e == mission(1, 3, None, &[])).await;
    let retry = MissionPhase { instance: 45, ..opening };
    host.send_mission(Some(retry)).unwrap();
    wait(&guest_log, |e| *e == mission(1, 4, Some(retry), &[])).await;

    tokio::task::spawn_blocking(move || host.stop()).await.unwrap();
    wait(&guest_log, |e| *e == mission(2, 5, None, &[])).await;
    let (late, late_log) = spawn("Late guest");
    wait(&late_log, |e| *e == mission(2, 5, None, &[])).await;
    guest.send_mission(Some(opening)).unwrap();
    wait(&late_log, |e| *e == mission(2, 6, Some(opening), &[])).await;
    tokio::task::spawn_blocking(move || { guest.stop(); late.stop(); }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn configured_arena_requires_both_players_inside_for_pvp() {
    let identity = tls::Identity::generate();
    let arenas = larp_online_net::arena::parse("Pier | -5 -2 -3 5 12 3").unwrap();
    let arena = arenas[0].clone();
    let opts = server::ServerOptions { arenas, ..Default::default() };
    let (endpoint, status) = server::bind_server_with_status(
        "127.0.0.1:0".parse().unwrap(), identity.server_config(), opts.initial_status(),
    ).unwrap();
    let handle = server::new_handle(opts, status, None);
    tokio::spawn(server::serve_hub(endpoint.clone(), handle, |_| {}));
    let config = |name: &str| Config {
        server: endpoint.local_addr().unwrap().to_string(), name: name.into(),
        fingerprint: Some(identity.fingerprint()), ..Default::default()
    };
    async fn wait(log: &Mutex<Vec<Event>>, check: impl Fn(&Event) -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !log.lock().unwrap().iter().any(&check) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
    }
    let (first_log, first_events) = events();
    let (second_log, second_events) = events();
    let outside = Arc::new(AtomicBool::new(true));
    let weapon = larp_online_net::proto::UNARMED_HASH;
    let first = client::spawn(config("Driver"),
        Box::new(move || Some(LocalState { health: 100.0, weapon, ..Default::default() })),
        Box::new(first_events)).unwrap();
    wait(&first_log, |e| *e == Event::Arena(arena.clone())).await;
    let second = client::spawn(config("Passenger"), Box::new({
        let outside = outside.clone();
        move || Some(LocalState {
            position: [0.0, if outside.load(Ordering::Relaxed) { 14.0 } else { 10.0 }, 0.0],
            health: 100.0, ..Default::default()
        })
    }), Box::new(second_events)).unwrap();
    wait(&second_log, |e| *e == Event::Arena(arena.clone())).await;
    wait(&first_log, |e| matches!(e, Event::Peer { id: 2, state } if state.position[1] == 14.0)).await;
    first.send_hit(2, weapon, 10.0).unwrap();
    first.send_chat("outside checked").unwrap();
    wait(&second_log, |e| matches!(e, Event::Chat { text, .. } if text == "outside checked")).await;
    assert!(!second_log.lock().unwrap().iter().any(|e| matches!(e, Event::Hit { .. })));
    outside.store(false, Ordering::Relaxed);
    wait(&first_log, |e| matches!(e, Event::Peer { id: 2, state } if state.position[1] == 10.0)).await;
    first.send_hit(2, weapon, 10.0).unwrap();
    wait(&second_log, |e| matches!(e, Event::Hit { attacker: 1, target: 2, .. })).await;
    tokio::task::spawn_blocking(move || { first.stop(); second.stop(); }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn shared_pedestrians_follow_the_current_source() {
    use larp_online_net::proto::{AMBIENT_LIMIT, TRAFFIC_LIMIT, TRAFFIC_SEATS, AmbientFrame, AmbientPed, TrafficCar};
    let identity = tls::Identity::generate();
    let opts = server::ServerOptions { shared_pedestrians: true, ..Default::default() };
    let (endpoint, status) = server::bind_server_with_status(
        "127.0.0.1:0".parse().unwrap(), identity.server_config(), opts.initial_status(),
    ).unwrap();
    let handle = server::new_handle(opts, status, None);
    tokio::spawn(server::serve_hub(endpoint.clone(), handle, |_| {}));
    let spawn = |name: &str, ped_id: u32| {
        let (log, listener) = events();
        let config = Config {
            server: endpoint.local_addr().unwrap().to_string(),
            fingerprint: Some(identity.fingerprint()), name: name.into(), ..Default::default()
        };
        let mut peds = [None; AMBIENT_LIMIT];
        peds[0] = Some(AmbientPed { id: ped_id, model: 0x123456789abcdef0, position: [2.0, 0.0, 0.0], heading: 1.0 });
        let mut cars = [None; TRAFFIC_LIMIT];
        let mut occupants = [0; TRAFFIC_SEATS];
        occupants[0] = 0x456789abcdef0123;
        cars[0] = Some(TrafficCar { id: ped_id + 100, model: 0x9876543210abcdef, position: [5.0, 0.0, 0.0],
            quat: [0.0, 0.0, 0.0, 1.0], velocity: [3.0, 0.0, 0.0], occupants });
        let start = std::time::Instant::now();
        let client = client::spawn(config, Box::new(move || Some(LocalState {
            position: [0.0; 3],
            ambient: Some(AmbientFrame { seq: (start.elapsed().as_millis() / 130) as u32, peds, cars }),
            ..Default::default()
        })), Box::new(listener)).unwrap();
        (client, log)
    };
    async fn wait(log: &Mutex<Vec<Event>>, check: impl Fn(&Event) -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !log.lock().unwrap().iter().any(&check) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("expected ambient event");
    }
    let (first, first_log) = spawn("Source", 11);
    wait(&first_log, |event| *event == Event::AmbientSource(1)).await;
    let (second, second_log) = spawn("Next source", 22);
    wait(&second_log, |event| matches!(event, Event::Ambient { source: 1, frame } if frame.peds[0].unwrap().id == 11)).await;
    let (third, third_log) = spawn("Observer", 33);
    wait(&third_log, |event| matches!(event, Event::Ambient { source: 1, .. })).await;
    assert!(!third_log.lock().unwrap().iter().any(|event| matches!(event, Event::Ambient { source: 2 | 3, .. })));
    tokio::task::spawn_blocking(move || first.stop()).await.unwrap();
    wait(&third_log, |event| *event == Event::AmbientSource(2)).await;
    wait(&third_log, |event| matches!(event, Event::Ambient { source: 2, frame }
        if frame.peds[0].unwrap().id == 22 && frame.cars[0].unwrap().id == 122
            && frame.cars[0].unwrap().occupants[0] == 0x456789abcdef0123)).await;
    tokio::task::spawn_blocking(move || { second.stop(); third.stop(); }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn console_doors_reach_connected_clients_and_late_joiners() {
    let identity = tls::Identity::generate();
    let opts = server::ServerOptions::default();
    let (endpoint, status) = server::bind_server_with_status(
        "127.0.0.1:0".parse().unwrap(), identity.server_config(), opts.initial_status(),
    ).unwrap();
    let handle = server::new_handle(opts, status, None);
    tokio::spawn(server::serve_hub(endpoint.clone(), handle.clone(), |_| {}));
    let spawn = |name: &str| {
        let config = Config {
            server: endpoint.local_addr().unwrap().to_string(),
            fingerprint: Some(identity.fingerprint()),
            name: name.into(),
            ..Default::default()
        };
        let (log, callback) = events();
        let client = client::spawn(config, Box::new(|| None), Box::new(callback)).unwrap();
        (client, log)
    };
    let wait = |log: Arc<Mutex<Vec<Event>>>, expected: Event| async move {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !log.lock().unwrap().contains(&expected) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap_or_else(|_| panic!("missing event {expected:?}"));
    };
    assert_eq!(handle.set_door(1, false), Ok(0));
    let (first, first_log) = spawn("Alice");
    wait(first_log.clone(), Event::Door { hash: 1, open: false }).await;
    assert_eq!(handle.set_door(1, true), Ok(1));
    wait(first_log, Event::Door { hash: 1, open: true }).await;

    let (late, late_log) = spawn("Bob");
    wait(late_log.clone(), Event::Door { hash: 1, open: true }).await;
    assert!(!late_log.lock().unwrap().contains(&Event::Door { hash: 1, open: false }));
    assert!(handle.set_door(0, false).is_err());
    for hash in 2..=larp_online_net::proto::MAX_MANAGED_DOORS as u64 {
        assert_eq!(handle.set_door(hash, false), Ok(2));
    }
    assert!(handle.set_door(100, true).is_err());
    assert_eq!(handle.set_door(1, false), Ok(2));
    wait(late_log, Event::Door { hash: 1, open: false }).await;
    tokio::task::spawn_blocking(move || { first.stop(); late.stop(); }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn street_race_scores_ordered_checkpoints_and_reports_finish_and_dnf() {
    let identity = tls::Identity::generate();
    let course = larp_online_net::race::Course::parse("Circuit\n0 0 0 3\n0 15 0 3\n0 35 0 3").unwrap();
    let opts = server::ServerOptions { race_course: Some(course), ..Default::default() };
    let (endpoint, status) = server::bind_server_with_status(
        "127.0.0.1:0".parse().unwrap(), identity.server_config(), opts.initial_status(),
    ).unwrap();
    let handle = server::new_handle(opts, status, None);
    tokio::spawn(server::serve_hub(endpoint.clone(), handle, |_| {}));
    let cfg = |name: &str| Config {
        server: endpoint.local_addr().unwrap().to_string(),
        fingerprint: Some(identity.fingerprint()),
        name: name.into(),
        ..Default::default()
    };
    let spawn_driver = |name, id, position: Arc<Mutex<[f32; 3]>>| {
        let (log, callback) = events();
        let client = client::spawn(cfg(name), Box::new(move || {
            let position = *position.lock().unwrap();
            Some(LocalState {
                position,
                health: 100.0,
                vehicle: Some(VehicleState {
                    id, model: 1, seat: 0, position,
                    quat: [0.0, 0.0, 0.0, 1.0], velocity: [0.0; 3],
                }),
                ..Default::default()
            })
        }), Box::new(callback)).unwrap();
        (client, log)
    };
    let a_at = Arc::new(Mutex::new([0.0; 3]));
    let (a, a_log) = spawn_driver("Alice", 11, a_at.clone());
    let (b, b_log) = spawn_driver("Bob", 12, Arc::new(Mutex::new([1.0, 0.0, 0.0])));
    let wait = |log: Arc<Mutex<Vec<Event>>>, message: &'static str| async move {
        tokio::time::timeout(Duration::from_secs(7), async {
            loop {
                if log.lock().unwrap().iter().any(|event| {
                    matches!(event, Event::Chat { id: 0, name, text } if name == "race" && text.contains(message))
                }) { break; }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }).await.unwrap_or_else(|_| panic!("expected race notice {message:?}"));
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while [&a_log, &b_log].iter().any(|log| !log.lock().unwrap().iter().any(|event| matches!(event, Event::Connected { .. }))) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }).await.unwrap();

    a.send_chat("/race join").unwrap();
    b.send_chat("/race join").unwrap();
    wait(a_log.clone(), "Joined").await;
    wait(b_log.clone(), "Joined").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    a.send_chat("/race start").unwrap();
    wait(b_log.clone(), "starts in 5 seconds").await;
    *a_at.lock().unwrap() = [0.0, 10.0, 0.0];
    wait(a_log.clone(), "Countdown canceled").await;
    wait(b_log.clone(), "Countdown canceled").await;
    *a_at.lock().unwrap() = [0.0; 3];
    tokio::time::sleep(Duration::from_millis(250)).await;
    a.send_chat("/race start").unwrap();
    wait(a_log.clone(), "Go!").await;
    wait(a_log.clone(), "Checkpoint 1/2").await;

    *a_at.lock().unwrap() = [0.0, 35.0, 0.0];
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!a_log.lock().unwrap().iter().any(|e| matches!(e, Event::Chat { text, .. } if text.contains("finished in"))));
    *a_at.lock().unwrap() = [0.0, 15.0, 0.0];
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!a_log.lock().unwrap().iter().any(|e| matches!(e, Event::Chat { text, .. } if text.contains("Checkpoint 2/2"))));
    *a_at.lock().unwrap() = [0.0, 10.0, 0.0];
    tokio::time::sleep(Duration::from_millis(150)).await;
    *a_at.lock().unwrap() = [0.0, 15.0, 0.0];
    wait(a_log.clone(), "Checkpoint 2/2").await;
    for y in [22.0, 29.0, 35.0] {
        *a_at.lock().unwrap() = [0.0, y, 0.0];
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    wait(b_log.clone(), "finished in").await;
    b.send_chat("/race leave").unwrap();
    wait(a_log.clone(), "Race ended").await;
    a.send_chat("/race results").unwrap();
    wait(a_log.clone(), "1. Alice").await;
    wait(a_log.clone(), "DNF").await;

    tokio::task::spawn_blocking(move || { a.stop(); b.stop(); }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn checkpoint_survives_restart_and_is_bound_to_the_profile_key() {
    let directory = std::env::temp_dir().join(format!(
        "larp-profile-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
    ));
    std::fs::create_dir(&directory).unwrap();
    let identity = tls::Identity::generate();
    let opts = server::ServerOptions { profile_directory: Some(directory.clone()), ..Default::default() };
    let listen = || {
        let (endpoint, status) = server::bind_server_with_status(
            "127.0.0.1:0".parse().unwrap(), identity.server_config(), opts.initial_status(),
        ).unwrap();
        let handle = server::new_handle(opts.clone(), status, None);
        tokio::spawn(server::serve_hub(endpoint.clone(), handle.clone(), |_| {}));
        (endpoint, handle)
    };
    let config = |endpoint: &quinn::Endpoint, name: &str, key: &str| Config {
        server: endpoint.local_addr().unwrap().to_string(),
        name: name.into(),
        fingerprint: Some(identity.fingerprint()),
        profile_key: larp_online_net::profile::Key::parse(key),
        ..Default::default()
    };
    let wait_until = |check: Box<dyn Fn() -> bool>| async move {
        tokio::time::timeout(Duration::from_secs(3), async move {
            while !check() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("expected server state did not arrive");
    };

    let key = "7e".repeat(32);
    let (endpoint, handle) = listen();
    let (watch_log, watch_event) = events();
    let watcher = client::spawn(config(&endpoint, "Guest", ""), Box::new(|| None), Box::new(watch_event)).unwrap();
    let position = [-1200.0, 2100.0, 12.5];
    let player = client::spawn(config(&endpoint, "First name", &key), Box::new(move || Some(LocalState {
        position, health: 100.0, save_checkpoint: true, ..Default::default()
    })), Box::new(|_| {})).unwrap();
    wait_until(Box::new({
        let watch_log = watch_log.clone();
        move || watch_log.lock().unwrap().iter().any(|e| matches!(e, Event::Peer { state, .. } if state.position == position))
    })).await;

    let duplicate = client::session(&config(&endpoint, "Second name", &key), &|| None, &|_| {}).await;
    assert!(duplicate.contains("already connected"), "{duplicate}");
    tokio::task::spawn_blocking(move || { player.stop(); watcher.stop(); }).await.unwrap();
    wait_until(Box::new(move || handle.status().players == 0)).await;
    endpoint.close(0u32.into(), b"restart");

    let saved_record = std::fs::read_dir(&directory).unwrap().next().unwrap().unwrap().path();
    let saved_bytes = std::fs::read(&saved_record).unwrap();
    let (endpoint, handle) = listen();
    let (resumed, resume_event) = events();
    let unsaved_position = [-50.0, 40.0, 3.5];
    let player = client::spawn(config(&endpoint, "Renamed player", &key), Box::new(move || Some(LocalState {
        position: unsaved_position, health: 100.0, save_checkpoint: false, ..Default::default()
    })), Box::new(resume_event)).unwrap();
    wait_until(Box::new(move || resumed.lock().unwrap().contains(&Event::ProfilePosition(position)))).await;
    let (different, different_event) = events();
    let other = client::spawn(config(&endpoint, "First name", &"47".repeat(32)), Box::new(|| None), Box::new(different_event)).unwrap();
    wait_until(Box::new({
        let different = different.clone();
        move || different.lock().unwrap().iter().any(|e| matches!(e, Event::Peer { state, .. } if state.position == unsaved_position))
    })).await;
    tokio::task::spawn_blocking(move || { other.stop(); player.stop(); }).await.unwrap();
    assert!(!different.lock().unwrap().iter().any(|e| matches!(e, Event::ProfilePosition(_))));
    wait_until(Box::new(move || handle.status().players == 0)).await;
    assert_eq!(std::fs::read(saved_record).unwrap(), saved_bytes);
    endpoint.close(0u32.into(), b"done");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn two_clients_see_each_other() {
    let identity = tls::Identity::generate();
    let fingerprint = identity.fingerprint();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = endpoint.local_addr().unwrap();
    tokio::spawn(server::serve(endpoint.clone(), |_| {}));

    let config = |name: &str, pin: Option<String>| Config { server: addr.to_string(), name: name.into(), fingerprint: pin, password: None, profile_key: None };
    let (a_log, a_events) = events();
    let (b_log, b_events) = events();
    let a = config("alice", Some(fingerprint.clone()));
    let b = config("bob", None);
    let a_task = tokio::spawn(async move {
        client::session(&a, &|| Some(LocalState { position: [1.5, 2.5, 3.0], ..Default::default() }), &a_events).await
    });
    let b_task = tokio::spawn(async move {
        client::session(
            &b,
            &|| Some(LocalState {
                position: [-7.5, 8.5, 9.0],
                heading: 1.0,
                model: Some(0xfedc_ba98_7654_3210),
                weapon: larp_online_net::proto::UNARMED_HASH,
                health: 120.0,
                combat_flags: 0,
                save_checkpoint: false,
                ambient: None,
                vehicle: Some(VehicleState {
                    id: 0x20001,
                    model: 0xb001d04,
                    seat: 0,
                    position: [-7.5, 8.5, 9.0],
                    quat: [0.0, 0.0, 0.0, 1.0],
                    velocity: [3.0, 0.0, 0.0],
                }),
            }),
            &b_events,
        ).await
    });
    tokio::time::sleep(Duration::from_millis(600)).await;
    b_task.abort();
    tokio::time::sleep(Duration::from_millis(300)).await;
    endpoint.close(0u32.into(), b"done");
    let _ = a_task.await;

    let a_log = a_log.lock().unwrap();
    let b_log = b_log.lock().unwrap();
    let id = |log: &[Event]| log.iter().find_map(|e| if let Event::Connected { id, .. } = e { Some(*id) } else { None });
    let (a_id, b_id) = (id(&a_log).expect("alice connected"), id(&b_log).expect("bob connected"));
    assert_ne!(a_id, b_id);
    assert!(b_log.iter().any(|e| matches!(e, Event::Connected { fingerprint: f, pinned: false, .. } if *f == fingerprint)));
    // Bob joined after Alice: Alice hears "joined", Bob hears about Alice on arrival.
    assert!(a_log.contains(&Event::Joined { id: b_id, name: "bob".into() }));
    assert!(b_log.contains(&Event::Joined { id: a_id, name: "alice".into() }));
    let got = |log: &[Event], from: u16, pos: [f32; 3]| {
        log.iter().filter(|e| matches!(e, Event::Peer { id, state } if *id == from && state.position == pos)).count()
    };
    assert!(a_log.iter().any(|e| matches!(e, Event::Peer { id, state } if *id == b_id && state.vehicle.is_some())), "alice got bob's vehicle state");
    assert!(a_log.iter().any(|e| matches!(e, Event::Peer { id, state } if *id == b_id && state.model == Some(0xfedc_ba98_7654_3210))), "alice got bob's complete asset hash");
    assert!(got(&b_log, a_id, [1.5, 2.5, 3.0]) >= 3, "bob got alice's states");
    assert!(a_log.contains(&Event::Left { id: b_id }), "alice saw bob leave");
}

#[tokio::test]
async fn wrong_pin_is_refused() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = endpoint.local_addr().unwrap();
    tokio::spawn(server::serve(endpoint.clone(), |_| {}));
    let (log, ev) = events();
    let config = Config { server: addr.to_string(), name: "x".into(), fingerprint: Some("00".repeat(32)), password: None, profile_key: None };
    let why = client::session(&config, &|| None, &ev).await;
    assert!(why.starts_with("connect:"), "{why}");
    assert!(!log.lock().unwrap().iter().any(|e| matches!(e, Event::Connected { .. })));
    endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn chat_is_ordered_and_attributed_by_the_relay() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let config = |name: &str| Config {
        server: endpoint.local_addr().unwrap().to_string(),
        name: name.into(),
        fingerprint: Some(identity.fingerprint()),
        password: None, profile_key: None,
    };
    tokio::spawn(server::serve(endpoint.clone(), |_| {}));
    let (a_log, a_events) = events();
    let (b_log, b_events) = events();
    let a = client::spawn(config("Alice"), Box::new(|| Some(LocalState { position: [1.0, 2.0, 3.0], ..Default::default() })), Box::new(a_events)).unwrap();
    let b = client::spawn(config("Bob"), Box::new(|| None), Box::new(b_events)).unwrap();

    let outcome = tokio::time::timeout(Duration::from_secs(3), async {
        let alice = loop {
            let alice_ready = a_log.lock().unwrap().iter().any(|e| matches!(e, Event::Connected { .. }));
            let peer = b_log.lock().unwrap().iter().find_map(|event| match event {
                Event::Joined { id, name } if name == "Alice" => Some(*id),
                _ => None,
            });
            if let Some(id) = peer.filter(|_| alice_ready) { break id; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(a.send_chat("\n").is_err());
        a.send_chat("At the shop").unwrap();
        a.send_chat("I’m by the door").unwrap();
        let expected = vec![
            Event::Chat { id: alice, name: "Alice".into(), text: "At the shop".into() },
            Event::Chat { id: alice, name: "Alice".into(), text: "I’m by the door".into() },
        ];
        loop {
            let chats = |log: &Mutex<Vec<Event>>| log.lock().unwrap().iter()
                .filter(|e| matches!(e, Event::Chat { .. })).cloned().collect::<Vec<_>>();
            let received_movement = b_log.lock().unwrap().iter().any(|e| matches!(e, Event::Peer { id, .. } if *id == alice));
            if chats(&a_log) == expected && chats(&b_log) == expected && received_movement {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;

    tokio::task::spawn_blocking(move || {
        a.stop();
        b.stop();
    }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
    outcome.expect("both peers should receive Alice's messages in order alongside snapshots");
}

#[tokio::test]
async fn secret_discoveries_acknowledge_retries_without_duplicate_peer_notifications() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let config = |name: &str| Config {
        server: endpoint.local_addr().unwrap().to_string(),
        name: name.into(),
        fingerprint: Some(identity.fingerprint()),
        password: None, profile_key: None,
    };
    tokio::spawn(server::serve(endpoint.clone(), |_| {}));
    let (a_log, a_events) = events();
    let (b_log, b_events) = events();
    let a = client::spawn(config("Alice"), Box::new(|| None), Box::new(a_events)).unwrap();
    let b = client::spawn(config("Bob"), Box::new(|| None), Box::new(b_events)).unwrap();

    let outcome = tokio::time::timeout(Duration::from_secs(3), async {
        let alice_id = loop {
            let id = a_log.lock().unwrap().iter().find_map(|e| {
                if let Event::Connected { id, .. } = e { Some(*id) } else { None }
            });
            let bob_joined = b_log.lock().unwrap().iter().any(|e| matches!(e, Event::Joined { name, .. } if name == "Alice"));
            if let Some(id) = id.filter(|_| bob_joined) { break id; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(a.send_secret(0).is_err());
        a.send_secret(0xe36c_bedd).unwrap();
        a.send_secret(0xe36c_bedd).unwrap();
        a.send_chat("zone reports done").unwrap();
        loop {
            let results = |log: &Mutex<Vec<Event>>| {
                let events = log.lock().unwrap();
                let done = events.iter().any(|event| matches!(event, Event::Chat { text, .. } if text == "zone reports done"));
                let count = events.iter().filter(|e| **e == Event::SecretFound { id: alice_id, zone: 0xe36c_bedd }).count();
                (done, count)
            };
            if let ((true, sent), (true, received)) = (results(&a_log), results(&b_log)) {
                return (sent, received);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;

    tokio::task::spawn_blocking(move || {
        a.stop();
        b.stop();
    }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
    assert_eq!(outcome.ok(), Some((2, 1)), "sender should get both acknowledgments, peer should get only one report");
}

#[tokio::test]
async fn relay_probe_requires_and_checks_the_pin() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = endpoint.local_addr().unwrap().to_string();
    let pin = identity.fingerprint();
    tokio::spawn(server::serve(endpoint.clone(), |_| {}));

    let (success, rejected, missing) = tokio::task::spawn_blocking(move || {
        let run = |args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_larp-online-bot"))
                .args([addr.as_str(), "--probe"])
                .args(args)
                .output().unwrap()
        };
        (run(&["--pin", &pin]), run(&["--pin", &"00".repeat(32)]), run(&[]))
    }).await.unwrap();
    endpoint.close(0u32.into(), b"done");

    assert!(success.status.success(), "{}", String::from_utf8_lossy(&success.stderr));
    assert!(String::from_utf8_lossy(&success.stdout).contains("Certificate fingerprint verified"));
    assert_eq!(rejected.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("is not the pinned"));
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--probe requires --pin"));
}

#[tokio::test]
async fn fragmented_join_survives_movement_updates() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let config = Config {
        server: endpoint.local_addr().unwrap().to_string(),
        name: "local".into(),
        fingerprint: Some(identity.fingerprint()),
        password: None, profile_key: None,
    };
    let relay = endpoint.clone();
    let relay_task = tokio::spawn(async move {
        let conn = relay.accept().await.unwrap().await.unwrap();
        let (mut tx, mut rx) = conn.accept_bi().await.unwrap();
        assert!(matches!(read_control(&mut rx).await.unwrap(), Control::Hello { .. }));
        write_control(&mut tx, &Control::Welcome { id: 1 }).await.unwrap();

        let join = Control::Joined { id: 2, name: "remote".into() }.encode();
        tx.write_all(&(join.len() as u16).to_le_bytes()).await.unwrap();
        tx.write_all(&join[..1]).await.unwrap();

        // The client must keep sending movement while a control frame is incomplete.
        for _ in 0..6 {
            conn.read_datagram().await.unwrap();
        }

        tx.write_all(&join[1..]).await.unwrap();
        write_control(&mut tx, &Control::Left { id: 2 }).await.unwrap();
        conn.closed().await;
    });

    let (tx, mut inbox) = tokio::sync::mpsc::unbounded_channel();
    let client_task = tokio::spawn(async move {
        let local = || Some(LocalState { position: [1.0, 2.0, 3.0], ..Default::default() });
        let report = |event| {
            let _ = tx.send(event);
        };
        client::session(&config, &local, &report).await
    });
    let outcome = tokio::time::timeout(Duration::from_secs(3), async {
        let mut joined = false;
        while let Some(event) = inbox.recv().await {
            match event {
                Event::Joined { id: 2, name } => joined = name == "remote",
                Event::Left { id: 2 } => return joined,
                _ => {}
            }
        }
        false
    }).await;

    endpoint.close(0u32.into(), b"done");
    let why = client_task.await.unwrap();
    relay_task.await.unwrap();
    assert_eq!(outcome.ok(), Some(true), "client did not report join and leave in order: {why}");
}

#[tokio::test]
async fn stopping_during_handshake_is_prompt() {
    let relay = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let config = Config { server: relay.local_addr().unwrap().to_string(), name: "local".into(), fingerprint: None, password: None, profile_key: None };
    let stop = AtomicBool::new(false);
    let attempt = client::session_until(&config, &|| None, &|_| {}, &stop);
    tokio::pin!(attempt);

    let mut packet = [0; 2048];
    tokio::select! {
        packet = tokio::time::timeout(Duration::from_secs(2), relay.recv_from(&mut packet)) => {
            packet.expect("expected a handshake packet").unwrap();
        }
        reason = &mut attempt => panic!("join ended before reaching the relay: {reason}"),
    }
    // Keep the socket open without replying so the handshake remains pending.
    stop.store(true, Ordering::Release);
    let reason = tokio::time::timeout(Duration::from_secs(2), &mut attempt)
        .await.expect("stopping should cancel a pending handshake");
    assert_eq!(reason, "left");
}

#[tokio::test]
async fn stopping_before_welcome_is_prompt() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let config = Config {
        server: endpoint.local_addr().unwrap().to_string(),
        name: "local".into(),
        fingerprint: Some(identity.fingerprint()),
        password: None, profile_key: None,
    };
    let (log, report) = events();
    let client = client::spawn(config, Box::new(|| None), Box::new(report)).unwrap();
    let (_conn, _tx, _rx) = tokio::time::timeout(Duration::from_secs(2), async {
        let conn = endpoint.accept().await.unwrap().await.unwrap();
        let (tx, mut rx) = conn.accept_bi().await.unwrap();
        assert!(matches!(read_control(&mut rx).await.unwrap(), Control::Hello { .. }));
        (conn, tx, rx)
    }).await.expect("expected a hello on the control stream");

    let mut stopping = tokio::task::spawn_blocking(move || client.stop());
    let result = tokio::time::timeout(Duration::from_secs(2), &mut stopping).await;
    endpoint.close(0u32.into(), b"done");
    if result.is_err() {
        stopping.await.unwrap();
    }
    result.expect("stopping should cancel a pending welcome").unwrap();
    assert!(log.lock().unwrap().contains(&Event::Disconnected("left".into())));
}

#[test]
fn stopping_a_client_tells_the_others() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let identity = tls::Identity::generate();
    let endpoint = rt.block_on(async {
        quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap()
    });
    let addr = endpoint.local_addr().unwrap();
    rt.spawn(server::serve(endpoint.clone(), |_| {}));
    let config = |name: &str| Config { server: addr.to_string(), name: name.into(), fingerprint: None, password: None, profile_key: None };
    let (a_log, a_events) = events();
    let a = client::spawn(config("a"), Box::new(|| Some(LocalState { position: [1.0, 2.0, 3.0], ..Default::default() })), Box::new(a_events)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let b = client::spawn(config("b"), Box::new(|| None), Box::new(|_| {})).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let started = std::time::Instant::now();
    b.stop();
    assert!(started.elapsed() < Duration::from_secs(2), "stop is prompt");
    std::thread::sleep(Duration::from_millis(300));
    a.stop();
    let a_log = a_log.lock().unwrap();
    let b_id = a_log.iter().find_map(|e| if let Event::Joined { id, .. } = e { Some(*id) } else { None }).expect("b joined");
    assert!(a_log.contains(&Event::Left { id: b_id }), "a saw b leave: {a_log:?}");
}

#[test]
fn world_state_syncs_and_persists_for_joiners() {
    use larp_online_net::proto::WorldState;

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let identity = tls::Identity::generate();
    let endpoint = rt.block_on(async {
        quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap()
    });
    let addr = endpoint.local_addr().unwrap();
    rt.spawn(server::serve(endpoint.clone(), |_| {}));
    let config = |name: &str| Config { server: addr.to_string(), name: name.into(), fingerprint: None, password: None, profile_key: None };

    let (a_log, a_events) = events();
    let a = client::spawn(config("a"), Box::new(|| None), Box::new(a_events)).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    let first = WorldState { hour: 21, minute: 45, weather: 0xb677829f };
    a.send_world(first).unwrap();
    std::thread::sleep(Duration::from_millis(250));

    let (b_log, b_events) = events();
    let b = client::spawn(config("b"), Box::new(|| None), Box::new(b_events)).unwrap();
    std::thread::sleep(Duration::from_millis(250));

    let second = WorldState { hour: 6, minute: 15, weather: 0x614a1f91 };
    b.send_world(second).unwrap();
    std::thread::sleep(Duration::from_millis(250));

    b.stop();
    a.stop();
    assert!(a_log.lock().unwrap().contains(&Event::World(first)));
    assert!(a_log.lock().unwrap().contains(&Event::World(second)));
    let b_log = b_log.lock().unwrap();
    assert!(b_log.contains(&Event::World(first)));
    assert!(b_log.contains(&Event::World(second)));
}

#[test]
fn server_validates_hits_and_sets_damage() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let identity = tls::Identity::generate();
    let endpoint = rt.block_on(async {
        quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap()
    });
    let addr = endpoint.local_addr().unwrap();
    rt.spawn(server::serve(endpoint.clone(), |_| {}));
    let config = |name: &str| Config { server: addr.to_string(), name: name.into(), fingerprint: None, password: None, profile_key: None };

    let (a_log, a_events) = events();
    let (b_log, b_events) = events();
    let in_front = Arc::new(AtomicBool::new(false));
    let a = client::spawn(config("a"), Box::new(|| Some(LocalState {
        weapon: 0x1b06_d571,
        health: 100.0,
        ..Default::default()
    })), Box::new(a_events)).unwrap();
    let b = client::spawn(config("b"), Box::new({
        let in_front = in_front.clone();
        move || Some(LocalState {
            position: [0.0, if in_front.load(Ordering::Relaxed) { 10.0 } else { -10.0 }, 0.0],
            health: 100.0,
            ..Default::default()
        })
    }), Box::new(b_events)).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    let b_id = a_log.lock().unwrap().iter().find_map(|e| match e {
        Event::Joined { id, name } if name == "b" => Some(*id),
        _ => None,
    }).expect("b joined");
    let a_id = b_log.lock().unwrap().iter().find_map(|e| match e {
        Event::Joined { id, name } if name == "a" => Some(*id),
        _ => None,
    }).expect("a joined");

    assert!(a_log.lock().unwrap().iter().any(|event| matches!(event, Event::Peer { id, state } if *id == b_id && state.position[1] == -10.0)));
    a.send_hit(b_id, 0x1b06_d571, 500.0).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(!b_log.lock().unwrap().iter().any(|event| matches!(event, Event::Hit { .. })));
    in_front.store(true, Ordering::Relaxed);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !a_log.lock().unwrap().iter().any(|event| matches!(event, Event::Peer { id, state } if *id == b_id && state.position[1] == 10.0)) {
        assert!(std::time::Instant::now() < deadline, "expected b's updated position");
        std::thread::sleep(Duration::from_millis(10));
    }

    a.send_hit(a_id, 0x1b06_d571, 500.0).unwrap();
    a.send_hit(b_id, 0x05fc_3c11, 500.0).unwrap();
    a.send_hit(b_id, 0x1b06_d571, 500.0).unwrap();
    a.send_hit(b_id, 0x1b06_d571, 500.0).unwrap();
    // Chat on the same ordered stream confirms the server processed all four claims.
    a.send_chat("shots sent").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !b_log.lock().unwrap().iter().any(|event| matches!(event, Event::Chat { text, .. } if text == "shots sent")) {
        assert!(std::time::Instant::now() < deadline, "expected the trailing chat message");
        std::thread::sleep(Duration::from_millis(10));
    }
    b.stop();
    a.stop();
    let hits: Vec<_> = b_log.lock().unwrap().iter().filter(|event| matches!(event, Event::Hit { .. })).cloned().collect();
    assert_eq!(hits, [Event::Hit {
        attacker: a_id,
        target: b_id,
        weapon: 0x1b06_d571,
        amount: 20.0,
    }]);
}

#[test]
fn relay_forwards_opaque_quic_with_pinned_fingerprint_and_status_probe() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let identity = tls::Identity::generate();
    let pin = identity.fingerprint();

    let (pub_addr, server_addr, handle) = rt.block_on(async {
        let pub_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let tun_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let pub_addr = pub_sock.local_addr().unwrap();
        let tun_addr = tun_sock.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = relay::run_relay(
                pub_sock,
                tun_sock,
                b"loopback test shared relay token with enough length",
                |_| {},
            )
            .await;
        });

        let opts = server::ServerOptions {
            name: "Relay Test".into(),
            public: true,
            relay: Some(tun_addr.to_string()),
            max_players: 2,
            pvp: false,
            ..Default::default()
        };
        let (endpoint, status) = server::bind_server_with_status(
            "127.0.0.1:0".parse().unwrap(),
            identity.server_config(),
            opts.initial_status(),
        )
        .unwrap();
        let srv_addr = endpoint.local_addr().unwrap();
        let (relay_handle, _) = relay::connect_relay(
            tun_addr,
            srv_addr,
            opts.initial_status(),
            b"loopback test shared relay token with enough length",
            |_| {},
        )
            .await
            .unwrap();
        let handle = server::new_handle(opts, status, Some(relay_handle));
        tokio::spawn(server::serve_hub(endpoint, handle.clone(), |_| {}));
        (pub_addr, srv_addr, handle)
    });

    // Connect two clients through the relay's public UDP port using invite + pinned cert!
    let invite = browser::InviteCode {
        server: pub_addr.to_string(),
        fingerprint: Some(pin.clone()),
        password: None,
    }
    .encode();
    let cfg = |name: &str| Config {
        server: invite.clone(),
        name: name.into(),
        fingerprint: None,
        password: None, profile_key: None,
    };
    let (a_log, a_events) = events();
    let (b_log, b_events) = events();
    let a = client::spawn(cfg("Alice"), Box::new(|| Some(LocalState { position: [10.0, 0.0, 0.0], ..Default::default() })), Box::new(a_events)).unwrap();
    let b = client::spawn(cfg("Bob"), Box::new(|| None), Box::new(b_events)).unwrap();
    std::thread::sleep(Duration::from_millis(450));

    let relay_status = rt.block_on(browser::probe_status(&pub_addr.to_string(), Duration::from_secs(2))).unwrap();
    let direct_status = rt.block_on(browser::probe_status(&server_addr.to_string(), Duration::from_secs(2))).unwrap();
    assert_eq!(relay_status.name, "Relay Test");
    assert_eq!(relay_status.players, 2);
    assert_eq!(direct_status.players, 2);
    assert_eq!(relay_status.protocol, PROTOCOL);

    // Directory health uses the same pinned connection as the game and works at capacity.
    rt.block_on(directory::query(pub_addr, &pin, 2)).unwrap();
    assert!(rt.block_on(directory::query(pub_addr, &pin, 3)).unwrap_err().contains("capacity"));
    assert!(rt.block_on(directory::query(pub_addr, &tls::Identity::generate().fingerprint(), 2)).is_err());
    assert_eq!(handle.status().players, 2);
    handle.whitelist_add("Alice");
    assert!(rt.block_on(directory::query(pub_addr, &pin, 2)).unwrap_err().contains("declined"));

    a.send_chat("over relay").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    b.stop();
    a.stop();

    assert!(a_log.lock().unwrap().iter().any(|e| matches!(e, Event::Connected { pinned: true, fingerprint, .. } if *fingerprint == pin)));
    assert!(b_log.lock().unwrap().iter().any(|e| matches!(e, Event::Chat { text, .. } if text == "over relay")));
}

#[test]
fn password_whitelist_no_pvp_and_kick_are_enforced() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let identity = tls::Identity::generate();
    let pin = identity.fingerprint();

    let (addr, handle) = rt.block_on(async {
        let mut whitelist = std::collections::HashSet::new();
        whitelist.insert("alice".to_owned());
        whitelist.insert("bob".to_owned());
        let opts = server::ServerOptions {
            name: "Hardened".into(),
            password: Some("vice-secret".into()),
            whitelist,
            pvp: false,
            ..Default::default()
        };
        let (endpoint, status) = server::bind_server_with_status(
            "127.0.0.1:0".parse().unwrap(),
            identity.server_config(),
            opts.initial_status(),
        )
        .unwrap();
        let addr = endpoint.local_addr().unwrap();
        let handle = server::new_handle(opts, status, None);
        tokio::spawn(server::serve_hub(endpoint, handle.clone(), |_| {}));
        (addr, handle)
    });
    assert!(rt.block_on(directory::query(addr, &pin, server::MAX_PLAYERS)).unwrap_err().contains("declined"));

    // Wrong password rejected.
    let (bad_pw_log, bad_pw_ev) = events();
    let why_pw = rt.block_on(client::session(
        &Config { server: addr.to_string(), name: "alice".into(), fingerprint: None, password: Some("wrong".into()), profile_key: None },
        &|| None,
        &bad_pw_ev,
    ));
    assert!(why_pw.contains("incorrect server password"), "{why_pw}");
    assert!(bad_pw_log.lock().unwrap().iter().all(|e| !matches!(e, Event::Connected { .. })));

    // Non-whitelisted name rejected even with right password.
    let (_, wl_ev) = events();
    let why_wl = rt.block_on(client::session(
        &Config { server: addr.to_string(), name: "charlie".into(), fingerprint: None, password: Some("vice-secret".into()), profile_key: None },
        &|| None,
        &wl_ev,
    ));
    assert!(why_wl.contains("whitelist"), "{why_wl}");

    // Valid pair joins, --no-pvp drops hits, and kick disconnects cleanly.
    let (a_log, a_ev) = events();
    let (b_log, b_ev) = events();
    let a = client::spawn(
        Config { server: addr.to_string(), name: "Alice".into(), fingerprint: None, password: Some("vice-secret".into()), profile_key: None },
        Box::new(|| Some(LocalState { weapon: 0x1b06_d571, health: 100.0, ..Default::default() })),
        Box::new(a_ev),
    ).unwrap();
    let b = client::spawn(
        Config { server: addr.to_string(), name: "Bob".into(), fingerprint: None, password: Some("vice-secret".into()), profile_key: None },
        Box::new(|| Some(LocalState { position: [0.0, 10.0, 0.0], health: 100.0, ..Default::default() })),
        Box::new(b_ev),
    ).unwrap();
    std::thread::sleep(Duration::from_millis(350));

    let b_id = a_log.lock().unwrap().iter().find_map(|e| match e {
        Event::Joined { id, name } if name == "Bob" => Some(*id),
        _ => None,
    }).expect("bob joined");
    a.send_hit(b_id, 0x1b06_d571, 25.0).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!b_log.lock().unwrap().iter().any(|e| matches!(e, Event::Hit { .. })));

    assert_eq!(handle.kick("Bob"), 1);
    std::thread::sleep(Duration::from_millis(250));
    assert!(b_log.lock().unwrap().iter().any(|e| matches!(e, Event::Disconnected(_))));
    b.stop();
    a.stop();
}
