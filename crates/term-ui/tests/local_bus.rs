#![cfg(unix)]

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use term_ui::bus::{BusBridge, BusConfig, BusEvent, LockInfo};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_socket(name: &str) -> (PathBuf, PathBuf) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("term-ui-local-bus-{name}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let socket = dir.join("bus.sock");
    (dir, socket)
}

fn lock_json(lock: &LockInfo) -> Value {
    json!({
        "state": lock.state,
        "epoch": lock.epoch,
        "holder": lock.holder,
        "reason": lock.reason,
    })
}

fn wait_event<F>(rx: &Receiver<BusEvent>, what: &str, matches: F) -> BusEvent
where
    F: Fn(&BusEvent) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for {what}");
        match rx.recv_timeout(remaining) {
            Ok(event) if matches(&event) => return event,
            Ok(_) => {}
            Err(error) => panic!("timed out waiting for {what}: {error}"),
        }
    }
}

fn wait_request(rx: &Receiver<Value>, what: &str) -> Value {
    rx.recv_timeout(Duration::from_secs(8)).unwrap_or_else(|error| panic!("timed out waiting for {what}: {error}"))
}

struct BrokerState {
    locks: HashMap<String, LockInfo>,
}

struct Broker {
    request_rx: Receiver<Value>,
    out_tx: Sender<Value>,
    server: JoinHandle<()>,
}

impl Broker {
    fn start(socket: &Path) -> Broker {
        let listener = UnixListener::bind(socket).expect("bind mock bus listener");
        let (request_tx, request_rx) = mpsc::channel::<Value>();
        let (out_tx, out_rx) = mpsc::channel::<Value>();
        let response_tx = out_tx.clone();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept bus client");
            let write_stream = stream.try_clone().expect("clone bus stream");
            let writer = thread::spawn(move || writer_main(write_stream, out_rx));
            let mut state = BrokerState {
                locks: HashMap::from([
                    (
                        "sess_a".to_string(),
                        LockInfo {
                            state: "ASSISTANT_DRIVEN".into(),
                            epoch: 1,
                            holder: String::new(),
                            reason: String::new(),
                        },
                    ),
                    (
                        "sess_b".to_string(),
                        LockInfo {
                            state: "WAITING_HUMAN".into(),
                            epoch: 2,
                            holder: String::new(),
                            reason: "approval".into(),
                        },
                    ),
                ]),
            };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let request: Value = serde_json::from_str(trimmed).expect("request JSON");
                        let _ = request_tx.send(request.clone());
                        if let Some(response) = handle_request(&request, &mut state) {
                            let _ = response_tx.send(response);
                        }
                    }
                    Err(_) => break,
                }
            }
            drop(response_tx);
            let _ = writer.join();
        });
        Broker { request_rx, out_tx, server }
    }

    fn push_event(&self, value: Value) {
        self.out_tx.send(value).expect("send broker event");
    }

    fn shutdown(self) {
        let Broker { out_tx, server, .. } = self;
        drop(out_tx);
        server.join().expect("mock broker thread");
    }
}

fn writer_main(mut stream: UnixStream, rx: Receiver<Value>) {
    for value in rx {
        let mut line = serde_json::to_string(&value).expect("encode broker message");
        line.push('\n');
        if stream.write_all(line.as_bytes()).is_err() {
            break;
        }
        let _ = stream.flush();
    }
}

fn handle_request(request: &Value, state: &mut BrokerState) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "bus.register" | "bus.subscribe" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {},
        })),
        "bus.call" => {
            let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
            let target = params.get("method").and_then(Value::as_str).unwrap_or("");
            let call_params = params.get("params").cloned().unwrap_or_else(|| json!({}));
            match target {
                "session.list" => {
                    let sessions: Vec<Value> = state
                        .locks
                        .iter()
                        .map(|(session_id, lock)| {
                            json!({
                                "session_id": session_id,
                                "lock": lock_json(lock),
                            })
                        })
                        .collect();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "sessions": sessions },
                    }))
                }
                "session.takeover" => {
                    let session_id = call_params.get("session_id").and_then(Value::as_str).unwrap_or("");
                    if session_id == "sess_conflict" {
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": 409,
                                "name": "locked",
                                "message": "session is held by human:alice",
                            },
                        }))
                    } else {
                        let lock = LockInfo {
                            state: "HUMAN_LOCKED".into(),
                            epoch: state.locks.get(session_id).map(|lock| lock.epoch + 1).unwrap_or(1),
                            holder: "human:me".into(),
                            reason: String::new(),
                        };
                        state.locks.insert(session_id.to_string(), lock.clone());
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "lock": lock_json(&lock) },
                        }))
                    }
                }
                "session.release" => {
                    let session_id = call_params.get("session_id").and_then(Value::as_str).unwrap_or("");
                    let lock = LockInfo {
                        state: "ASSISTANT_DRIVEN".into(),
                        epoch: state.locks.get(session_id).map(|lock| lock.epoch + 1).unwrap_or(1),
                        holder: String::new(),
                        reason: String::new(),
                    };
                    state.locks.insert(session_id.to_string(), lock.clone());
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "lock": lock_json(&lock) },
                    }))
                }
                other => panic!("unexpected bus.call target {other}"),
            }
        }
        other => panic!("unexpected bus method {other}"),
    }
}

#[test]
fn local_bus_full_protocol() {
    let (dir, socket) = temp_socket("full");
    let broker = Broker::start(&socket);
    let (tx, rx) = mpsc::channel();
    let bridge = BusBridge::start(BusConfig::new(socket), tx).expect("start bus bridge");

    wait_event(&rx, "connected", |event| matches!(event, BusEvent::Connected(true)));
    let initial = wait_event(&rx, "initial locks", |event| matches!(event, BusEvent::Locks(_)));
    match initial {
        BusEvent::Locks(locks) => {
            assert_eq!(locks["sess_a"].state, "ASSISTANT_DRIVEN");
            assert_eq!(locks["sess_a"].epoch, 1);
            assert_eq!(locks["sess_b"].state, "WAITING_HUMAN");
            assert_eq!(locks["sess_b"].epoch, 2);
            assert_eq!(locks["sess_b"].reason, "approval");
        }
        other => panic!("unexpected initial event: {other:?}"),
    }

    let register = wait_request(&broker.request_rx, "bus.register");
    assert_eq!(register["jsonrpc"].as_str(), Some("2.0"));
    assert_eq!(register["id"].as_u64(), Some(1));
    assert_eq!(register["method"].as_str(), Some("bus.register"));
    assert_eq!(register["params"]["service"].as_str(), Some("term.tui"));
    assert_eq!(register["params"]["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(register["params"]["methods"], json!([]));
    assert_eq!(register["params"]["meta"]["pid"].as_u64(), Some(u64::from(std::process::id())));

    let subscribe = wait_request(&broker.request_rx, "bus.subscribe");
    assert_eq!(subscribe["jsonrpc"].as_str(), Some("2.0"));
    assert_eq!(subscribe["id"].as_u64(), Some(2));
    assert_eq!(subscribe["method"].as_str(), Some("bus.subscribe"));
    assert_eq!(subscribe["params"]["topics"], json!(["session.lock.*", "service.*"]));

    let list = wait_request(&broker.request_rx, "initial session.list");
    assert_eq!(list["jsonrpc"].as_str(), Some("2.0"));
    assert_eq!(list["id"].as_u64(), Some(3));
    assert_eq!(list["method"].as_str(), Some("bus.call"));
    assert_eq!(list["params"]["to"].as_str(), Some("runner"));
    assert_eq!(list["params"]["method"].as_str(), Some("session.list"));
    assert_eq!(list["params"]["params"], json!({}));

    bridge.takeover("sess_a".into(), false);
    let takeover = wait_request(&broker.request_rx, "session.takeover");
    assert_eq!(takeover["method"].as_str(), Some("bus.call"));
    assert_eq!(takeover["params"]["to"].as_str(), Some("runner"));
    assert_eq!(takeover["params"]["method"].as_str(), Some("session.takeover"));
    assert_eq!(takeover["params"]["params"], json!({"session_id": "sess_a", "force": false}));
    let updated = wait_event(
        &rx,
        "takeover lock",
        |event| matches!(event, BusEvent::LockUpdated { session_id, .. } if session_id == "sess_a"),
    );
    match updated {
        BusEvent::LockUpdated { session_id, lock } => {
            assert_eq!(session_id, "sess_a");
            assert_eq!(lock.state, "HUMAN_LOCKED");
            assert_eq!(lock.epoch, 2);
            assert_eq!(lock.holder, "human:me");
        }
        other => panic!("unexpected takeover event: {other:?}"),
    }
    let identity = wait_event(&rx, "identity", |event| matches!(event, BusEvent::Identity(_)));
    assert_eq!(identity, BusEvent::Identity("human:me".into()));

    bridge.takeover("sess_conflict".into(), false);
    let conflict = wait_request(&broker.request_rx, "conflict takeover");
    assert_eq!(conflict["params"]["method"].as_str(), Some("session.takeover"));
    assert_eq!(conflict["params"]["params"], json!({"session_id": "sess_conflict", "force": false}));
    let notice = wait_event(&rx, "409 notice", |event| matches!(event, BusEvent::Notice(_)));
    assert_eq!(notice, BusEvent::Notice("Locked by human:alice — press prefix+T to force takeover".into()));
    let refresh = wait_request(&broker.request_rx, "refresh after 409");
    assert_eq!(refresh["method"].as_str(), Some("bus.call"));
    assert_eq!(refresh["params"]["method"].as_str(), Some("session.list"));
    wait_event(&rx, "locks after 409 refresh", |event| matches!(event, BusEvent::Locks(_)));

    bridge.release("sess_a".into());
    let release = wait_request(&broker.request_rx, "session.release");
    assert_eq!(release["method"].as_str(), Some("bus.call"));
    assert_eq!(release["params"]["to"].as_str(), Some("runner"));
    assert_eq!(release["params"]["method"].as_str(), Some("session.release"));
    assert_eq!(release["params"]["params"], json!({"session_id": "sess_a"}));
    let released = wait_event(
        &rx,
        "release lock",
        |event| matches!(event, BusEvent::LockUpdated { session_id, .. } if session_id == "sess_a"),
    );
    match released {
        BusEvent::LockUpdated { session_id, lock } => {
            assert_eq!(session_id, "sess_a");
            assert_eq!(lock.state, "ASSISTANT_DRIVEN");
            assert_eq!(lock.epoch, 3);
            assert_eq!(lock.holder, "");
        }
        other => panic!("unexpected release event: {other:?}"),
    }

    broker.push_event(json!({
        "jsonrpc": "2.0",
        "method": "bus.event",
        "params": {
            "topic": "session.lock.changed",
            "from": "runner",
            "data": {
                "session_id": "sess_b",
                "lock": {
                    "state": "HUMAN_LOCKED",
                    "epoch": 5,
                    "holder": "human:other",
                    "reason": "approval",
                },
            },
        },
    }));
    let changed = wait_event(
        &rx,
        "lock changed event",
        |event| matches!(event, BusEvent::LockUpdated { session_id, .. } if session_id == "sess_b"),
    );
    match changed {
        BusEvent::LockUpdated { session_id, lock } => {
            assert_eq!(session_id, "sess_b");
            assert_eq!(lock.state, "HUMAN_LOCKED");
            assert_eq!(lock.epoch, 5);
            assert_eq!(lock.holder, "human:other");
            assert_eq!(lock.reason, "approval");
        }
        other => panic!("unexpected lock changed event: {other:?}"),
    }

    broker.push_event(json!({
        "jsonrpc": "2.0",
        "method": "bus.event",
        "params": {
            "topic": "session.lock.snapshot",
            "from": "runner",
            "data": {
                "sessions": [
                    {
                        "session_id": "sess_a",
                        "lock": {"state": "ASSISTANT_DRIVEN", "epoch": 4, "holder": "", "reason": ""},
                    },
                    {
                        "session_id": "sess_b",
                        "lock": {"state": "HUMAN_LOCKED", "epoch": 5, "holder": "human:other", "reason": "approval"},
                    },
                ],
            },
        },
    }));
    let snapshot = wait_event(&rx, "snapshot event", |event| matches!(event, BusEvent::Locks(_)));
    match snapshot {
        BusEvent::Locks(locks) => {
            assert_eq!(locks["sess_a"].state, "ASSISTANT_DRIVEN");
            assert_eq!(locks["sess_b"].state, "HUMAN_LOCKED");
            assert_eq!(locks["sess_b"].holder, "human:other");
        }
        other => panic!("unexpected snapshot event: {other:?}"),
    }

    broker.push_event(json!({
        "jsonrpc": "2.0",
        "method": "bus.event",
        "params": {
            "topic": "service.online",
            "from": "runner",
            "data": {"service": "runner"},
        },
    }));
    let online_refresh = wait_request(&broker.request_rx, "refresh after service.online");
    assert_eq!(online_refresh["method"].as_str(), Some("bus.call"));
    assert_eq!(online_refresh["params"]["method"].as_str(), Some("session.list"));
    wait_event(&rx, "locks after service.online", |event| matches!(event, BusEvent::Locks(_)));

    let started = Instant::now();
    drop(bridge);
    assert!(started.elapsed() < Duration::from_secs(2), "drop took {:?}", started.elapsed());
    broker.shutdown();
    let _ = std::fs::remove_dir_all(dir);
}

fn read_requests(stream: &UnixStream, count: usize) -> Vec<Value> {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream for reading"));
    let mut requests = Vec::new();
    let mut line = String::new();
    while requests.len() < count {
        line.clear();
        let read = reader.read_line(&mut line).expect("read request");
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        requests.push(serde_json::from_str(trimmed).expect("request JSON"));
    }
    requests
}

#[test]
fn local_bus_reconnects_after_unavailable_and_disconnect() {
    let (dir, socket) = temp_socket("reconnect");
    let (tx, rx) = mpsc::channel();
    let bridge = BusBridge::start(BusConfig::new(socket.clone()), tx).expect("start bus bridge");

    thread::sleep(Duration::from_millis(100));
    let listener = UnixListener::bind(&socket).expect("bind listener");

    let server = thread::spawn(move || {
        let (first, _) = listener.accept().expect("accept first connection");
        let requests = read_requests(&first, 3);
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0]["method"].as_str(), Some("bus.register"));
        assert_eq!(requests[1]["method"].as_str(), Some("bus.subscribe"));
        assert_eq!(requests[2]["params"]["method"].as_str(), Some("session.list"));
        drop(first);

        let (second, _) = listener.accept().expect("accept second connection");
        let mut reader = BufReader::new(second.try_clone().expect("clone second stream"));
        let mut writer = second;
        let mut seen_list = false;
        let mut line = String::new();
        let mut count = 0;
        while count < 3 {
            line.clear();
            let read = reader.read_line(&mut line).expect("read reconnect request");
            if read == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let request: Value = serde_json::from_str(trimmed).expect("reconnect request JSON");
            count += 1;
            if request["method"].as_str() == Some("bus.call")
                && request["params"]["method"].as_str() == Some("session.list")
            {
                seen_list = true;
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "result": {
                        "sessions": [
                            {
                                "session_id": "sess_a",
                                "lock": {"state": "ASSISTANT_DRIVEN", "epoch": 1, "holder": "", "reason": ""},
                            },
                        ],
                    },
                });
                let mut text = serde_json::to_string(&response).expect("encode response");
                text.push('\n');
                writer.write_all(text.as_bytes()).expect("write response");
                writer.flush().expect("flush response");
            }
        }
        assert!(seen_list, "second connection sends session.list");
    });

    wait_event(&rx, "first connected", |event| matches!(event, BusEvent::Connected(true)));
    wait_event(&rx, "disconnected", |event| matches!(event, BusEvent::Connected(false)));
    wait_event(&rx, "reconnected", |event| matches!(event, BusEvent::Connected(true)));
    let locks = wait_event(&rx, "locks after reconnect", |event| matches!(event, BusEvent::Locks(_)));
    match locks {
        BusEvent::Locks(locks) => {
            assert_eq!(locks["sess_a"].state, "ASSISTANT_DRIVEN");
            assert_eq!(locks["sess_a"].epoch, 1);
        }
        other => panic!("unexpected reconnect event: {other:?}"),
    }

    let started = Instant::now();
    drop(bridge);
    assert!(started.elapsed() < Duration::from_secs(2), "drop took {:?}", started.elapsed());
    server.join().expect("mock reconnect broker");
    let _ = std::fs::remove_dir_all(dir);
}
