//! Multiplexed framed client for `term-core`.
//!
//! One persistent socket carries JSON-RPC on channel 0 and every attached
//! terminal stream on its own channel. A background reader thread routes RPC
//! replies to waiting callers, returns flow-control credit immediately and
//! forwards terminal bytes and events to the UI event channel.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use term_core::platform::Stream;
use term_core::wire;

const RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Terminal facts the UI needs, parsed from `term-core`'s public records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalMeta {
    pub address: String,
    pub name: Option<String>,
    pub title: String,
    pub labels: BTreeMap<String, String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub foreground_cwd: Option<String>,
    pub keep: bool,
    pub state: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub reason: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub status: Option<String>,
}

impl TerminalMeta {
    pub fn from_json(value: &Value) -> TerminalMeta {
        let mut labels = BTreeMap::new();
        if let Some(map) = value.get("labels").and_then(Value::as_object) {
            for (key, val) in map {
                if let Some(text) = val.as_str() {
                    labels.insert(key.clone(), text.to_string());
                }
            }
        }
        let status = value
            .get("status")
            .and_then(|s| s.get("state").and_then(Value::as_str).or_else(|| s.as_str()))
            .map(String::from)
            .or_else(|| {
                value.get("records").and_then(Value::as_object).and_then(|records| {
                    records
                        .values()
                        .find_map(|r| r.get("state").and_then(Value::as_str).filter(|s| *s == "blocked"))
                        .map(String::from)
                })
            });
        TerminalMeta {
            address: value.get("address").and_then(Value::as_str).unwrap_or_default().to_string(),
            name: value.get("name").and_then(Value::as_str).map(String::from),
            title: value.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
            labels,
            argv: value
                .get("argv")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default(),
            cwd: value.get("cwd").and_then(Value::as_str).unwrap_or_default().to_string(),
            foreground_cwd: value
                .get("foreground")
                .and_then(|fg| fg.get("cwd"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            keep: value.get("keep").and_then(Value::as_bool).unwrap_or(false),
            state: value.get("state").and_then(Value::as_str).unwrap_or("live").to_string(),
            exit_code: value.get("exit_code").and_then(Value::as_i64).map(|n| n as i32),
            signal: value.get("signal").and_then(Value::as_i64).map(|n| n as i32),
            reason: value.get("reason").and_then(Value::as_str).map(String::from),
            cols: value.get("cols").and_then(Value::as_u64).unwrap_or(80).min(u64::from(u16::MAX)) as u16,
            rows: value.get("rows").and_then(Value::as_u64).unwrap_or(24).min(u64::from(u16::MAX)) as u16,
            status,
        }
    }

    pub fn is_live(&self) -> bool {
        self.state.is_empty() || self.state == "live"
    }

    pub fn effective_cwd(&self) -> Option<&str> {
        if let Some(cwd) = self.foreground_cwd.as_deref().map(str::trim).filter(|cwd| !cwd.is_empty()) {
            return Some(cwd);
        }
        let cwd = self.cwd.trim();
        (!cwd.is_empty()).then_some(cwd)
    }

    pub fn jarvis_session(&self) -> Option<&str> {
        self.labels.get("jarvis_session").map(String::as_str)
    }

    pub fn display_label(&self) -> String {
        let title = self.title.trim();
        if !title.is_empty() {
            return title.to_string();
        }
        if let Some(name) = self.name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
            return name.to_string();
        }
        if let Some(arg) = self.argv.first() {
            let arg = arg.trim();
            if !arg.is_empty() {
                if let Some(base) = Path::new(arg).file_name().and_then(|s| s.to_str()) {
                    return base.to_string();
                }
                return arg.to_string();
            }
        }
        "shell".into()
    }

    pub fn status_badge(&self) -> Option<&'static str> {
        match self.status.as_deref()? {
            "working" => Some("working"),
            "idle" | "done" => Some("idle"),
            "blocked" | "waiting" | "error" => Some("waiting"),
            _ => None,
        }
    }
}

/// Events produced by the background framed reader.
#[derive(Clone, Debug)]
pub enum CoreEvent {
    Output { channel: u32, bytes: Vec<u8> },
    StreamClosed { channel: u32, reason: String },
    Resized { channel: u32, cols: u16, rows: u16 },
    Event(Value),
    Missed(Value),
    Disconnected(String),
}

/// A live attach stream and the terminal facts returned with it.
#[derive(Clone, Debug)]
pub struct AttachHandle {
    pub channel: u32,
    pub terminal: TerminalMeta,
}

type OnOk = Box<dyn FnOnce(&Value) + Send>;

struct PendingEntry {
    tx: Sender<Result<Value, String>>,
    on_ok: Option<OnOk>,
}

type PendingMap = Arc<Mutex<HashMap<u64, PendingEntry>>>;

pub struct TermCoreClient {
    writer: Arc<Mutex<Stream>>,
    pending: PendingMap,
    event_channel: Arc<AtomicU32>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl TermCoreClient {
    /// Perform the framed handshake on an already connected core stream.
    pub fn connect(mut stream: Stream, events: Sender<CoreEvent>) -> Result<Self, String> {
        let mut read = stream.try_clone().map_err(|e| format!("cannot clone core socket: {e}"))?;
        stream
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true}}\n")
            .map_err(|e| format!("cannot send hello: {e}"))?;
        stream.flush().map_err(|e| format!("cannot flush hello: {e}"))?;

        let mut line = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            read.read_exact(&mut byte).map_err(|e| format!("cannot read hello reply: {e}"))?;
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
            if line.len() > (1 << 20) {
                return Err("hello reply is too large".into());
            }
        }
        let reply: Value = serde_json::from_slice(&line).map_err(|e| format!("invalid hello reply: {e}"))?;
        if let Some(error) = reply.get("error") {
            return Err(format_rpc_error(error));
        }
        if reply.get("result").and_then(|r| r.get("framed")).and_then(Value::as_bool) != Some(true) {
            return Err("term-core did not switch to framed mode".into());
        }

        let writer = Arc::new(Mutex::new(stream));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let event_channel = Arc::new(AtomicU32::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let reader = {
            let writer = writer.clone();
            let pending = pending.clone();
            let event_channel = event_channel.clone();
            let closed = closed.clone();
            let alive = alive.clone();
            std::thread::Builder::new()
                .name("term-ui-core-reader".into())
                .spawn(move || reader_loop(read, writer, pending, events, event_channel, closed, alive))
                .map_err(|e| format!("cannot start reader thread: {e}"))?
        };

        Ok(TermCoreClient {
            writer,
            pending,
            event_channel,
            next_id: AtomicU64::new(1),
            closed,
            alive,
            reader: Some(reader),
        })
    }

    /// Connect directly to a known socket path and perform the framed handshake.
    pub fn connect_socket(path: &Path, events: Sender<CoreEvent>) -> Result<Self, String> {
        let stream =
            term_core::platform::connect(path).map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
        Self::connect(stream, events)
    }

    /// Close the socket and wake the reader thread. Terminals stay alive in `term-core`.
    pub fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if !self.closed.swap(true, Ordering::SeqCst) {
            let stream = self.writer.lock().unwrap_or_else(|p| p.into_inner());
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn send_frame(&self, channel: u32, kind: u8, payload: &[u8]) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) || !self.alive.load(Ordering::SeqCst) {
            return Err("connection closed".into());
        }
        let frame = wire::encode(channel, kind, payload);
        let mut stream = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        stream.write_all(&frame).map_err(|e| format!("cannot write to core: {e}"))
    }

    /// One raw JSON-RPC call on the multiplexed framed connection.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.call_internal(method, params, None)
    }

    fn call_internal(&self, method: &str, params: Value, on_ok: Option<OnOk>) -> Result<Value, String> {
        if self.closed.load(Ordering::SeqCst) || !self.alive.load(Ordering::SeqCst) {
            return Err("connection closed".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(id, PendingEntry { tx, on_ok });
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let payload = match serde_json::to_vec(&request) {
            Ok(payload) => payload,
            Err(e) => {
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                return Err(format!("cannot encode {method} request: {e}"));
            }
        };
        if let Err(e) = self.send_frame(0, wire::DATA, &payload) {
            self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
            return Err(e);
        }
        match rx.recv_timeout(RPC_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                Err(format!("timed out waiting for {method}"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                Err("core connection closed".into())
            }
        }
    }

    pub fn list_terminals(&self) -> Result<Vec<TerminalMeta>, String> {
        let result = self.call("terminal.list", json!({}))?;
        let terminals = result
            .get("terminals")
            .and_then(Value::as_array)
            .ok_or_else(|| "terminal.list returned no terminals".to_string())?;
        Ok(terminals.iter().map(TerminalMeta::from_json).collect())
    }

    pub fn run_shell(&self, cwd: Option<&str>, cols: u16, rows: u16, keep: bool) -> Result<TerminalMeta, String> {
        self.run_shell_with_argv(cwd, None, cols, rows, keep)
    }

    /// Start a shell, optionally with an explicit shell argv (for example `["fish", "-l"]`).
    pub fn run_shell_with_argv(
        &self,
        cwd: Option<&str>,
        argv: Option<&[String]>,
        cols: u16,
        rows: u16,
        keep: bool,
    ) -> Result<TerminalMeta, String> {
        let mut params = json!({
            "size": {"cols": cols.max(1), "rows": rows.max(1)},
            "keep": keep,
        });
        if let Some(cwd) = cwd {
            params["cwd"] = json!(cwd);
        }
        if let Some(argv) = argv.filter(|argv| !argv.is_empty()) {
            params["argv"] = json!(argv);
        }
        let result = self.call("terminal.run", params)?;
        let meta = TerminalMeta::from_json(&result);
        if meta.address.is_empty() {
            return Err("terminal.run returned no terminal address".into());
        }
        Ok(meta)
    }

    /// Start an explicit argv program (for `[[keys.command]]` panes).
    pub fn run_command(
        &self,
        argv: &[String],
        cwd: Option<&str>,
        cols: u16,
        rows: u16,
        keep: bool,
    ) -> Result<TerminalMeta, String> {
        if argv.is_empty() {
            return Err("terminal.run argv is empty".into());
        }
        self.run_shell_with_argv(cwd, Some(argv), cols, rows, keep)
    }

    pub fn attach(&self, terminal: &str, cols: u16, rows: u16, history: usize) -> Result<AttachHandle, String> {
        let result = self.call(
            "terminal.attach",
            json!({
                "terminal": terminal,
                "observe": false,
                "history": history,
                "cols": cols.max(1),
                "rows": rows.max(1),
                "size_control": true,
            }),
        )?;
        let channel = result
            .get("channel")
            .and_then(Value::as_u64)
            .ok_or_else(|| "terminal.attach returned no channel".to_string())? as u32;
        let terminal = result.get("terminal").map(TerminalMeta::from_json).unwrap_or_default();
        Ok(AttachHandle { channel, terminal })
    }

    pub fn detach_channel(&self, channel: u32) {
        let _ = self.send_frame(channel, wire::CLOSE, &[]);
    }

    pub fn send_input(&self, channel: u32, data: &[u8]) {
        let _ = self.send_frame(channel, wire::DATA, data);
    }

    pub fn send_auto_input(&self, channel: u32, data: &[u8]) {
        let _ = self.send_frame(channel, wire::AUTOMATIC_INPUT, data);
    }

    pub fn resize(&self, channel: u32, cols: u16, rows: u16) {
        let mut payload = [0u8; 4];
        payload[..2].copy_from_slice(&cols.to_le_bytes());
        payload[2..].copy_from_slice(&rows.to_le_bytes());
        let _ = self.send_frame(channel, wire::RESIZE, &payload);
    }

    pub fn focus(&self, channel: u32, focused: bool) {
        let _ = self.send_frame(channel, wire::FOCUS, &[u8::from(focused)]);
    }

    pub fn kill_terminal(&self, terminal: &str) -> Result<(), String> {
        self.call("terminal.kill", json!({"terminal": terminal}))?;
        Ok(())
    }

    pub fn set_keep(&self, terminal: &str, keep: bool) -> Result<(), String> {
        self.call("terminal.keep", json!({"terminal": terminal, "keep": keep}))?;
        Ok(())
    }

    pub fn label_terminal(&self, terminal: &str, labels: &BTreeMap<String, String>) -> Result<TerminalMeta, String> {
        let result = self.call("terminal.label", json!({"terminal": terminal, "labels": labels}))?;
        Ok(TerminalMeta::from_json(&result))
    }

    pub fn doc_get(&self, name: &str) -> Result<(Option<Value>, u64), String> {
        let result = self.call("doc.get", json!({"name": name}))?;
        let version = result.get("version").and_then(Value::as_u64).unwrap_or(0);
        let value = result.get("value").cloned().filter(|value| !value.is_null());
        Ok((value, version))
    }

    pub fn doc_set(&self, name: &str, value: Value, version: u64) -> Result<u64, String> {
        let result = self.call("doc.set", json!({"name": name, "value": value, "version": version}))?;
        result.get("version").and_then(Value::as_u64).ok_or_else(|| "doc.set returned no version".to_string())
    }

    /// Read the latest version and write, retrying when another writer won.
    pub fn doc_set_retry(&self, name: &str, value: Value) -> Result<u64, String> {
        for _ in 0..8 {
            let (_, version) = self.doc_get(name)?;
            match self.doc_set(name, value.clone(), version) {
                Ok(next) => return Ok(next),
                Err(error) if error.starts_with("conflict") => continue,
                Err(error) => return Err(error),
            }
        }
        Err(format!("doc.set conflicts did not settle for {name}"))
    }

    pub fn subscribe_events(&self) -> Result<(), String> {
        let event_channel = self.event_channel.clone();
        let result = self.call_internal(
            "events.subscribe",
            json!({}),
            Some(Box::new(move |result: &Value| {
                if let Some(channel) = result.get("channel").and_then(Value::as_u64) {
                    event_channel.store(channel as u32, Ordering::SeqCst);
                }
            })),
        )?;
        let channel = result
            .get("channel")
            .and_then(Value::as_u64)
            .ok_or_else(|| "events.subscribe returned no framed channel".to_string())?;
        self.event_channel.store(channel as u32, Ordering::SeqCst);
        Ok(())
    }
}

impl Drop for TermCoreClient {
    fn drop(&mut self) {
        self.close();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn format_rpc_error(error: &Value) -> String {
    let rpc = term_core::rpc::RpcError::from_json(error);
    if rpc.hint.is_empty() {
        format!("{}: {}", rpc.kind, rpc.message)
    } else {
        format!("{}: {} ({})", rpc.kind, rpc.message, rpc.hint)
    }
}

fn write_frame(writer: &Mutex<Stream>, channel: u32, kind: u8, payload: &[u8]) {
    let frame = wire::encode(channel, kind, payload);
    let mut stream = writer.lock().unwrap_or_else(|p| p.into_inner());
    let _ = stream.write_all(&frame);
}

fn parse_event_lines<F: FnMut(CoreEvent)>(payload: &[u8], mut emit: F) {
    for line in payload.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            continue;
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "event" => emit(CoreEvent::Event(params)),
            "missed" => emit(CoreEvent::Missed(params)),
            "heartbeat" => {}
            other => emit(CoreEvent::Event(json!({"method": other, "params": params}))),
        }
    }
}

fn reader_loop(
    mut read: Stream,
    writer: Arc<Mutex<Stream>>,
    pending: PendingMap,
    events: Sender<CoreEvent>,
    event_channel: Arc<AtomicU32>,
    closed: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
) {
    let mut event_buffer: Vec<u8> = Vec::new();
    loop {
        let mut header = [0u8; wire::HEADER];
        if read.read_exact(&mut header).is_err() {
            break;
        }
        let (channel, kind, len) = match wire::decode_header(&header) {
            Ok(decoded) => decoded,
            Err(_) => break,
        };
        let mut payload = vec![0u8; len];
        if read.read_exact(&mut payload).is_err() {
            break;
        }
        if channel == 0 && kind == wire::DATA {
            for line in payload.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
                let Ok(value) = serde_json::from_slice::<Value>(line) else {
                    continue;
                };
                if let Some(id) = value.get("id").and_then(Value::as_u64) {
                    let entry = pending.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                    if let Some(entry) = entry {
                        let result = if let Some(error) = value.get("error") {
                            Err(format_rpc_error(error))
                        } else {
                            Ok(value.get("result").cloned().unwrap_or(Value::Null))
                        };
                        if let Ok(result_value) = &result
                            && let Some(on_ok) = entry.on_ok
                        {
                            on_ok(result_value);
                        }
                        let _ = entry.tx.send(result);
                    }
                } else if let Some(method) = value.get("method").and_then(Value::as_str) {
                    let params = value.get("params").cloned().unwrap_or(Value::Null);
                    let event = match method {
                        "event" => CoreEvent::Event(params),
                        "missed" => CoreEvent::Missed(params),
                        "heartbeat" => continue,
                        other => CoreEvent::Event(json!({"method": other, "params": params})),
                    };
                    let _ = events.send(event);
                }
            }
        } else if channel > 0 && kind == wire::DATA {
            let mut credit = [0u8; 4];
            credit.copy_from_slice(&(payload.len() as u32).to_le_bytes());
            write_frame(&writer, channel, wire::CREDIT, &credit);
            if event_channel.load(Ordering::SeqCst) == channel {
                event_buffer.extend_from_slice(&payload);
                while let Some(newline) = event_buffer.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = event_buffer.drain(..=newline).collect();
                    parse_event_lines(&line, |event| {
                        let _ = events.send(event);
                    });
                }
                if event_buffer.len() > (1 << 20) {
                    event_buffer.clear();
                }
            } else {
                let _ = events.send(CoreEvent::Output { channel, bytes: payload });
            }
        } else if channel > 0 && kind == wire::CLOSE {
            let reason = String::from_utf8_lossy(&payload).trim().to_string();
            let _ = events.send(CoreEvent::StreamClosed { channel, reason });
        } else if channel > 0 && matches!(kind, wire::SIZE_CONTROL | wire::RESIZE) && payload.len() >= 4 {
            let cols = u16::from_le_bytes([payload[0], payload[1]]);
            let rows = u16::from_le_bytes([payload[2], payload[3]]);
            let _ = events.send(CoreEvent::Resized { channel, cols, rows });
        }
    }
    alive.store(false, Ordering::SeqCst);
    let intentional = closed.load(Ordering::SeqCst);
    let drained: Vec<PendingEntry> =
        pending.lock().unwrap_or_else(|p| p.into_inner()).drain().map(|(_, entry)| entry).collect();
    for entry in drained {
        let _ = entry.tx.send(Err("core connection closed".into()));
    }
    if !intentional {
        let _ = events.send(CoreEvent::Disconnected("core connection closed".into()));
    }
}

/// Helper for tests and embedders: create the UI event channel plus client.
pub fn connect_with_events(stream: Stream) -> Result<(TermCoreClient, Receiver<CoreEvent>), String> {
    let (tx, rx) = mpsc::channel();
    Ok((TermCoreClient::connect(stream, tx)?, rx))
}

fn core_binary_name() -> &'static str {
    if cfg!(windows) { "term-core.exe" } else { "term-core" }
}

/// Resolve the real `term-core` binary to launch:
/// explicit `--core-bin` / `TERM_CORE_BIN`, then sibling `term-core` next to
/// the running `term` binary, then `term-core` on `PATH`.
pub fn resolve_core_bin(explicit: Option<&Path>) -> PathBuf {
    let env = std::env::var_os("TERM_CORE_BIN").filter(|value| !value.is_empty()).map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    resolve_core_bin_with(explicit, env.as_deref(), current_exe.as_deref())
}

pub fn resolve_core_bin_with(explicit: Option<&Path>, env: Option<&Path>, current_exe: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit.filter(|path| !path.as_os_str().is_empty()) {
        return path.to_path_buf();
    }
    if let Some(path) = env.filter(|path| !path.as_os_str().is_empty()) {
        return path.to_path_buf();
    }
    if let Some(parent) = current_exe.and_then(Path::parent) {
        let sibling = parent.join(core_binary_name());
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(core_binary_name())
}

/// True for `term-core`'s stale-holder build-id mismatch errors.
pub fn is_stale_holder_error(error: &str) -> bool {
    error.contains("holder build") || error.contains("is not current")
}

/// Connect to the session's core, starting it with `term-core server start`
/// when nothing is listening yet.
pub fn connect_or_start_core(
    paths: &term_core::paths::Paths,
    core_bin: &Path,
) -> Result<term_core::platform::Stream, String> {
    match term_core::platform::connect(&paths.socket) {
        Ok(stream) => Ok(stream),
        Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => {
            run_core_command(paths, core_bin, &["server", "start"])?;
            let start = Instant::now();
            loop {
                match term_core::platform::connect(&paths.socket) {
                    Ok(stream) => return Ok(stream),
                    Err(error) => {
                        if start.elapsed() >= Duration::from_secs(3) {
                            return Err(format!("cannot connect to {}: {error}", paths.socket.display()));
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
        Err(error) => Err(format!("cannot connect to {}: {error}", paths.socket.display())),
    }
}

/// Restart the core once with `term-core server restart`, keeping live terminals.
pub fn restart_core(paths: &term_core::paths::Paths, core_bin: &Path) -> Result<(), String> {
    run_core_command(paths, core_bin, &["server", "restart"])
}

fn run_core_command(paths: &term_core::paths::Paths, core_bin: &Path, args: &[&str]) -> Result<(), String> {
    let output = Command::new(core_bin)
        .args(args)
        .env("TERM_CORE_SOCKET", &paths.socket)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run {} {}: {error}", core_bin.display(), args.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if !stderr.trim().is_empty() { stderr.trim().to_string() } else { stdout.trim().to_string() };
    Err(format!("{} {} failed ({}): {detail}", core_bin.display(), args.join(" "), output.status))
}

#[cfg(test)]
mod terminal_meta_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn effective_cwd_prefers_foreground_then_launch_and_ignores_empty() {
        let foreground = TerminalMeta::from_json(&json!({
            "address": "t1",
            "cwd": "/launch",
            "foreground": {"cwd": " /current "}
        }));
        assert_eq!(foreground.foreground_cwd.as_deref(), Some("/current"));
        assert_eq!(foreground.effective_cwd(), Some("/current"));

        let launch = TerminalMeta::from_json(&json!({
            "address": "t2",
            "cwd": "/launch",
            "foreground": {"cwd": "  "}
        }));
        assert_eq!(launch.foreground_cwd, None);
        assert_eq!(launch.effective_cwd(), Some("/launch"));

        let empty = TerminalMeta::from_json(&json!({
            "address": "t3",
            "cwd": "",
            "foreground": {"cwd": ""}
        }));
        assert_eq!(empty.foreground_cwd, None);
        assert_eq!(empty.effective_cwd(), None);

        let missing = TerminalMeta::from_json(&json!({"address": "t4"}));
        assert_eq!(missing.foreground_cwd, None);
        assert_eq!(missing.effective_cwd(), None);
    }
}

#[cfg(test)]
mod core_bin_tests {
    use super::*;

    #[test]
    fn resolve_core_bin_prefers_explicit_then_env_then_sibling_over_path() {
        let root = std::env::temp_dir().join(format!("term-ui-core-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("term");
        let sibling = bin.join("term-core");
        std::fs::write(&sibling, b"").unwrap();

        assert_eq!(
            resolve_core_bin_with(None, None, Some(&exe)),
            sibling,
            "sibling term-core next to term wins over PATH"
        );
        let explicit = root.join("custom-core");
        assert_eq!(resolve_core_bin_with(Some(&explicit), Some(&sibling), Some(&exe)), explicit);
        let env_path = root.join("env-core");
        assert_eq!(resolve_core_bin_with(None, Some(&env_path), Some(&exe)), env_path);

        let missing = root.join("missing").join("term");
        assert_eq!(resolve_core_bin_with(None, None, Some(&missing)), PathBuf::from(core_binary_name()));
        assert!(is_stale_holder_error("no holder: holder build abc is not current for core build def"));
        assert!(!is_stale_holder_error("cannot connect"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
