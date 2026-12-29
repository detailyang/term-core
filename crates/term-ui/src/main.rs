use clap::Parser;
use crossterm::event::{self, Event};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;
use term_ui::app::App;
use term_ui::client::TermCoreClient;
use term_ui::render::{RenderOutput, TerminalGuard, render};

#[derive(Parser, Debug)]
#[command(name = "term-ui", version, about = "Multi-workspace, multi-tab, split-pane TUI for term-core")]
struct Cli {
    /// Explicit term-core socket path (overrides TERM_CORE_SOCKET).
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// Explicit term-core session name (overrides TERM_CORE_SESSION).
    #[arg(long, value_name = "NAME")]
    session: Option<String>,
    /// Start with the sidebar collapsed.
    #[arg(long)]
    no_sidebar: bool,
}

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(first) = args.first().and_then(|arg| arg.to_str()) {
        // The hidden helpers let term-core's own connect_or_start and holder
        // machinery launch this binary as a compatible core/holder when no
        // external term-core daemon is already listening.
        if first == "--hc-dump-login-env" && std::env::var_os("HC_LOGIN_CAPTURE").is_some() {
            return dump_login_environment();
        }
        if first == "serve" {
            term_core::client::remember_exe();
            term_core::platform::prepare_core();
            return match term_core::server::serve() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("term-ui serve: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        if first == "hold"
            && let Some(socket) = args.iter().position(|arg| arg == "--socket").and_then(|index| args.get(index + 1))
        {
            term_core::client::remember_exe();
            return match term_core::holder::run(PathBuf::from(socket)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("term-ui hold: {error}");
                    ExitCode::FAILURE
                }
            };
        }
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("term-ui: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dump_login_environment() -> ExitCode {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    let written = std::env::vars_os().try_for_each(|(key, value)| {
        stdout.write_all(key.as_encoded_bytes())?;
        stdout.write_all(b"=")?;
        stdout.write_all(value.as_encoded_bytes())?;
        stdout.write_all(b"\0")
    });
    if written.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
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
    if let Some(socket) = cli.socket {
        // SAFETY: this runs before any threads are spawned (or the terminal is touched).
        unsafe { std::env::set_var("TERM_CORE_SOCKET", socket) };
    }
    if let Some(session) = cli.session {
        // SAFETY: this runs before any threads are spawned (or the terminal is touched).
        unsafe { std::env::set_var("TERM_CORE_SESSION", session) };
    }
    let paths = term_core::paths::Paths::from_env().map_err(format_rpc)?;
    let stream = term_core::client::connect_or_start(&paths).map_err(format_rpc)?;
    let (tx, rx) = mpsc::channel();
    let client = TermCoreClient::connect(stream, tx)?;
    let size = crossterm::terminal::size().unwrap_or((120, 36));
    let mut app = App::new(client, rx, cli.no_sidebar, size)?;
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
                        app.status_message = Some(format!("error: {error}"));
                        app.dirty = true;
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
