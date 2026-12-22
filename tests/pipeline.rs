use rust_live_desktop::collector::{CollectorHandle, Config, StartMode};
use rust_live_desktop::events::{Counts, EventKind, Provenance, RunState, Update};
use rust_live_desktop::hub;
use std::path::PathBuf;
use tokio::sync::{broadcast, watch};

fn standard_room() -> String {
    ["room", "fixed"].join("-")
}

fn scratch(tag: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("rust-live-test-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[tokio::test]
async fn mock_inject_counts_and_clean_stop() {
    let (events, mut prices) = broadcast::channel(128);
    let mut handle = CollectorHandle::create(StartMode::Mock { interval_ms: 60_000 }, events).await.unwrap();
    let mut ui = handle.updates();
    let stats = handle.counts();
    assert_eq!(stats.comment, 1);
    assert_eq!(stats.gift, 1);
    assert!(handle.mock());
    assert!(handle.inject_mock_samples());
    let mut kinds = Vec::new();
    while kinds.len() < 5 {
        let line = tokio::time::timeout(std::time::Duration::from_secs(2), prices.recv()).await.unwrap().unwrap();
        kinds.push(line["type"].as_str().unwrap().to_string());
        assert_eq!(line["provenance"], "mock");
        assert!(line.get("kind").is_none(), "wire uses flattened event fields");
        assert!(line["seq"].as_u64().unwrap() > 0);
    }
    for row in &["comment", "gift", "like", "join", "follow"] { assert!(kinds.iter().any(|k| k == row)); }
    let mut caught = 0;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(2), ui.recv()).await.unwrap() {
            Ok(Update::Event(event)) if event.seq >= 6 => {
                assert_eq!(event.provenance, Provenance::Mock);
                assert!(event.source_seq >= 1_000_000, "inject replaces fixture source sequence");
                caught += 1;
                if caught == 5 { break; }
            }
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {},
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    assert!(caught > 0, "injected sample is presented to the UI");
    let done = handle.counts();
    handle.stop_request();
    handle.finished().await;
    assert_eq!(done.comment, 2, "seed events and injected events all contribute a final count");
    assert_eq!(done.gift, 2);
    assert_eq!(done.like, 2);
    assert_eq!(done.join, 2);
    assert_eq!(done.follow, 2);
    assert_eq!(done.allocated_like, 0);
    // WebSocket and UI receive one independent copy of each event, not duplicate counting.
    assert!(caught <= 5);
}

#[tokio::test]
async fn hub_port_fallback_health_and_set_room() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let (_sink, receiver) = broadcast::channel(16);
    let (room_tx, _room_rx) = watch::channel("origin".to_string());
    let (stop, stop_rx) = watch::channel(false);
    let hub = hub::start(port, receiver, room_tx.clone(), stop_rx).await.unwrap();
    assert_eq!(hub.port, port + 1);
    let mut headers = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://127.0.0.1:{}/", hub.port)).unwrap();
    headers.headers_mut().insert("Origin", "http://localhost:5200".parse().unwrap());
    let mut ws = connect_async(headers).await.unwrap().0;
    let hello = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await.unwrap().unwrap().unwrap().into_text().unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&hello).unwrap()["room"], "origin");
    let message = tokio_tungstenite::tungstenite::Message::Text(r#"{"type":"set-room","room":"new-room"}"#.into());
    tokio::time::timeout(std::time::Duration::from_secs(2), ws.send(message)).await.unwrap().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async { loop { if room_tx.borrow().as_str() == "new-room" { break; } else { tokio::time::sleep(std::time::Duration::from_millis(10)).await; } } }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let next = ws.next().await.unwrap().unwrap().into_text().unwrap();
            if serde_json::from_str::<serde_json::Value>(&next).unwrap()["room"] == "new-room" { break; }
        }
    }).await.unwrap();
    let endpoint = format!("http://127.0.0.1:{}/health", hub.port);
    let response = tokio::task::spawn_blocking(move || reqwest::blocking::Client::builder().no_proxy().build().unwrap().get(endpoint).send().unwrap().json::<serde_json::Value>().unwrap()).await.unwrap();
    assert_eq!(response["room"], "new-room");
    let _ = stop.send(true);
    ws.close(None).await.ok();
    drop(occupied);
}

#[tokio::test]
async fn real_guard_does_not_launch_or_claim_platform_data() {
    let d = scratch("guard");
    let mut config = Config::desktop(standard_room(), &d);
    config.launch_chrome = false;
    config.cdp_ports = vec![1];
    config.fixture_cdp_url = None;
    let (events, mut ws) = broadcast::channel(16);
    let mut handle = CollectorHandle::create(StartMode::Real(config), events).await.unwrap();
    let mut ui = handle.updates();
    let mut saw_error = false;
    let mut ui_closed = false;
    for _ in 0..64 {
        let next = tokio::time::timeout(std::time::Duration::from_secs(2), ui.recv()).await.unwrap();
        match next {
            Ok(Update::Log { error: true, .. }) => saw_error = true,
            Ok(Update::State { state: RunState::Stopped, .. }) if saw_error => continue,
            Ok(Update::Closed) => { assert!(saw_error, "closed only after a real diagnostic"); ui_closed = true; break; }
            Ok(_) => {},
            Err(broadcast::error::RecvError::Closed) => { assert!(saw_error, "closed bus retains the diagnostic it sent"); ui_closed = true; break; }
            Err(broadcast::error::RecvError::Lagged(_)) => {},
        }
    }
    assert!(ui_closed);
    assert!(saw_error, "missing debugger is reported rather than replaced with mock data");
    assert_eq!(handle.counts().like, 0);
    assert!(ws.try_recv().is_err());
    assert!(!handle.inject_mock_samples());
    let finished = handle.finished();
    tokio::time::timeout(std::time::Duration::from_secs(2), finished).await.unwrap();
    let _ = std::fs::remove_dir(d);
}

#[test]
fn protocol_gift_and_counts_stay_distinct() {
    let e = rust_live_desktop::protocol::decode_live_frame(&[]);
    assert!(e.is_empty());
    let mut c = Counts::default();
    c.add(&EventKind::Like { count: 4 }, Provenance::AllocatedLike);
    c.add(&EventKind::Like { count: 4 }, Provenance::ProtocolObserved);
    assert_eq!(c.like, 1);
    assert_eq!(c.allocated_like, 1);
}

#[tokio::test]
async fn synthetic_cdp_fixture_drives_real_rust_pipeline() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let dir = scratch("fixture");
    let mut child = Command::new("python")
        .args(["-u", concat!(env!("CARGO_MANIFEST_DIR"), "/tools/cdp_fixture.py")])
        .stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut first = String::new();
    BufReader::new(stdout).read_line(&mut first).unwrap();
    let info: serde_json::Value = serde_json::from_str(&first).unwrap();
    let endpoint = info["fixture_cdp_url"].as_str().unwrap().to_string();
    let (events, _wire) = broadcast::channel(128);
    let mut handle = tokio::time::timeout(std::time::Duration::from_secs(10), CollectorHandle::create_with_cdp_fixture_and_events(standard_room(), endpoint, &dir, events)).await.unwrap().unwrap();
    let mut ui = handle.updates();
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    let mut saw_dom = false;
    let mut saw_protocol = false;
    let mut saw_allocated = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline && !(saw_dom && saw_protocol && saw_allocated) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let update = match tokio::time::timeout(remaining, ui.recv()).await {
            Ok(Ok(update)) => update,
            Ok(Err(error)) => panic!("update bus closed: {error}"),
            Err(_) => break,
        };
        if let Update::Event(event) = update {
            match event.provenance {
                Provenance::DomInferred => { assert_eq!(event.room, standard_room()); saw_dom = true; }
                Provenance::ProtocolObserved => { assert_eq!(event.room, standard_room()); saw_protocol = true; }
                Provenance::Mock => panic!("fixture emitted mock provenance"),
                Provenance::AllocatedLike => { assert_eq!(event.room, standard_room()); saw_allocated = true; }
            }
        }
    }
    assert!(saw_dom, "baseline snapshot skipped; new DOM event observed");
    assert!(saw_protocol, "binary frame with attach notification parsed by Rust");
    assert!(saw_allocated, "DOM like delta allocated as non-real-name provenance");
    let counts = handle.counts();
    assert!(counts.protocol_frames >= 1);
    assert!(counts.envelopes >= 1);
    assert_eq!(counts.like, 1);
    assert!(counts.allocated_like >= 1);
    // DOM fixture line "丙送出了 嘉年华 x2" + protocol gift (two combo ticks with count 3 collapse; the 5 tick is counted).
    assert_eq!(counts.gift, 3, "DOM gift once + protocol combo ticks 3 and 5");
    // 两条 DOM 弹幕（"甲：新消息"、"乙：叠加点赞"）+ 一条协议弹幕（"协议弹幕测试"）。
    assert_eq!(counts.comment, 3, "two DOM comments + one protocol chat comment");
    assert_eq!(counts.protocol_frames, 5, "like + 3 gift frames + chat frame");
    handle.stop_request();
    tokio::time::timeout(std::time::Duration::from_secs(2), handle.finished()).await.unwrap();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(dir);
}
