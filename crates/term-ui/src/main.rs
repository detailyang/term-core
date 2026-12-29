use clap::Parser;
use crossterm::event::{self, Event};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;
use term_ui::app::App;
use term_ui::bus::{BusBridge, BusConfig};
use term_ui::client::{TermCoreClient, connect_or_start_core, is_stale_holder_error, resolve_core_bin, restart_core};
use term_ui::config::Config;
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
    /// Local Bus Unix socket path for registering with a runner/broker (falls back to TERM_BUS_SOCKET).
    #[arg(long, value_name = "PATH")]
    bus: Option<PathBuf>,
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

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let bus_socket = cli
        .bus
        .clone()
        .or_else(|| std::env::var_os("TERM_BUS_SOCKET").map(PathBuf::from))
        .filter(|path| !path.as_os_str().is_empty());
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
    if let Some(socket) = bus_socket {
        let (bus_tx, bus_rx) = mpsc::channel();
        let bridge = BusBridge::start(BusConfig::new(socket), bus_tx)?;
        app = app.with_bus(bridge, bus_rx);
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
        app.drain_bus_events();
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
