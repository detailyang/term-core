use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use term_ui::App;
use term_ui::client::{CoreEvent, TermCoreClient};
use term_ui::config::Config;
use term_ui::layout::{Axis, LayoutState, Node, Tab, Workspace, workspace_name_for_cwd};

const LAYOUT_DOC: &str = "term.layout";

struct TestCore {
    root: PathBuf,
    socket: PathBuf,
    child: Option<Child>,
}

impl TestCore {
    fn start() -> TestCore {
        static N: AtomicU32 = AtomicU32::new(0);
        let bin = find_term_core_bin();
        let base = if Path::new("/var/tmp").is_dir() { PathBuf::from("/var/tmp") } else { std::env::temp_dir() };
        let root = base.join(format!("tu-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["run", "state", "config"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let socket = root.join("tc.sock");
        let stderr_log = std::fs::File::create(root.join("core-stderr.log")).unwrap();
        let mut command = Command::new(&bin);
        command
            .arg("serve")
            .current_dir(&root)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", &root)
            .env("SHELL", "/bin/sh")
            .env("TERM_CORE_SOCKET", &socket)
            .env("TERM_CORE_SESSION", "test")
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("HC_TEST_ISOLATED", "1")
            .env("HC_SETTLE_MS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr_log);
        let mut child = command.spawn().expect("spawn term-core serve");
        let start = Instant::now();
        loop {
            if term_core::platform::connect(&socket).is_ok() {
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let log = std::fs::read_to_string(root.join("core-stderr.log")).unwrap_or_default();
                panic!("term-core exited early ({status}): {log}");
            }
            assert!(start.elapsed() < Duration::from_secs(15), "term-core did not listen on {}", socket.display());
            std::thread::sleep(Duration::from_millis(20));
        }
        TestCore { root, socket, child: Some(child) }
    }

    fn connect(&self) -> (TermCoreClient, Receiver<CoreEvent>) {
        let (tx, rx) = mpsc::channel();
        let client = TermCoreClient::connect_socket(&self.socket, tx).expect("framed connect");
        (client, rx)
    }
}

impl Drop for TestCore {
    fn drop(&mut self) {
        if let Ok(stream) = term_core::platform::connect(&self.socket) {
            let _ = term_core::client::call(&stream, "server.stop", serde_json::json!({}));
        }
        if let Some(mut child) = self.child.take() {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        std::thread::sleep(Duration::from_millis(50));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn find_term_core_bin() -> PathBuf {
    if let Some(path) = std::env::var_os("TERM_CORE_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return path;
        }
    }
    if let Some(path) = option_env!("CARGO_BIN_EXE_term-core") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return path;
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        if parent.file_name().and_then(|name| name.to_str()) == Some("deps")
            && let Some(debug) = parent.parent()
        {
            candidates.push(debug.join("term-core"));
        }
        candidates.push(parent.join("term-core"));
    }
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
        candidates.push(PathBuf::from(target).join("debug/term-core"));
    }
    if let Some(manifest) = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2) {
        candidates.push(manifest.join("target/debug/term-core"));
    }
    for candidate in &candidates {
        if candidate.is_file() {
            return candidate.clone();
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("term-core");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!("term-core binary not found (checked {candidates:?}); run `cargo build -p term-core`");
}

fn drain_events(rx: &Receiver<CoreEvent>, channel: u32, output: &mut Vec<u8>) {
    while let Ok(event) = rx.try_recv() {
        if let CoreEvent::Output { channel: got, bytes } = event
            && got == channel
        {
            output.extend_from_slice(&bytes);
        }
    }
}

fn wait_for_output(rx: &Receiver<CoreEvent>, channel: u32, output: &mut Vec<u8>, needle: &str, what: &str) {
    let start = Instant::now();
    loop {
        drain_events(rx, channel, output);
        if String::from_utf8_lossy(output).contains(needle) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn live_core_workspaces_are_named_after_the_current_working_directory() {
    let core = TestCore::start();
    let (client, rx) = core.connect();
    let cwd = std::env::current_dir().ok().and_then(|path| path.to_str().map(str::to_string));
    let expected_name = workspace_name_for_cwd(cwd.as_deref());

    let mut app = App::new_with_config(client, rx, false, (120, 40), Config::default(), None).expect("app startup");
    assert_eq!(app.layout.workspaces.len(), 1);
    assert_eq!(app.layout.workspaces[0].name, expected_name);

    let key = |code, modifiers| KeyEvent::new(code, modifiers);
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::CONTROL)).expect("prefix");
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::NONE)).expect("open workspace picker");
    assert!(app.workspace_picker.is_some());
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE)).expect("new workspace");

    assert_eq!(app.layout.workspaces.len(), 2);
    assert_eq!(app.layout.workspaces[1].name, expected_name);
    assert_ne!(app.layout.workspaces[1].name, "ws 2");
    app.detach();
}

#[test]
fn live_core_multiplexed_attach_resize_doc_and_detach() {
    let core = TestCore::start();
    let (client, rx) = core.connect();
    client.subscribe_events().expect("events.subscribe");

    let cwd = core.root.display().to_string();
    let t1 = client.run_shell(Some(&cwd), 80, 24, false).expect("run t1");
    let t2 = client.run_shell(Some(&cwd), 80, 24, false).expect("run t2");
    assert_ne!(t1.address, t2.address);

    let labels = BTreeMap::from([("jarvis_session".to_string(), "sess_demo".to_string())]);
    let labeled = client.label_terminal(&t2.address, &labels).expect("label jarvis session");
    assert_eq!(labeled.jarvis_session(), Some("sess_demo"));

    let live = client.list_terminals().expect("list after run");
    assert!(live.iter().any(|terminal| terminal.address == t1.address && terminal.is_live()));
    assert!(
        live.iter().any(|terminal| terminal.address == t2.address && terminal.jarvis_session() == Some("sess_demo"))
    );

    let h1 = client.attach(&t1.address, 80, 24, 0).expect("attach t1");
    let h2 = client.attach(&t2.address, 80, 24, 0).expect("attach t2");
    assert_ne!(h1.channel, h2.channel);
    assert_eq!(h1.terminal.address, t1.address);
    assert_eq!(h2.terminal.address, t2.address);

    let mut out1 = Vec::new();
    let mut out2 = Vec::new();
    client.send_input(h1.channel, b"echo TERMUI_CHAN_ONE\r");
    wait_for_output(&rx, h1.channel, &mut out1, "TERMUI_CHAN_ONE", "output on channel one");

    client.send_input(h2.channel, b"echo TERMUI_CHAN_TWO\r");
    wait_for_output(&rx, h2.channel, &mut out2, "TERMUI_CHAN_TWO", "output on channel two");
    assert!(!String::from_utf8_lossy(&out1).contains("TERMUI_CHAN_TWO"), "channel one saw two's input");
    assert!(!String::from_utf8_lossy(&out2).contains("TERMUI_CHAN_ONE"), "channel two saw one's input");

    client.resize(h1.channel, 100, 30);
    let start = Instant::now();
    loop {
        let terminals = client.list_terminals().expect("list after resize");
        if terminals
            .iter()
            .any(|terminal| terminal.address == t1.address && terminal.cols == 100 && terminal.rows == 30)
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "resize did not reach the core");
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut layout = LayoutState::default();
    let mut main_tab = Tab::new("tab-main", "main", t1.address.clone());
    main_tab.root = Node::split(Axis::Vertical, 50, Node::pane(t1.address.clone()), Node::pane(t2.address.clone()));
    main_tab.focused = t1.address.clone();
    layout.workspaces.push(Workspace::new("ws-main", "main", main_tab));
    layout.workspaces.push(Workspace::new(
        "ws-jarvis",
        "Jarvis",
        Tab::new("tab-jarvis", "sess_demo", t2.address.clone()),
    ));
    layout.active_workspace = 1;
    layout.show_sidebar = true;

    let (_, version) = client.doc_get(LAYOUT_DOC).expect("doc.get initial");
    assert_eq!(version, 0);
    let value = serde_json::to_value(&layout).unwrap();
    let saved_version = client.doc_set(LAYOUT_DOC, value, version).expect("doc.set layout");
    assert_eq!(saved_version, 1);

    client.detach_channel(h1.channel);
    client.detach_channel(h2.channel);
    let still_live = client.list_terminals().expect("list after detach");
    assert!(still_live.iter().any(|terminal| terminal.address == t1.address && terminal.is_live()));
    assert!(still_live.iter().any(|terminal| terminal.address == t2.address && terminal.is_live()));
    client.close();
    drop(client);

    let (client2, _rx2) = core.connect();
    let (persisted, persisted_version) = client2.doc_get(LAYOUT_DOC).expect("doc.get after reconnect");
    assert_eq!(persisted_version, saved_version);
    let persisted: LayoutState = serde_json::from_value(persisted.expect("persisted layout")).unwrap();
    assert_eq!(persisted, layout);

    let live_after_reconnect = client2.list_terminals().expect("list after reconnect");
    assert_eq!(
        live_after_reconnect.iter().filter(|terminal| terminal.is_live()).count(),
        2,
        "detaching must leave both terminals running"
    );
    assert!(live_after_reconnect.iter().any(|terminal| terminal.address == t1.address && terminal.is_live()));
    assert!(live_after_reconnect.iter().any(|terminal| terminal.address == t2.address && terminal.is_live()));
    client2.close();
}
