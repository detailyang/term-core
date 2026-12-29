use futures_util::{SinkExt, StreamExt};
use http::header;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use term_ui::jarvis::{JarvisBridge, JarvisConfig, JarvisEvent, LockInfo};
use tokio_websockets::{Message, ServerBuilder};

fn lock_json(lock: &LockInfo) -> Value {
    json!({
        "state": lock.state.clone(),
        "epoch": lock.epoch,
        "holder": lock.holder.clone(),
        "reason": lock.reason.clone(),
    })
}

fn wait_event<F>(rx: &Receiver<JarvisEvent>, what: &str, matches: F) -> JarvisEvent
where
    F: Fn(&JarvisEvent) -> bool,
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

#[test]
fn jarvis_bridge_takeover_release_refresh_and_identity() {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock Jarvis listener");
    let addr = std_listener.local_addr().expect("listener address");
    std_listener.set_nonblocking(true).expect("nonblocking listener");
    let token = "test-token";
    let (auth_tx, auth_rx) = mpsc::channel::<bool>();
    let (request_tx, request_rx) = mpsc::channel::<Value>();
    let (control_tx, mut control_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    let server = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("server runtime");
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).expect("tokio listener");
            let (tcp, _) = listener.accept().await.expect("accept client");
            let (request, ws) = ServerBuilder::new().accept(tcp).await.expect("websocket upgrade");
            let path_ok = request.uri().path() == "/v1/client";
            let expected = format!("Bearer {token}");
            let auth_ok = request.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok())
                == Some(expected.as_str());
            let _ = auth_tx.send(path_ok && auth_ok);
            if !(path_ok && auth_ok) {
                return;
            }

            let (mut sink, mut source) = ws.split();
            let mut sess_a = LockInfo { state: "ASSISTANT_DRIVEN".into(), epoch: 1, ..Default::default() };
            let mut sess_b =
                LockInfo { state: "WAITING_HUMAN".into(), epoch: 2, reason: "approval".into(), ..Default::default() };

            loop {
                tokio::select! {
                    message = source.next() => {
                        let Some(Ok(message)) = message else { break; };
                        let Some(text) = message.as_text() else { continue; };
                        let request: Value = serde_json::from_str(text).expect("request JSON");
                        let _ = request_tx.send(request.clone());
                        assert_eq!(request["version"].as_u64(), Some(1));
                        assert_eq!(request["kind"].as_str(), Some("request"));
                        let id = request["id"].as_str().expect("request id").to_string();
                        let method = request["method"].as_str().expect("request method");
                        let response = match method {
                            "session.list" => json!({
                                "version": 1,
                                "id": id,
                                "kind": "response",
                                "method": "session.list",
                                "payload": {
                                    "sessions": [
                                        {"id": "sess_a", "lock": lock_json(&sess_a)},
                                        {"id": "sess_b", "lock": lock_json(&sess_b)},
                                    ]
                                }
                            }),
                            "events.subscribe" => {
                                assert_eq!(request["payload"]["after_seq"].as_i64(), Some(-1));
                                json!({
                                    "version": 1,
                                    "id": id,
                                    "kind": "response",
                                    "method": "events.subscribe",
                                    "payload": {}
                                })
                            }
                            "session.takeover" => {
                                assert_eq!(request["target"]["session_id"].as_str(), Some("sess_a"));
                                assert_eq!(request["payload"]["force"].as_bool(), Some(false));
                                sess_a = LockInfo {
                                    state: "HUMAN_LOCKED".into(),
                                    epoch: 3,
                                    holder: "human:me".into(),
                                    reason: String::new(),
                                };
                                json!({
                                    "version": 1,
                                    "id": id,
                                    "kind": "response",
                                    "method": "session.takeover",
                                    "payload": {"lock": lock_json(&sess_a)}
                                })
                            }
                            "session.release" => {
                                assert_eq!(request["target"]["session_id"].as_str(), Some("sess_a"));
                                assert_eq!(request["payload"], json!({}));
                                sess_a = LockInfo {
                                    state: "ASSISTANT_DRIVEN".into(),
                                    epoch: 4,
                                    holder: String::new(),
                                    reason: String::new(),
                                };
                                json!({
                                    "version": 1,
                                    "id": id,
                                    "kind": "response",
                                    "method": "session.release",
                                    "payload": {"lock": lock_json(&sess_a), "snapshot": {}}
                                })
                            }
                            other => panic!("unexpected Jarvis method {other}"),
                        };
                        sink.send(Message::text(serde_json::to_string(&response).unwrap()))
                            .await
                            .expect("send response");
                    }
                    control = control_rx.recv() => {
                        if control.is_none() {
                            break;
                        }
                        sess_b = LockInfo {
                            state: "HUMAN_LOCKED".into(),
                            epoch: 5,
                            holder: "human:other".into(),
                            reason: "approval".into(),
                        };
                        let event = json!({
                            "version": 1,
                            "kind": "event",
                            "method": "ledger.event",
                            "payload": {
                                "seq": 9,
                                "at": 1_700_000_000,
                                "actor": "human:other",
                                "method": "session.takeover",
                                "worker_id": "worker-1",
                                "session_id": "sess_b",
                                "detail": {}
                            }
                        });
                        sink.send(Message::text(serde_json::to_string(&event).unwrap()))
                            .await
                            .expect("send event");
                    }
                }
            }
        });
    });

    let (tx, rx) = mpsc::channel();
    let bridge = JarvisBridge::start(
        JarvisConfig { server: format!("ws://{addr}"), token: token.into(), allow_insecure: false, ca_cert: None },
        tx,
    )
    .expect("start Jarvis bridge");

    assert!(auth_rx.recv_timeout(Duration::from_secs(8)).expect("auth check"), "expected Bearer token on /v1/client");

    let list_request = wait_request(&request_rx, "initial session.list");
    assert_eq!(list_request["method"].as_str(), Some("session.list"));
    let subscribe_request = wait_request(&request_rx, "events.subscribe");
    assert_eq!(subscribe_request["method"].as_str(), Some("events.subscribe"));

    let initial = wait_event(&rx, "initial locks", |event| matches!(event, JarvisEvent::Locks(_)));
    match initial {
        JarvisEvent::Locks(locks) => {
            assert_eq!(locks["sess_a"].state, "ASSISTANT_DRIVEN");
            assert_eq!(locks["sess_a"].epoch, 1);
            assert_eq!(locks["sess_b"].state, "WAITING_HUMAN");
            assert_eq!(locks["sess_b"].epoch, 2);
            assert_eq!(locks["sess_b"].reason, "approval");
        }
        other => panic!("unexpected initial event: {other:?}"),
    }

    bridge.takeover("sess_a".into(), false);
    let takeover_request = wait_request(&request_rx, "session.takeover");
    assert_eq!(takeover_request["method"].as_str(), Some("session.takeover"));
    assert_eq!(takeover_request["target"]["session_id"].as_str(), Some("sess_a"));
    assert_eq!(takeover_request["payload"]["force"].as_bool(), Some(false));
    let updated = wait_event(
        &rx,
        "takeover LockUpdated",
        |event| matches!(event, JarvisEvent::LockUpdated { session_id, .. } if session_id == "sess_a"),
    );
    match updated {
        JarvisEvent::LockUpdated { session_id, lock } => {
            assert_eq!(session_id, "sess_a");
            assert_eq!(lock.state, "HUMAN_LOCKED");
            assert_eq!(lock.epoch, 3);
            assert_eq!(lock.holder, "human:me");
        }
        other => panic!("unexpected takeover event: {other:?}"),
    }
    let identity = wait_event(&rx, "identity", |event| matches!(event, JarvisEvent::Identity(_)));
    assert_eq!(identity, JarvisEvent::Identity("human:me".into()));

    bridge.release("sess_a".into());
    let release_request = wait_request(&request_rx, "session.release");
    assert_eq!(release_request["method"].as_str(), Some("session.release"));
    assert_eq!(release_request["target"]["session_id"].as_str(), Some("sess_a"));
    assert_eq!(release_request["payload"], json!({}));
    let released = wait_event(
        &rx,
        "release LockUpdated",
        |event| matches!(event, JarvisEvent::LockUpdated { session_id, .. } if session_id == "sess_a"),
    );
    match released {
        JarvisEvent::LockUpdated { session_id, lock } => {
            assert_eq!(session_id, "sess_a");
            assert_eq!(lock.state, "ASSISTANT_DRIVEN");
            assert_eq!(lock.epoch, 4);
        }
        other => panic!("unexpected release event: {other:?}"),
    }

    control_tx.send(()).expect("trigger ledger event");
    let refresh_request = wait_request(&request_rx, "refresh session.list");
    assert_eq!(refresh_request["method"].as_str(), Some("session.list"));
    let refreshed = wait_event(&rx, "refreshed locks", |event| {
        matches!(event, JarvisEvent::Locks(locks) if locks.get("sess_b").is_some_and(|lock| {
            lock.state == "HUMAN_LOCKED" && lock.holder == "human:other" && lock.epoch == 5
        }))
    });
    match refreshed {
        JarvisEvent::Locks(locks) => {
            assert_eq!(locks["sess_a"].state, "ASSISTANT_DRIVEN");
            assert_eq!(locks["sess_b"].state, "HUMAN_LOCKED");
            assert_eq!(locks["sess_b"].holder, "human:other");
        }
        other => panic!("unexpected refresh event: {other:?}"),
    }

    drop(bridge);
    drop(control_tx);
    server.join().expect("mock Jarvis server thread");
}
