use clap::Parser;
use crossterm::event::{self, Event};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;
use term_ui::app::App;
use term_ui::client::{TermCoreClient, connect_or_start_core, is_stale_holder_error, resolve_core_bin, restart_core};
use term_ui::config::Config;
use term_ui::jarvis::{JarvisBridge, JarvisConfig, normalize_server_url, read_token};
use term_ui::render::{RenderOutput, TerminalGuard, render};

#[derive(Parser, Debug)]
#[command(name = "term", version, about = "Multi-workspace, multi-tab, split-pane TUI for term-core")]
struct Cli {
    /// Herdr-compatible TOML config path (overrides TERM_CONFIG_PATH).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Explicit term-core binary for auto-start and recovery (overrides TERM_CORE_BIN).
    #[arg(long, value_name = "PATH")]
    core_bin: Option<PathBuf>,
    /// Explicit term-core socket path (overrides TERM_CORE_SOCKET).
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// Explicit term-core session name (overrides TERM_CORE_SESSION).
    #[arg(long, value_name = "NAME")]
    session: Option<String>,
    /// Start with the sidebar collapsed.
    #[arg(long)]
    no_sidebar: bool,
    /// Jarvis server URL (falls back to JARVIS_SERVER).
    #[arg(long, value_name = "URL")]
    jarvis_server: Option<String>,
    /// Path to Jarvis human.token file (falls back to JARVIS_TOKEN_FILE).
    #[arg(long, value_name = "PATH")]
    jarvis_token_file: Option<PathBuf>,
    /// Path to a PEM CA certificate for verifying a self-signed Jarvis server (falls back to JARVIS_CA_CERT).
    #[arg(long, value_name = "PATH")]
    jarvis_ca: Option<PathBuf>,
    /// Allow plain ws:// off loopback (falls back to JARVIS_ALLOW_INSECURE=1).
    #[arg(long)]
    jarvis_allow_insecure: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("term: {error}");
            ExitCode::FAILURE
        }
    }
}

fn format_rpc(error: term_core::rpc::RpcError) -> String {
    if error.hint.is_empty() {
        format!("{}: {}", error.kind, error.message)
    } else {
        format!("{}: {} ({})", error.kind, error.message, error.hint)
    }
}

fn env_allow_insecure() -> bool {
    std::env::var("JARVIS_ALLOW_INSECURE").is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"))
}

fn resolve_jarvis_config(cli: &Cli) -> Result<Option<JarvisConfig>, String> {
    let server = cli
        .jarvis_server
        .clone()
        .or_else(|| std::env::var("JARVIS_SERVER").ok())
        .map(|server| server.trim().to_string())
        .filter(|server| !server.is_empty());
    let Some(server) = server else {
        return Ok(None);
    };
    let token_file = cli.jarvis_token_file.clone().or_else(|| std::env::var_os("JARVIS_TOKEN_FILE").map(PathBuf::from));
    let Some(token_file) = token_file else {
        return Err(format!("Jarvis server {server} requires --jarvis-token-file or JARVIS_TOKEN_FILE"));
    };
    let token = read_token(&token_file)?;
    let ca_cert = cli.jarvis_ca.clone().or_else(|| std::env::var_os("JARVIS_CA_CERT").map(PathBuf::from));
    let allow_insecure = cli.jarvis_allow_insecure || env_allow_insecure();
    let server = normalize_server_url(&server, allow_insecure)?;
    Ok(Some(JarvisConfig { server, token, allow_insecure, ca_cert }))
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let jarvis_config = resolve_jarvis_config(&cli)?;
    let config = Config::load(cli.config.as_deref())?;
    if let Some(socket) = cli.socket {
        // SAFETY: this runs before any threads are spawned (or the terminal is touched).
        unsafe { std::env::set_var("TERM_CORE_SOCKET", socket) };
    }
    if let Some(session) = cli.session {
        // SAFETY: this runs before any threads are spawned (or the terminal is touched).
        unsafe { std::env::set_var("TERM_CORE_SESSION", session) };
    }
    let paths = term_core::paths::Paths::from_env().map_err(format_rpc)?;
    let core_bin = resolve_core_bin(cli.core_bin.as_deref());
    let size = crossterm::terminal::size().unwrap_or((120, 36));
    let mut recovered = false;
    let mut app = loop {
        let stream = match connect_or_start_core(&paths, &core_bin) {
            Ok(stream) => stream,
            Err(error) if !recovered && is_stale_holder_error(&error) => {
                restart_core(&paths, &core_bin)?;
                recovered = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        let (tx, rx) = mpsc::channel();
        let client = TermCoreClient::connect(stream, tx)?;
        match App::new_with_config(client, rx, cli.no_sidebar, size, config.clone(), cli.config.clone()) {
            Ok(app) => break app,
            Err(error) if !recovered && is_stale_holder_error(&error) => {
                restart_core(&paths, &core_bin)?;
                recovered = true;
                continue;
            }
            Err(error) => return Err(error),
        }
    };
    if let Some(config) = jarvis_config {
        let (jarvis_tx, jarvis_rx) = mpsc::channel();
        let bridge = JarvisBridge::start(config, jarvis_tx)?;
        app = app.with_jarvis(bridge, jarvis_rx);
    }
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))
        .map_err(|error| format!("cannot initialize terminal: {error}"))?;
    let result = event_loop(&mut terminal, &mut app);
    drop(terminal);
    drop(guard);
    app.detach();
    if let Some(error) = app.exit_error {
        return Err(error);
    }
    result
}

fn event_loop(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>, app: &mut App) -> Result<(), String> {
    while !app.should_quit {
        app.drain_events();
        app.drain_jarvis_events();
        app.tick();
        if app.dirty {
            let mut output = RenderOutput::default();
            let model = app.render_model();
            terminal
                .draw(|frame| {
                    output = render(frame, &model);
                })
                .map_err(|error| format!("draw failed: {error}"))?;
            app.last_render = output;
            app.dirty = false;
        }
        if app.should_quit {
            break;
        }
        if event::poll(Duration::from_millis(20)).map_err(|error| format!("poll failed: {error}"))? {
            match event::read().map_err(|error| format!("event read failed: {error}"))? {
                Event::Key(key) => {
                    if let Err(error) = app.handle_key(key) {
                        app.report_error(format!("error: {error}"));
                    }
                }
                Event::Mouse(mouse) => app.handle_mouse(mouse),
                Event::Paste(text) => {
                    app.handle_paste(text);
                    app.dirty = true;
                }
                Event::Resize(width, height) => app.handle_resize(width, height),
                _ => app.dirty = true,
            }
        }
    }
    Ok(())
}
