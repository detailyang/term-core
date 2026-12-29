//! Jarvis Server `/v1/client` WebSocket bridge.
//!
//! One background thread owns a current-thread tokio runtime and keeps a
//! WebSocket connection to Jarvis, exposing non-blocking lock commands and
//! forwarding lock snapshots to the UI.

use futures_util::{SinkExt, StreamExt};
use http::{HeaderValue, Uri, header};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;
use tokio_websockets::{ClientBuilder, Connector, Message, WebSocketStream};

const RECONNECT_MIN: Duration = Duration::from_millis(500);
const RECONNECT_MAX: Duration = Duration::from_secs(10);
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(100);

/// The lock state of one Jarvis session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LockInfo {
    pub state: String,
    pub epoch: u64,
    pub holder: String,
    pub reason: String,
}

impl LockInfo {
    fn from_json(value: &Value) -> LockInfo {
        LockInfo {
            state: value.get("state").and_then(Value::as_str).unwrap_or("UNKNOWN").to_string(),
            epoch: value.get("epoch").and_then(Value::as_u64).unwrap_or(0),
            holder: value.get("holder").and_then(Value::as_str).unwrap_or_default().to_string(),
            reason: value.get("reason").and_then(Value::as_str).unwrap_or_default().to_string(),
        }
    }
}

/// Events emitted by the Jarvis bridge to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JarvisEvent {
    Connected(bool),
    Locks(HashMap<String, LockInfo>),
    Identity(String),
    LockUpdated { session_id: String, lock: LockInfo },
    Notice(String),
}

/// Connection settings for the Jarvis bridge.
#[derive(Clone, Debug)]
pub struct JarvisConfig {
    pub server: String,
    pub token: String,
    pub allow_insecure: bool,
    pub ca_cert: Option<PathBuf>,
}

/// Strip the `human:` namespace from a lock holder for display.
pub fn plain_holder(holder: &str) -> &str {
    holder.strip_prefix("human:").unwrap_or(holder)
}

/// Read and trim a Jarvis token file without ever exposing the token in errors.
pub fn read_token(path: &Path) -> Result<String, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read Jarvis token file {}: {error}", path.display()))?;
    let token = raw.trim().to_string();
    if token.is_empty() {
        return Err(format!("Jarvis token file {} is empty", path.display()));
    }
    Ok(token)
}

/// Load all PEM certificates from a Jarvis CA file.
pub fn load_ca_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let entries = CertificateDer::pem_file_iter(path)
        .map_err(|error| format!("cannot read Jarvis CA certificate {}: {error}", path.display()))?;
    let mut certs = Vec::new();
    for entry in entries {
        let cert =
            entry.map_err(|error| format!("invalid PEM in Jarvis CA certificate {}: {error}", path.display()))?;
        certs.push(cert);
    }
    if certs.is_empty() {
        return Err(format!("Jarvis CA certificate {} contains no certificates", path.display()));
    }
    Ok(certs)
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Validate and normalize a Jarvis server URL, enforcing TLS off loopback.
pub fn normalize_server_url(server: &str, allow_insecure: bool) -> Result<String, String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return Err("Jarvis server URL is empty".into());
    }
    let mut url = url::Url::parse(trimmed).map_err(|error| format!("invalid Jarvis server URL: {error}"))?;
    let scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => return Err(format!("Jarvis server URL must use wss:// or ws://, got {other}://")),
    };
    if url.scheme() != scheme {
        url.set_scheme(scheme).map_err(|_| "cannot normalize Jarvis server URL scheme".to_string())?;
    }
    let host = url.host_str().ok_or_else(|| "Jarvis server URL has no host".to_string())?.to_string();
    if scheme == "ws" && !is_loopback_host(&host) && !allow_insecure {
        return Err(format!("{trimmed}: use wss://, or set JARVIS_ALLOW_INSECURE=1 to send the token in clear text"));
    }
    Ok(url.to_string())
}

fn connection_url(config: &JarvisConfig) -> Result<String, String> {
    let base = normalize_server_url(&config.server, config.allow_insecure)?;
    Ok(format!("{}/v1/client", base.trim_end_matches('/')))
}

#[derive(Debug)]
enum Command {
    Takeover { session_id: String, force: bool },
    Release { session_id: String },
    Refresh,
}

/// Non-blocking handle to the Jarvis background connection.
pub struct JarvisBridge {
    commands: Option<UnboundedSender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl JarvisBridge {
    /// Start the background Jarvis connection task.
    pub fn start(config: JarvisConfig, tx: Sender<JarvisEvent>) -> Result<Self, String> {
        connection_url(&config)?;
        if config.token.trim().is_empty() {
            return Err("Jarvis token is empty".into());
        }
        if let Some(ca_cert) = config.ca_cert.as_deref() {
            load_ca_certs(ca_cert)?;
        }
        let (commands, command_rx) = unbounded_channel();
        let thread = std::thread::Builder::new()
            .name("term-ui-jarvis".into())
            .spawn(move || bridge_main(config, tx, command_rx))
            .map_err(|error| format!("cannot start Jarvis thread: {error}"))?;
        Ok(JarvisBridge { commands: Some(commands), thread: Some(thread) })
    }

    pub fn takeover(&self, session_id: String, force: bool) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::Takeover { session_id, force });
        }
    }

    pub fn release(&self, session_id: String) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::Release { session_id });
        }
    }

    pub fn refresh(&self) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::Refresh);
        }
    }
}

impl Drop for JarvisBridge {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn bridge_main(config: JarvisConfig, tx: Sender<JarvisEvent>, mut commands: UnboundedReceiver<Command>) {
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = tx.send(JarvisEvent::Notice(format!("Jarvis runtime error: {error}")));
            return;
        }
    };
    runtime.block_on(async move {
        let mut locks: HashMap<String, LockInfo> = HashMap::new();
        let mut backoff = RECONNECT_MIN;
        let mut last_error: Option<String> = None;
        loop {
            let outcome = connected_loop(&config, &tx, &mut commands, &mut locks).await;
            match outcome {
                ConnectionOutcome::Shutdown => break,
                ConnectionOutcome::Lost { had_connection, error } => {
                    if had_connection {
                        let _ = tx.send(JarvisEvent::Connected(false));
                        backoff = RECONNECT_MIN;
                    }
                    match error {
                        Some(error) if last_error.as_deref() != Some(error.as_str()) => {
                            let _ = tx.send(JarvisEvent::Notice(format!("Jarvis: {error}")));
                            last_error = Some(error);
                        }
                        Some(error) => last_error = Some(error),
                        None if had_connection => last_error = None,
                        None => {}
                    }
                    let sleep = tokio::time::sleep(backoff);
                    tokio::pin!(sleep);
                    let mut shutdown = false;
                    loop {
                        tokio::select! {
                            _ = &mut sleep => break,
                            command = commands.recv() => match command {
                                None => {
                                    shutdown = true;
                                    break;
                                }
                                Some(command) => handle_offline_command(command, &tx),
                            }
                        }
                    }
                    if shutdown {
                        break;
                    }
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
            }
        }
    });
}

fn handle_offline_command(command: Command, tx: &Sender<JarvisEvent>) {
    match command {
        Command::Takeover { .. } | Command::Release { .. } => {
            let _ = tx.send(JarvisEvent::Notice("Jarvis offline".into()));
        }
        Command::Refresh => {}
    }
}

#[derive(Clone, Debug)]
enum Pending {
    List,
    Subscribe,
    Takeover { session_id: String },
    Release { session_id: String },
}

enum ConnectionOutcome {
    Shutdown,
    Lost { had_connection: bool, error: Option<String> },
}

type JarvisWs = WebSocketStream<tokio_websockets::MaybeTlsStream<tokio::net::TcpStream>>;
type JarvisSink = futures_util::stream::SplitSink<JarvisWs, Message>;

async fn connected_loop(
    config: &JarvisConfig,
    tx: &Sender<JarvisEvent>,
    commands: &mut UnboundedReceiver<Command>,
    locks: &mut HashMap<String, LockInfo>,
) -> ConnectionOutcome {
    let mut dial_future = Box::pin(dial(config));
    let dialed = loop {
        tokio::select! {
            result = &mut dial_future => break result,
            command = commands.recv() => match command {
                None => return ConnectionOutcome::Shutdown,
                Some(command) => handle_offline_command(command, tx),
            }
        }
    };
    let ws = match dialed {
        Ok(ws) => ws,
        Err(error) => return ConnectionOutcome::Lost { had_connection: false, error: Some(error) },
    };
    let _ = tx.send(JarvisEvent::Connected(true));
    let (mut sink, mut source) = ws.split();
    let mut next_id = 1u64;
    let mut pending: HashMap<String, Pending> = HashMap::new();
    let mut refresh_deadline: Option<Instant> = None;

    if let Err(error) =
        send_request(&mut sink, &mut next_id, &mut pending, Pending::List, "session.list", None, json!({})).await
    {
        return ConnectionOutcome::Lost { had_connection: true, error: Some(error) };
    }
    if let Err(error) = send_request(
        &mut sink,
        &mut next_id,
        &mut pending,
        Pending::Subscribe,
        "events.subscribe",
        None,
        json!({"after_seq": -1}),
    )
    .await
    {
        return ConnectionOutcome::Lost { had_connection: true, error: Some(error) };
    }

    loop {
        let deadline = refresh_deadline;
        let refresh = async move {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            message = source.next() => {
                let Some(message) = message else {
                    return ConnectionOutcome::Lost { had_connection: true, error: None };
                };
                match message {
                    Ok(message) => {
                        if message.is_close() {
                            return ConnectionOutcome::Lost { had_connection: true, error: None };
                        }
                        if let Some(text) = message.as_text() {
                            handle_server_text(text, tx, locks, &mut pending, &mut refresh_deadline);
                        }
                    }
                    Err(error) => {
                        return ConnectionOutcome::Lost { had_connection: true, error: Some(error.to_string()) };
                    }
                }
            }
            command = commands.recv() => {
                match command {
                    None => return ConnectionOutcome::Shutdown,
                    Some(Command::Takeover { session_id, force }) => {
                        if let Err(error) = send_request(
                            &mut sink,
                            &mut next_id,
                            &mut pending,
                            Pending::Takeover { session_id: session_id.clone() },
                            "session.takeover",
                            Some(&session_id),
                            json!({"force": force}),
                        ).await {
                            return ConnectionOutcome::Lost { had_connection: true, error: Some(error) };
                        }
                    }
                    Some(Command::Release { session_id }) => {
                        if let Err(error) = send_request(
                            &mut sink,
                            &mut next_id,
                            &mut pending,
                            Pending::Release { session_id: session_id.clone() },
                            "session.release",
                            Some(&session_id),
                            json!({}),
                        ).await {
                            return ConnectionOutcome::Lost { had_connection: true, error: Some(error) };
                        }
                    }
                    Some(Command::Refresh) => {
                        refresh_deadline = None;
                        if let Err(error) = send_request(
                            &mut sink,
                            &mut next_id,
                            &mut pending,
                            Pending::List,
                            "session.list",
                            None,
                            json!({}),
                        ).await {
                            return ConnectionOutcome::Lost { had_connection: true, error: Some(error) };
                        }
                    }
                }
            }
            _ = refresh => {
                refresh_deadline = None;
                if let Err(error) = send_request(
                    &mut sink,
                    &mut next_id,
                    &mut pending,
                    Pending::List,
                    "session.list",
                    None,
                    json!({}),
                ).await {
                    return ConnectionOutcome::Lost { had_connection: true, error: Some(error) };
                }
            }
        }
    }
}

async fn send_request(
    sink: &mut JarvisSink,
    next_id: &mut u64,
    pending: &mut HashMap<String, Pending>,
    kind: Pending,
    method: &str,
    target: Option<&str>,
    payload: Value,
) -> Result<(), String> {
    let id = next_id.to_string();
    *next_id += 1;
    let envelope = match target {
        Some(session_id) => json!({
            "version": 1,
            "id": id,
            "kind": "request",
            "method": method,
            "target": {"session_id": session_id},
            "payload": payload,
        }),
        None => json!({
            "version": 1,
            "id": id,
            "kind": "request",
            "method": method,
            "payload": payload,
        }),
    };
    let text = serde_json::to_string(&envelope).map_err(|error| format!("cannot encode Jarvis request: {error}"))?;
    sink.send(Message::text(text)).await.map_err(|error| format!("send failed: {error}"))?;
    pending.insert(id, kind);
    Ok(())
}

fn handle_server_text(
    text: &str,
    tx: &Sender<JarvisEvent>,
    locks: &mut HashMap<String, LockInfo>,
    pending: &mut HashMap<String, Pending>,
    refresh_deadline: &mut Option<Instant>,
) {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return;
    };
    match value.get("kind").and_then(Value::as_str) {
        Some("response") => handle_response(&value, tx, locks, pending, refresh_deadline),
        Some("event") => schedule_refresh(refresh_deadline),
        _ => {}
    }
}

fn schedule_refresh(refresh_deadline: &mut Option<Instant>) {
    if refresh_deadline.is_none() {
        *refresh_deadline = Some(Instant::now() + REFRESH_DEBOUNCE);
    }
}

fn handle_response(
    value: &Value,
    tx: &Sender<JarvisEvent>,
    locks: &mut HashMap<String, LockInfo>,
    pending: &mut HashMap<String, Pending>,
    refresh_deadline: &mut Option<Instant>,
) {
    let Some(id) =
        value.get("id").and_then(|id| id.as_str().map(str::to_string).or_else(|| id.as_u64().map(|id| id.to_string())))
    else {
        return;
    };
    let Some(kind) = pending.remove(&id) else {
        return;
    };
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        handle_response_error(kind, error, tx, locks, refresh_deadline);
        return;
    }
    let payload = value.get("payload").cloned().unwrap_or_else(|| json!({}));
    match kind {
        Pending::List => {
            let mut map = HashMap::new();
            if let Some(sessions) = payload.get("sessions").and_then(Value::as_array) {
                for session in sessions {
                    let Some(session_id) = session.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let lock = session
                        .get("lock")
                        .map(LockInfo::from_json)
                        .unwrap_or_else(|| LockInfo { state: "UNKNOWN".into(), ..Default::default() });
                    map.insert(session_id.to_string(), lock);
                }
            }
            *locks = map.clone();
            let _ = tx.send(JarvisEvent::Locks(map));
        }
        Pending::Subscribe => {}
        Pending::Takeover { session_id } => {
            if let Some(lock_value) = payload.get("lock") {
                let lock = LockInfo::from_json(lock_value);
                locks.insert(session_id.clone(), lock.clone());
                let holder = lock.holder.clone();
                let _ = tx.send(JarvisEvent::LockUpdated { session_id, lock });
                if !holder.is_empty() {
                    let _ = tx.send(JarvisEvent::Identity(holder));
                }
            }
        }
        Pending::Release { session_id } => {
            if let Some(lock_value) = payload.get("lock") {
                let lock = LockInfo::from_json(lock_value);
                locks.insert(session_id.clone(), lock.clone());
                let _ = tx.send(JarvisEvent::LockUpdated { session_id, lock });
            }
        }
    }
}

fn handle_response_error(
    kind: Pending,
    error: &Value,
    tx: &Sender<JarvisEvent>,
    locks: &HashMap<String, LockInfo>,
    refresh_deadline: &mut Option<Instant>,
) {
    let status = error.get("status").and_then(Value::as_u64).unwrap_or(0);
    let code = error.get("code").and_then(Value::as_str).unwrap_or("");
    let raw_message = error.get("message").and_then(Value::as_str).unwrap_or("");
    let message = if raw_message.is_empty() { code } else { raw_message };
    match kind {
        Pending::Takeover { session_id } => {
            if status == 409 || code == "locked" {
                let holder = locks
                    .get(&session_id)
                    .map(|lock| lock.holder.as_str())
                    .filter(|holder| !holder.is_empty())
                    .map(str::to_string)
                    .or_else(|| message.strip_prefix("session is held by ").map(str::to_string))
                    .unwrap_or_else(|| message.to_string());
                let notice = format!("Locked by {holder} — press ^B T to force takeover");
                let _ = tx.send(JarvisEvent::Notice(notice));
                schedule_refresh(refresh_deadline);
            } else {
                let _ = tx.send(JarvisEvent::Notice(format!("Jarvis takeover failed: {message}")));
            }
        }
        Pending::Release { .. } => {
            let _ = tx.send(JarvisEvent::Notice(format!("Jarvis release failed: {message}")));
        }
        Pending::List => {
            let _ = tx.send(JarvisEvent::Notice(format!("Jarvis refresh failed: {message}")));
        }
        Pending::Subscribe => {
            let _ = tx.send(JarvisEvent::Notice(format!("Jarvis subscribe failed: {message}")));
        }
    }
}

fn build_tls_connector(ca_cert: Option<&Path>) -> Result<Connector, String> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for certificate in native.certs {
        let _ = roots.add(certificate);
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = ca_cert {
        let mut added = 0usize;
        for cert in load_ca_certs(path)? {
            if roots.add(cert).is_ok() {
                added += 1;
            }
        }
        if added == 0 {
            return Err(format!("Jarvis CA certificate {} contains no usable certificates", path.display()));
        }
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("TLS configuration failed: {error}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    Ok(Connector::Rustls(connector))
}

async fn dial(config: &JarvisConfig) -> Result<JarvisWs, String> {
    let connection_url = connection_url(config)?;
    let uri = Uri::from_str(&connection_url).map_err(|error| format!("invalid Jarvis URL: {error}"))?;
    let authorization =
        HeaderValue::from_str(&format!("Bearer {}", config.token)).map_err(|_| "invalid Jarvis token".to_string())?;
    let connector =
        if uri.scheme_str() == Some("wss") { Some(build_tls_connector(config.ca_cert.as_deref())?) } else { None };
    let mut builder = ClientBuilder::from_uri(uri)
        .add_header(header::AUTHORIZATION, authorization)
        .map_err(|error| format!("cannot build Jarvis request: {error}"))?;
    if let Some(connector) = connector.as_ref() {
        builder = builder.connector(connector);
    }
    let (ws, _) = builder.connect().await.map_err(|error| format!("connection failed: {error}"))?;
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_url_validation_enforces_tls_off_loopback() {
        assert!(normalize_server_url("ws://jarvis.example.com", false).is_err());
        assert!(normalize_server_url("http://jarvis.example.com", false).is_err());
        assert!(normalize_server_url("ws://jarvis.example.com", true).is_ok());
        assert!(normalize_server_url("ws://localhost:8080", false).is_ok());
        assert!(normalize_server_url("ws://127.0.0.1:8080", false).is_ok());
        assert!(normalize_server_url("ws://127.0.0.2:8080", false).is_ok());
        assert!(normalize_server_url("ws://[::1]:8080", false).is_ok());
        assert!(normalize_server_url("wss://jarvis.example.com", false).is_ok());
        assert!(normalize_server_url("https://jarvis.example.com", false).is_ok());
        assert!(normalize_server_url("ftp://jarvis.example.com", false).is_err());
        let normalized = normalize_server_url("http://127.0.0.1:3000", false).unwrap();
        assert!(normalized.starts_with("ws://127.0.0.1:3000"), "{normalized}");
        let normalized = normalize_server_url("https://jarvis.example.com", false).unwrap();
        assert!(normalized.starts_with("wss://jarvis.example.com"), "{normalized}");
        let config = JarvisConfig {
            server: "ws://127.0.0.1:3000/".into(),
            token: "secret".into(),
            allow_insecure: false,
            ca_cert: None,
        };
        assert_eq!(connection_url(&config).unwrap(), "ws://127.0.0.1:3000/v1/client");
    }

    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\n\
MIIBhjCCAS2gAwIBAgIUaAIIQtJPydzNSBrVLzOZFUCQYEYwCgYIKoZIzj0EAwIw\n\
GTEXMBUGA1UEAwwOamFydmlzLXRlc3QtY2EwHhcNMjYxMjI5MTY0NTA3WhcNMzYx\n\
MjI2MTY0NTA3WjAZMRcwFQYDVQQDDA5qYXJ2aXMtdGVzdC1jYTBZMBMGByqGSM49\n\
AgEGCCqGSM49AwEHA0IABLIOgDMFklnQbrhDDRpKPChN/k+Fs2tYdj2bJ7LBC8Ou\n\
Hla9ZJRGHvE3Bwd9Zew3KONkxSYI74/hDIsBGk4qeRmjUzBRMB0GA1UdDgQWBBTT\n\
a1AJ1CfDE0e1x+Zo5KlO4GwlbDAfBgNVHSMEGDAWgBTTa1AJ1CfDE0e1x+Zo5KlO\n\
4GwlbDAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0cAMEQCIENP2eGUkQV9\n\
VcfSYss2wuGZVdSXQt6tlzrb6gEAc0TTAiBu4h6osu6hZzxoTgB/s6ekDDTEU7WH\n\
5d7oSE2lnPRgiA==\n\
-----END CERTIFICATE-----\n";

    fn jarvis_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("term-ui-jarvis-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_ca_certs_rejects_missing_file() {
        let path = std::env::temp_dir().join(format!("term-ui-jarvis-missing-{}.pem", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let error = load_ca_certs(&path).unwrap_err();
        assert!(error.contains("cannot read Jarvis CA certificate"), "{error}");
    }

    #[test]
    fn load_ca_certs_rejects_empty_garbage_and_invalid_pem() {
        let dir = jarvis_test_dir("invalid-ca");
        let empty = dir.join("empty.pem");
        std::fs::write(&empty, "").unwrap();
        let error = load_ca_certs(&empty).unwrap_err();
        assert!(error.contains("contains no certificates"), "{error}");

        let garbage = dir.join("garbage.pem");
        std::fs::write(&garbage, "not a pem certificate\n").unwrap();
        let error = load_ca_certs(&garbage).unwrap_err();
        assert!(error.contains("contains no certificates"), "{error}");

        let invalid = dir.join("invalid.pem");
        std::fs::write(&invalid, "-----BEGIN CERTIFICATE-----\n!!!not-base64!!!\n-----END CERTIFICATE-----\n").unwrap();
        let error = load_ca_certs(&invalid).unwrap_err();
        assert!(error.contains("invalid PEM in Jarvis CA certificate"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_ca_certs_reads_valid_pem_certificates() {
        let dir = jarvis_test_dir("valid-ca");
        let path = dir.join("ca.pem");
        std::fs::write(&path, format!("{TEST_CA_PEM}{TEST_CA_PEM}")).unwrap();
        let certs = load_ca_certs(&path).unwrap();
        assert_eq!(certs.len(), 2);
        assert!(!certs[0].is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn start_rejects_invalid_ca_cert() {
        let path = std::env::temp_dir().join(format!("term-ui-jarvis-start-missing-{}.pem", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let config = JarvisConfig {
            server: "wss://jarvis.example.com".into(),
            token: "secret".into(),
            allow_insecure: false,
            ca_cert: Some(path),
        };
        let (tx, _rx) = std::sync::mpsc::channel();
        let error = match JarvisBridge::start(config, tx) {
            Ok(_) => panic!("expected start to reject missing CA certificate"),
            Err(error) => error,
        };
        assert!(error.contains("cannot read Jarvis CA certificate"), "{error}");
    }
}
