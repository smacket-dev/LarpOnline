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
async fn two_clients_see_each_other() {
    let identity = tls::Identity::generate();
    let fingerprint = identity.fingerprint();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = endpoint.local_addr().unwrap();
    tokio::spawn(server::serve(endpoint.clone(), |_| {}));

    let config = |name: &str, pin: Option<String>| Config { server: addr.to_string(), name: name.into(), fingerprint: pin, password: None };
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
                model: Some(0x9876),
                weapon: larp_online_net::proto::UNARMED_HASH,
                health: 120.0,
                combat_flags: 0,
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
    let config = Config { server: addr.to_string(), name: "x".into(), fingerprint: Some("00".repeat(32)), password: None };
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
        password: None,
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
async fn secret_discoveries_are_relayed_with_sender_id() {
    let identity = tls::Identity::generate();
    let endpoint = quinn::Endpoint::server(identity.server_config(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let config = |name: &str| Config {
        server: endpoint.local_addr().unwrap().to_string(),
        name: name.into(),
        fingerprint: Some(identity.fingerprint()),
        password: None,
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
        loop {
            let received = |log: &Mutex<Vec<Event>>| log.lock().unwrap().iter()
                .any(|e| *e == Event::SecretFound { id: alice_id, zone: 0xe36c_bedd });
            if received(&a_log) && received(&b_log) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;

    tokio::task::spawn_blocking(move || {
        a.stop();
        b.stop();
    }).await.unwrap();
    endpoint.close(0u32.into(), b"done");
    assert_eq!(outcome.ok(), Some(true), "secret event did not reach both clients");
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
        password: None,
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
    let config = Config { server: relay.local_addr().unwrap().to_string(), name: "local".into(), fingerprint: None, password: None };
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
        password: None,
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
    let config = |name: &str| Config { server: addr.to_string(), name: name.into(), fingerprint: None, password: None };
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
    let config = |name: &str| Config { server: addr.to_string(), name: name.into(), fingerprint: None, password: None };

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
    let config = |name: &str| Config { server: addr.to_string(), name: name.into(), fingerprint: None, password: None };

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
        password: None,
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
        &Config { server: addr.to_string(), name: "alice".into(), fingerprint: None, password: Some("wrong".into()) },
        &|| None,
        &bad_pw_ev,
    ));
    assert!(why_pw.contains("incorrect server password"), "{why_pw}");
    assert!(bad_pw_log.lock().unwrap().iter().all(|e| !matches!(e, Event::Connected { .. })));

    // Non-whitelisted name rejected even with right password.
    let (_, wl_ev) = events();
    let why_wl = rt.block_on(client::session(
        &Config { server: addr.to_string(), name: "charlie".into(), fingerprint: None, password: Some("vice-secret".into()) },
        &|| None,
        &wl_ev,
    ));
    assert!(why_wl.contains("whitelist"), "{why_wl}");

    // Valid pair joins, --no-pvp drops hits, and kick disconnects cleanly.
    let (a_log, a_ev) = events();
    let (b_log, b_ev) = events();
    let a = client::spawn(
        Config { server: addr.to_string(), name: "Alice".into(), fingerprint: None, password: Some("vice-secret".into()) },
        Box::new(|| Some(LocalState { weapon: 0x1b06_d571, health: 100.0, ..Default::default() })),
        Box::new(a_ev),
    ).unwrap();
    let b = client::spawn(
        Config { server: addr.to_string(), name: "Bob".into(), fingerprint: None, password: Some("vice-secret".into()) },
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
