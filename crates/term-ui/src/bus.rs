//! Generic Local Bus client: NDJSON-RPC 2.0 over a Unix domain socket.
//!
//! Pure standard library + serde_json; no async runtime or network stack.

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(not(unix))]
use std::sync::mpsc::Sender;

/// The lock state of one managed session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockInfo {
    pub state: String,
    pub epoch: u64,
    pub holder: String,
    pub reason: String,
}

impl LockInfo {
    pub fn from_json(value: &Value) -> LockInfo {
        LockInfo {
            state: value.get("state").and_then(Value::as_str).unwrap_or("UNKNOWN").to_string(),
            epoch: value.get("epoch").and_then(Value::as_u64).unwrap_or(0),
            holder: value.get("holder").and_then(Value::as_str).unwrap_or_default().to_string(),
            reason: value.get("reason").and_then(Value::as_str).unwrap_or_default().to_string(),
        }
    }
}

/// Connection settings for the Local Bus client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BusConfig {
    pub socket: PathBuf,
    pub service: String,
}

impl BusConfig {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        BusConfig { socket: socket.into(), service: "term.tui".to_string() }
    }
}

/// Events emitted by the Local Bus bridge to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BusEvent {
    Connected(bool),
    Locks(HashMap<String, LockInfo>),
    Identity(String),
    LockUpdated { session_id: String, lock: LockInfo },
    Notice(String),
}

/// Strip the `human:` namespace from a lock holder for display.
pub fn plain_holder(holder: &str) -> &str {
    holder.strip_prefix("human:").unwrap_or(holder)
}

#[cfg(unix)]
mod imp {
    use super::{BusConfig, BusEvent, LockInfo};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    const RECONNECT_MIN: Duration = Duration::from_millis(500);
    const RECONNECT_MAX: Duration = Duration::from_secs(5);
    const READ_POLL: Duration = Duration::from_millis(100);

    #[derive(Debug)]
    enum Command {
        Takeover { session_id: String, force: bool },
        Release { session_id: String },
        Refresh,
    }

    enum Message {
        Command(Command),
        Incoming(Value),
        Disconnected,
        Shutdown,
    }

    #[derive(Clone, Debug)]
    enum Pending {
        Register,
        Subscribe,
        List,
        Takeover { session_id: String },
        Release { session_id: String },
    }

    enum ConnectionOutcome {
        Shutdown,
        Lost,
    }

    /// Non-blocking handle to the Local Bus background connection.
    pub struct BusBridge {
        messages: Option<Sender<Message>>,
        shutdown: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl BusBridge {
        /// Start the background Local Bus connection manager.
        pub fn start(config: BusConfig, tx: Sender<BusEvent>) -> Result<Self, String> {
            let (message_tx, message_rx) = mpsc::channel();
            let shutdown = Arc::new(AtomicBool::new(false));
            let thread_shutdown = Arc::clone(&shutdown);
            let manager_tx = message_tx.clone();
            let thread = std::thread::Builder::new()
                .name("term-ui-bus".into())
                .spawn(move || manager_main(config, tx, manager_tx, message_rx, thread_shutdown))
                .map_err(|error| format!("cannot start Local Bus thread: {error}"))?;
            Ok(BusBridge { messages: Some(message_tx), shutdown, thread: Some(thread) })
        }

        fn send_command(&self, command: Command) {
            if let Some(messages) = &self.messages {
                let _ = messages.send(Message::Command(command));
            }
        }

        pub fn takeover(&self, session_id: String, force: bool) {
            self.send_command(Command::Takeover { session_id, force });
        }

        pub fn release(&self, session_id: String) {
            self.send_command(Command::Release { session_id });
        }

        pub fn refresh(&self) {
            self.send_command(Command::Refresh);
        }
    }

    impl Drop for BusBridge {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            if let Some(messages) = self.messages.take() {
                let _ = messages.send(Message::Shutdown);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn manager_main(
        config: BusConfig,
        tx: Sender<BusEvent>,
        message_tx: Sender<Message>,
        message_rx: Receiver<Message>,
        shutdown: Arc<AtomicBool>,
    ) {
        let mut backoff = RECONNECT_MIN;
        let mut locks = HashMap::new();
        loop {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            let stream = match UnixStream::connect(&config.socket) {
                Ok(stream) => stream,
                Err(_) => {
                    if wait_backoff(&message_rx, &tx, backoff) {
                        break;
                    }
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                    continue;
                }
            };
            backoff = RECONNECT_MIN;
            let _ = tx.send(BusEvent::Connected(true));

            let outcome = run_connection(stream, &config, &tx, &message_tx, &message_rx, &mut locks);
            let _ = tx.send(BusEvent::Connected(false));
            if matches!(outcome, ConnectionOutcome::Shutdown) || shutdown.load(Ordering::SeqCst) {
                break;
            }
            if wait_backoff(&message_rx, &tx, backoff) {
                break;
            }
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }

    fn wait_backoff(message_rx: &Receiver<Message>, tx: &Sender<BusEvent>, backoff: Duration) -> bool {
        let deadline = Instant::now() + backoff;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            match message_rx.recv_timeout(deadline - now) {
                Ok(Message::Shutdown) | Err(RecvTimeoutError::Disconnected) => return true,
                Ok(Message::Command(command)) => handle_offline_command(command, tx),
                Ok(Message::Incoming(_)) | Ok(Message::Disconnected) => {}
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }

    fn handle_offline_command(command: Command, tx: &Sender<BusEvent>) {
        match command {
            Command::Takeover { .. } | Command::Release { .. } => {
                let _ = tx.send(BusEvent::Notice("Local Bus offline".into()));
            }
            Command::Refresh => {}
        }
    }

    fn run_connection(
        mut stream: UnixStream,
        config: &BusConfig,
        tx: &Sender<BusEvent>,
        message_tx: &Sender<Message>,
        message_rx: &Receiver<Message>,
        locks: &mut HashMap<String, LockInfo>,
    ) -> ConnectionOutcome {
        let read_stream = match stream.try_clone() {
            Ok(stream) => stream,
            Err(_) => return ConnectionOutcome::Lost,
        };
        let _ = read_stream.set_read_timeout(Some(READ_POLL));
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop);
        let reader_tx = message_tx.clone();
        let reader = match std::thread::Builder::new()
            .name("term-ui-bus-reader".into())
            .spawn(move || reader_main(read_stream, reader_tx, reader_stop))
        {
            Ok(reader) => reader,
            Err(_) => return ConnectionOutcome::Lost,
        };

        let outcome = connected_loop(&mut stream, config, tx, message_rx, locks);
        stop.store(true, Ordering::SeqCst);
        let _ = stream.shutdown(Shutdown::Both);
        let _ = reader.join();
        outcome
    }

    fn connected_loop(
        stream: &mut UnixStream,
        config: &BusConfig,
        tx: &Sender<BusEvent>,
        message_rx: &Receiver<Message>,
        locks: &mut HashMap<String, LockInfo>,
    ) -> ConnectionOutcome {
        let mut next_id = 1u64;
        let mut pending = HashMap::new();
        let handshake = (|| -> std::io::Result<()> {
            send_request(
                stream,
                &mut next_id,
                &mut pending,
                Pending::Register,
                "bus.register",
                json!({
                    "service": config.service,
                    "version": env!("CARGO_PKG_VERSION"),
                    "methods": [],
                    "meta": { "pid": std::process::id() },
                }),
            )?;
            send_request(
                stream,
                &mut next_id,
                &mut pending,
                Pending::Subscribe,
                "bus.subscribe",
                json!({ "topics": ["session.lock.*", "service.*"] }),
            )?;
            send_bus_call(stream, &mut next_id, &mut pending, Pending::List, "session.list", json!({}))
        })();
        if handshake.is_err() {
            return ConnectionOutcome::Lost;
        }

        loop {
            let message = match message_rx.recv() {
                Ok(message) => message,
                Err(_) => return ConnectionOutcome::Shutdown,
            };
            match message {
                Message::Shutdown => return ConnectionOutcome::Shutdown,
                Message::Disconnected => return ConnectionOutcome::Lost,
                Message::Incoming(value) => {
                    if handle_incoming(&value, tx, &mut pending, locks)
                        && send_bus_call(stream, &mut next_id, &mut pending, Pending::List, "session.list", json!({}))
                            .is_err()
                    {
                        return ConnectionOutcome::Lost;
                    }
                }
                Message::Command(command) => {
                    let sent = match command {
                        Command::Takeover { session_id, force } => {
                            let pending_session = session_id.clone();
                            send_bus_call(
                                stream,
                                &mut next_id,
                                &mut pending,
                                Pending::Takeover { session_id: pending_session },
                                "session.takeover",
                                json!({ "session_id": session_id, "force": force }),
                            )
                        }
                        Command::Release { session_id } => {
                            let pending_session = session_id.clone();
                            send_bus_call(
                                stream,
                                &mut next_id,
                                &mut pending,
                                Pending::Release { session_id: pending_session },
                                "session.release",
                                json!({ "session_id": session_id }),
                            )
                        }
                        Command::Refresh => {
                            send_bus_call(stream, &mut next_id, &mut pending, Pending::List, "session.list", json!({}))
                        }
                    };
                    if sent.is_err() {
                        return ConnectionOutcome::Lost;
                    }
                }
            }
        }
    }

    fn send_request(
        stream: &mut UnixStream,
        next_id: &mut u64,
        pending: &mut HashMap<u64, Pending>,
        kind: Pending,
        method: &str,
        params: Value,
    ) -> std::io::Result<()> {
        let id = *next_id;
        *next_id += 1;
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&message).map_err(std::io::Error::other)?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.flush()?;
        pending.insert(id, kind);
        Ok(())
    }

    fn send_bus_call(
        stream: &mut UnixStream,
        next_id: &mut u64,
        pending: &mut HashMap<u64, Pending>,
        kind: Pending,
        method: &str,
        params: Value,
    ) -> std::io::Result<()> {
        send_request(
            stream,
            next_id,
            pending,
            kind,
            "bus.call",
            json!({
                "to": "runner",
                "method": method,
                "params": params,
            }),
        )
    }

    fn reader_main(mut stream: UnixStream, tx: Sender<Message>, stop: Arc<AtomicBool>) {
        let mut pending = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    pending.extend_from_slice(&chunk[..count]);
                    while let Some(position) = pending.iter().position(|&byte| byte == b'\n') {
                        let line: Vec<u8> = pending.drain(..=position).collect();
                        let text = String::from_utf8_lossy(&line);
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(trimmed)
                            && tx.send(Message::Incoming(value)).is_err()
                        {
                            return;
                        }
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(Message::Disconnected);
    }

    fn handle_incoming(
        value: &Value,
        tx: &Sender<BusEvent>,
        pending: &mut HashMap<u64, Pending>,
        locks: &mut HashMap<String, LockInfo>,
    ) -> bool {
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if method == "bus.event" {
                return handle_bus_event(value, tx, locks);
            }
            return false;
        }
        let Some(id) = response_id(value) else {
            return false;
        };
        handle_response(id, value, tx, pending, locks)
    }

    fn response_id(value: &Value) -> Option<u64> {
        let id = value.get("id")?;
        if let Some(id) = id.as_u64() {
            return Some(id);
        }
        if let Some(id) = id.as_i64() {
            return u64::try_from(id).ok();
        }
        id.as_str().and_then(|id| id.parse().ok())
    }

    fn handle_response(
        id: u64,
        value: &Value,
        tx: &Sender<BusEvent>,
        pending: &mut HashMap<u64, Pending>,
        locks: &mut HashMap<String, LockInfo>,
    ) -> bool {
        let Some(kind) = pending.remove(&id) else {
            return false;
        };
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            return handle_response_error(kind, error, tx, locks);
        }
        let result = value.get("result").cloned().unwrap_or_else(|| json!({}));
        match kind {
            Pending::Register | Pending::Subscribe => false,
            Pending::List => {
                let map = parse_sessions(result.get("sessions"));
                *locks = map.clone();
                let _ = tx.send(BusEvent::Locks(map));
                false
            }
            Pending::Takeover { session_id } => {
                if let Some(lock_value) = result.get("lock") {
                    let lock = LockInfo::from_json(lock_value);
                    locks.insert(session_id.clone(), lock.clone());
                    let holder = lock.holder.clone();
                    let _ = tx.send(BusEvent::LockUpdated { session_id, lock });
                    if !holder.is_empty() {
                        let _ = tx.send(BusEvent::Identity(holder));
                    }
                }
                false
            }
            Pending::Release { session_id } => {
                if let Some(lock_value) = result.get("lock") {
                    let lock = LockInfo::from_json(lock_value);
                    locks.insert(session_id.clone(), lock.clone());
                    let _ = tx.send(BusEvent::LockUpdated { session_id, lock });
                }
                false
            }
        }
    }

    fn handle_response_error(
        kind: Pending,
        error: &Value,
        tx: &Sender<BusEvent>,
        locks: &HashMap<String, LockInfo>,
    ) -> bool {
        let code = error
            .get("code")
            .and_then(|code| code.as_u64().or_else(|| code.as_str().and_then(|code| code.parse().ok())))
            .unwrap_or(0);
        let name = error.get("name").and_then(Value::as_str).unwrap_or("");
        let message = error.get("message").and_then(Value::as_str).unwrap_or("");
        let text = if message.is_empty() { name } else { message };
        match kind {
            Pending::Takeover { session_id } => {
                if code == 409 || name == "locked" {
                    let holder = error_holder(error, locks.get(&session_id), text);
                    let _ = tx.send(BusEvent::Notice(format!("Locked by {holder} — press prefix+T to force takeover")));
                    true
                } else {
                    let _ = tx.send(BusEvent::Notice(format!("Takeover failed: {text}")));
                    false
                }
            }
            Pending::Release { .. } => {
                let _ = tx.send(BusEvent::Notice(format!("Release failed: {text}")));
                false
            }
            Pending::List => {
                let _ = tx.send(BusEvent::Notice(format!("Refresh failed: {text}")));
                false
            }
            Pending::Register | Pending::Subscribe => {
                let _ = tx.send(BusEvent::Notice(format!("Bus subscription failed: {text}")));
                false
            }
        }
    }

    fn error_holder(error: &Value, lock: Option<&LockInfo>, message: &str) -> String {
        let from_error = error
            .get("data")
            .and_then(|data| {
                data.get("holder")
                    .and_then(Value::as_str)
                    .or_else(|| data.get("lock").and_then(|lock| lock.get("holder")).and_then(Value::as_str))
            })
            .or_else(|| error.get("holder").and_then(Value::as_str))
            .or_else(|| error.get("lock").and_then(|lock| lock.get("holder")).and_then(Value::as_str));
        if let Some(holder) = from_error.filter(|holder| !holder.is_empty()) {
            return holder.to_string();
        }
        if let Some(holder) = lock.map(|lock| lock.holder.as_str()).filter(|holder| !holder.is_empty()) {
            return holder.to_string();
        }
        for prefix in ["session is held by ", "locked by ", "Locked by "] {
            if let Some(holder) = message.strip_prefix(prefix).filter(|holder| !holder.is_empty()) {
                return holder.to_string();
            }
        }
        if !message.is_empty() {
            return message.to_string();
        }
        "another human".to_string()
    }

    fn handle_bus_event(value: &Value, tx: &Sender<BusEvent>, locks: &mut HashMap<String, LockInfo>) -> bool {
        let Some(params) = value.get("params") else {
            return false;
        };
        let Some(topic) = params.get("topic").and_then(Value::as_str) else {
            return false;
        };
        let data = params.get("data").unwrap_or(&Value::Null);
        match topic {
            "session.lock.changed" => {
                let Some(session_id) = data.get("session_id").and_then(Value::as_str) else {
                    return false;
                };
                let Some(lock_value) = data.get("lock") else {
                    return false;
                };
                let lock = LockInfo::from_json(lock_value);
                locks.insert(session_id.to_string(), lock.clone());
                let _ = tx.send(BusEvent::LockUpdated { session_id: session_id.to_string(), lock });
                false
            }
            "session.lock.snapshot" => {
                let map = parse_sessions(data.get("sessions"));
                *locks = map.clone();
                let _ = tx.send(BusEvent::Locks(map));
                false
            }
            "service.online" => data.get("service").and_then(Value::as_str) == Some("runner"),
            _ => false,
        }
    }

    fn parse_sessions(sessions: Option<&Value>) -> HashMap<String, LockInfo> {
        let mut map = HashMap::new();
        if let Some(sessions) = sessions.and_then(Value::as_array) {
            for session in sessions {
                let session_id = session
                    .get("session_id")
                    .and_then(Value::as_str)
                    .or_else(|| session.get("id").and_then(Value::as_str));
                let Some(session_id) = session_id else {
                    continue;
                };
                let lock = session
                    .get("lock")
                    .map(LockInfo::from_json)
                    .unwrap_or_else(|| LockInfo { state: "UNKNOWN".into(), ..Default::default() });
                map.insert(session_id.to_string(), lock);
            }
        }
        map
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parse_sessions_accepts_session_id_or_id() {
            let value = json!({
                "sessions": [
                    { "session_id": "s1", "lock": { "state": "HUMAN_LOCKED", "epoch": 3, "holder": "human:me" } },
                    { "id": "s2", "lock": { "state": "ASSISTANT_DRIVEN", "epoch": 1 } },
                    { "id": "s3" },
                    { "lock": {} }
                ]
            });
            let map = parse_sessions(value.get("sessions"));
            assert_eq!(map.len(), 3);
            assert_eq!(map["s1"].state, "HUMAN_LOCKED");
            assert_eq!(map["s1"].epoch, 3);
            assert_eq!(map["s1"].holder, "human:me");
            assert_eq!(map["s2"].state, "ASSISTANT_DRIVEN");
            assert_eq!(map["s3"].state, "UNKNOWN");
        }

        #[test]
        fn error_holder_prefers_error_data_then_lock_then_message() {
            let lock = LockInfo { holder: "human:lock".into(), ..Default::default() };
            let error = json!({ "data": { "holder": "human:data" } });
            assert_eq!(error_holder(&error, Some(&lock), "msg"), "human:data");
            let error = json!({});
            assert_eq!(error_holder(&error, Some(&lock), "msg"), "human:lock");
            assert_eq!(error_holder(&error, None, "session is held by human:alice"), "human:alice");
            assert_eq!(error_holder(&error, None, "held"), "held");
            assert_eq!(error_holder(&error, None, ""), "another human");
        }
    }
}

#[cfg(unix)]
pub use imp::BusBridge;

#[cfg(not(unix))]
pub struct BusBridge;

#[cfg(not(unix))]
impl BusBridge {
    pub fn start(_config: BusConfig, _tx: Sender<BusEvent>) -> Result<Self, String> {
        Err("Local Bus is only supported on Unix".into())
    }

    pub fn takeover(&self, _session_id: String, _force: bool) {}

    pub fn release(&self, _session_id: String) {}

    pub fn refresh(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_holder_strips_human_prefix() {
        assert_eq!(plain_holder("human:alice"), "alice");
        assert_eq!(plain_holder("alice"), "alice");
        assert_eq!(plain_holder("human:"), "");
    }

    #[test]
    fn lock_info_from_json_parses_fields_and_defaults() {
        let lock = LockInfo::from_json(&serde_json::json!({
            "state": "HUMAN_LOCKED",
            "epoch": 7,
            "holder": "human:me",
            "reason": "approval"
        }));
        assert_eq!(
            lock,
            LockInfo { state: "HUMAN_LOCKED".into(), epoch: 7, holder: "human:me".into(), reason: "approval".into() }
        );
        let fallback = LockInfo::from_json(&serde_json::json!({}));
        assert_eq!(fallback, LockInfo { state: "UNKNOWN".into(), ..Default::default() });
    }
}
