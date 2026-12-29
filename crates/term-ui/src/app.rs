//! UI application state, core-event handling and keybindings.

use crate::client::{CoreEvent, TermCoreClient, TerminalMeta};
use crate::config::{Config, expand_command};
use crate::input::{KeyAction, encode_key, encode_paste, is_release};
use crate::jarvis::{JarvisBridge, JarvisEvent, LockInfo};
use crate::layout::{Axis, Direction, LayoutState, Tab, Workspace, pane_rects, pane_rects_with_gaps};
use crate::render::{PaneState, RenderModel, RenderOutput, ScreenAreas, pane_content_rect_for, screen_areas_with};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

pub const LAYOUT_DOC: &str = "term.layout";
const NOTICE_TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputLockAction {
    Allow,
    AutoTakeover,
    BlockedByOther(String),
}

/// Decide what a human keystroke should do against a Jarvis session lock.
pub fn on_jarvis_input_decision(lock: Option<&LockInfo>, me: Option<&str>, inflight: bool) -> InputLockAction {
    let Some(lock) = lock else {
        return InputLockAction::Allow;
    };
    match lock.state.as_str() {
        "ASSISTANT_DRIVEN" | "WAITING_HUMAN" | "RE_OBSERVING" => {
            if inflight {
                InputLockAction::Allow
            } else {
                InputLockAction::AutoTakeover
            }
        }
        "HUMAN_LOCKED" => match me {
            Some(me) if lock.holder == me => InputLockAction::Allow,
            Some(_) => InputLockAction::BlockedByOther(lock.holder.clone()),
            None if inflight => InputLockAction::Allow,
            None => InputLockAction::AutoTakeover,
        },
        _ => InputLockAction::Allow,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspacePickerState {
    pub selected: usize,
}

/// Move a workspace picker selection by `delta`, wrapping around `count` entries.
pub fn picker_step(selected: usize, count: usize, delta: isize) -> usize {
    if count == 0 {
        return 0;
    }
    let current = selected.min(count - 1) as isize;
    (current + delta).rem_euclid(count as isize) as usize
}

/// Toggling zoom only has an effect when there is an active tab.
pub fn toggle_zoom_flag(zoomed: bool, has_active_tab: bool) -> bool {
    has_active_tab && !zoomed
}

pub struct App {
    client: TermCoreClient,
    events: Receiver<CoreEvent>,
    pub config: Config,
    config_path: Option<PathBuf>,
    pub layout: LayoutState,
    pub zoomed: bool,
    pub workspace_picker: Option<WorkspacePickerState>,
    pub terminals: HashMap<String, TerminalMeta>,
    pub channels: HashMap<String, u32>,
    pub panes: HashMap<u32, PaneState>,
    pub prefix: bool,
    pub show_help: bool,
    pub status_message: Option<String>,
    pub should_quit: bool,
    pub detaching: bool,
    pub exit_error: Option<String>,
    pub dirty: bool,
    pub last_render: RenderOutput,
    pub jarvis: Option<JarvisBridge>,
    jarvis_events: Option<Receiver<JarvisEvent>>,
    pub jarvis_connected: bool,
    pub jarvis_me: Option<String>,
    pub jarvis_locks: HashMap<String, LockInfo>,
    pub takeover_inflight: HashSet<String>,
    pub notice: Option<(String, Instant)>,
    layout_dirty: bool,
    layout_version: u64,
    screen_size: (u16, u16),
    focused_channel: Option<u32>,
    requested_sizes: HashMap<u32, (u16, u16)>,
}

impl App {
    pub fn new(
        client: TermCoreClient,
        events: Receiver<CoreEvent>,
        no_sidebar: bool,
        screen_size: (u16, u16),
    ) -> Result<App, String> {
        Self::new_with_config(client, events, no_sidebar, screen_size, Config::default(), None)
    }

    pub fn new_with_config(
        client: TermCoreClient,
        events: Receiver<CoreEvent>,
        no_sidebar: bool,
        screen_size: (u16, u16),
        config: Config,
        config_path: Option<PathBuf>,
    ) -> Result<App, String> {
        let mut app = App {
            client,
            events,
            config,
            config_path,
            layout: LayoutState::default(),
            zoomed: false,
            workspace_picker: None,
            terminals: HashMap::new(),
            channels: HashMap::new(),
            panes: HashMap::new(),
            prefix: false,
            show_help: false,
            status_message: None,
            should_quit: false,
            detaching: false,
            exit_error: None,
            dirty: true,
            last_render: RenderOutput::default(),
            jarvis: None,
            jarvis_events: None,
            jarvis_connected: false,
            jarvis_me: None,
            jarvis_locks: HashMap::new(),
            takeover_inflight: HashSet::new(),
            notice: None,
            layout_dirty: false,
            layout_version: 0,
            screen_size: (screen_size.0.max(1), screen_size.1.max(1)),
            focused_channel: None,
            requested_sizes: HashMap::new(),
        };
        app.startup(no_sidebar)?;
        Ok(app)
    }

    pub fn with_jarvis(mut self, bridge: JarvisBridge, events: Receiver<JarvisEvent>) -> Self {
        self.jarvis = Some(bridge);
        self.jarvis_events = Some(events);
        self.jarvis_connected = false;
        self.dirty = true;
        self
    }

    pub fn jarvis_session_for(&self, terminal_addr: &str) -> Option<&str> {
        self.terminals
            .get(terminal_addr)
            .and_then(|meta| meta.labels.get("jarvis_session"))
            .map(String::as_str)
            .filter(|session| !session.is_empty())
    }

    fn focused_jarvis_session(&self) -> Option<String> {
        let terminal = self.layout.focused_terminal()?;
        self.jarvis_session_for(terminal).map(str::to_string)
    }

    fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
        self.dirty = true;
    }

    fn jarvis_input_allowed(&mut self, channel: u32) -> bool {
        if self.jarvis.is_none() {
            return true;
        }
        let Some(terminal) = self.channels.iter().find_map(|(terminal, &ch)| (ch == channel).then(|| terminal.clone()))
        else {
            return true;
        };
        let Some(session_id) = self.jarvis_session_for(&terminal).map(str::to_string) else {
            return true;
        };
        let lock = self.jarvis_locks.get(&session_id).cloned();
        let inflight = self.takeover_inflight.contains(&session_id);
        match on_jarvis_input_decision(lock.as_ref(), self.jarvis_me.as_deref(), inflight) {
            InputLockAction::Allow => true,
            InputLockAction::AutoTakeover => {
                if let Some(bridge) = &self.jarvis {
                    bridge.takeover(session_id.clone(), false);
                }
                self.takeover_inflight.insert(session_id);
                self.set_notice("Taking over from assistant…");
                true
            }
            InputLockAction::BlockedByOther(holder) => {
                self.set_notice(format!("Locked by {holder} — press ^B T to force takeover"));
                false
            }
        }
    }

    fn jarvis_takeover(&mut self) {
        let Some(session_id) = self.focused_jarvis_session() else {
            return;
        };
        let lock = self.jarvis_locks.get(&session_id);
        let force = lock.is_some_and(|lock| {
            lock.state == "HUMAN_LOCKED" && self.jarvis_me.as_deref() != Some(lock.holder.as_str())
        });
        if let Some(bridge) = &self.jarvis {
            bridge.takeover(session_id.clone(), force);
            self.takeover_inflight.insert(session_id);
            self.set_notice(if force { "Forcing takeover…" } else { "Taking over…" });
        }
    }

    fn jarvis_release(&mut self) {
        let Some(session_id) = self.focused_jarvis_session() else {
            return;
        };
        if let Some(bridge) = &self.jarvis {
            bridge.release(session_id.clone());
            self.takeover_inflight.remove(&session_id);
            self.set_notice("Handed back to assistant");
        }
    }

    /// Drain pending Jarvis bridge events and apply them.
    pub fn drain_jarvis_events(&mut self) -> bool {
        let Some(rx) = &self.jarvis_events else {
            return false;
        };
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        let any = !events.is_empty();
        for event in events {
            self.handle_jarvis_event(event);
        }
        any
    }

    fn handle_jarvis_event(&mut self, event: JarvisEvent) {
        self.dirty = true;
        match event {
            JarvisEvent::Connected(connected) => {
                self.jarvis_connected = connected;
                if !connected {
                    self.takeover_inflight.clear();
                }
            }
            JarvisEvent::Locks(locks) => {
                self.jarvis_locks = locks;
                let keep: HashSet<String> = self
                    .takeover_inflight
                    .iter()
                    .filter(|session_id| {
                        self.jarvis_locks.get(*session_id).is_some_and(|lock| {
                            matches!(lock.state.as_str(), "ASSISTANT_DRIVEN" | "WAITING_HUMAN" | "RE_OBSERVING")
                        })
                    })
                    .cloned()
                    .collect();
                self.takeover_inflight = keep;
            }
            JarvisEvent::Identity(identity) => {
                self.jarvis_me = Some(identity);
            }
            JarvisEvent::LockUpdated { session_id, lock } => {
                self.jarvis_locks.insert(session_id.clone(), lock);
                self.takeover_inflight.remove(&session_id);
            }
            JarvisEvent::Notice(message) => {
                if message.starts_with("Locked by ") {
                    self.takeover_inflight.clear();
                }
                self.notice = Some((message, Instant::now()));
            }
        }
    }

    /// Expire the transient status-bar notice after its display window.
    pub fn tick(&mut self) {
        if let Some((_, at)) = &self.notice
            && at.elapsed() >= NOTICE_TTL
        {
            self.notice = None;
            self.dirty = true;
        }
    }

    fn startup(&mut self, no_sidebar: bool) -> Result<(), String> {
        self.client.subscribe_events()?;
        let (value, version) = self.client.doc_get(LAYOUT_DOC)?;
        let persisted = value.is_some();
        let mut layout: LayoutState = value.and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
        let sidebar_before = layout.show_sidebar;
        if no_sidebar {
            layout.show_sidebar = false;
        }
        self.layout = layout;
        self.layout_version = version;
        let mut changed = !persisted || sidebar_before != self.layout.show_sidebar;

        let live = self.client.list_terminals()?;
        self.terminals = live.iter().cloned().map(|meta| (meta.address.clone(), meta)).collect();
        changed |= self.layout.reconcile(&live);
        if live.iter().filter(|meta| meta.is_live()).count() == 0 {
            let (cols, rows) = self.default_shell_size();
            let meta = self.client.run_shell(None, cols, rows, false)?;
            self.terminals.insert(meta.address.clone(), meta.clone());
            changed |= self.layout.reconcile(std::slice::from_ref(&meta));
        }
        self.layout_dirty = changed;
        self.sync_attachments()?;
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    fn screen_areas(&self) -> ScreenAreas {
        let area = Rect::new(0, 0, self.screen_size.0, self.screen_size.1);
        let tab_count = self.layout.active_workspace().map(|workspace| workspace.tabs.len()).unwrap_or(0);
        screen_areas_with(area, self.layout.show_sidebar, &self.config, tab_count)
    }

    fn active_pane_rects(&self, area: Rect) -> Vec<(String, Rect)> {
        let Some(tab) = self.layout.active_tab() else {
            return Vec::new();
        };
        if self.zoomed {
            let focused_exists = pane_rects(&tab.root, area).iter().any(|(terminal, _)| *terminal == tab.focused);
            if focused_exists {
                return vec![(tab.focused.clone(), area)];
            }
        }
        let borderless = self.config.ui.borderless();
        pane_rects_with_gaps(&tab.root, area, borderless)
    }

    fn sync_or_status(&mut self) {
        if let Err(error) = self.sync_attachments() {
            self.status_message = Some(format!("attach: {error}"));
        }
    }

    fn default_shell_size(&self) -> (u16, u16) {
        let areas = self.screen_areas();
        let rects = self.active_pane_rects(areas.panes);
        let pane = self
            .layout
            .active_tab()
            .and_then(|tab| rects.iter().find(|(terminal, _)| *terminal == tab.focused).map(|(_, rect)| *rect))
            .unwrap_or(areas.panes);
        let content = pane_content_rect_for(pane, &self.config);
        (content.width.max(20), content.height.max(5))
    }

    fn create_shell(&mut self) -> Result<TerminalMeta, String> {
        let (cols, rows) = self.default_shell_size();
        let argv = self.config.terminal.shell_argv();
        let meta = self.client.run_shell_with_argv(None, argv.as_deref(), cols, rows, false)?;
        self.terminals.insert(meta.address.clone(), meta.clone());
        Ok(meta)
    }

    fn sync_attachments(&mut self) -> Result<(), String> {
        let areas = self.screen_areas();
        let rects = self.active_pane_rects(areas.panes);
        let mut desired: Vec<(String, (u16, u16))> = Vec::new();
        for (terminal, rect) in &rects {
            let content = pane_content_rect_for(*rect, &self.config);
            desired.push((terminal.clone(), (content.width.max(1), content.height.max(1))));
        }
        let stale: Vec<(String, u32)> = self
            .channels
            .iter()
            .filter(|(terminal, _)| !desired.iter().any(|(visible, _)| visible == *terminal))
            .map(|(terminal, channel)| (terminal.clone(), *channel))
            .collect();
        for (terminal, channel) in stale {
            self.client.detach_channel(channel);
            self.channels.remove(&terminal);
            self.panes.remove(&channel);
            self.requested_sizes.remove(&channel);
            if self.focused_channel == Some(channel) {
                self.focused_channel = None;
            }
        }
        for (terminal, (cols, rows)) in desired {
            if let Some(&channel) = self.channels.get(&terminal) {
                if self.requested_sizes.get(&channel).copied() != Some((cols, rows)) {
                    self.client.resize(channel, cols, rows);
                    self.requested_sizes.insert(channel, (cols, rows));
                    if let Some(pane) = self.panes.get_mut(&channel) {
                        pane.resize(cols, rows);
                    }
                    self.dirty = true;
                }
            } else {
                match self.client.attach(&terminal, cols, rows, 0) {
                    Ok(handle) => {
                        let channel = handle.channel;
                        let mut meta = handle.terminal;
                        if meta.address.is_empty() {
                            meta.address = terminal.clone();
                        }
                        self.terminals.insert(terminal.clone(), meta);
                        self.channels.insert(terminal, channel);
                        self.panes.insert(channel, PaneState::new(channel, cols, rows));
                        self.requested_sizes.insert(channel, (cols, rows));
                        self.dirty = true;
                    }
                    Err(error) => {
                        return Err(format!("attach {terminal}: {error}"));
                    }
                }
            }
        }
        let focused = self.layout.focused_terminal().map(str::to_string);
        let new_focus = focused
            .and_then(|terminal| self.channels.get(&terminal).copied())
            .filter(|channel| self.panes.contains_key(channel));
        if self.focused_channel != new_focus {
            if let Some(old) = self.focused_channel.take() {
                self.client.focus(old, false);
            }
            if let Some(new) = new_focus {
                self.client.focus(new, true);
                self.focused_channel = Some(new);
            }
            self.dirty = true;
        }
        Ok(())
    }

    fn persist_layout(&mut self) -> Result<(), String> {
        let value = serde_json::to_value(&self.layout).map_err(|e| format!("layout serialize: {e}"))?;
        let version = self.client.doc_set_retry(LAYOUT_DOC, value)?;
        self.layout_version = version;
        self.layout_dirty = false;
        Ok(())
    }

    fn maybe_persist(&mut self) {
        if !self.layout_dirty || self.exit_error.is_some() {
            return;
        }
        if let Err(error) = self.persist_layout() {
            self.status_message = Some(format!("layout save: {error}"));
        }
    }

    fn refresh_terminals(&mut self) -> Result<(), String> {
        let live = self.client.list_terminals()?;
        self.terminals = live.iter().cloned().map(|meta| (meta.address.clone(), meta)).collect();
        let changed = self.layout.reconcile(&live);
        if changed {
            self.layout_dirty = true;
        }
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    fn reload_layout_from_doc(&mut self) {
        match self.client.doc_get(LAYOUT_DOC) {
            Ok((Some(value), version)) => {
                if let Ok(mut layout) = serde_json::from_value::<LayoutState>(value) {
                    let terminals: Vec<TerminalMeta> = self.terminals.values().cloned().collect();
                    layout.reconcile(&terminals);
                    self.layout = layout;
                    self.layout_version = version;
                    self.layout_dirty = false;
                    self.sync_or_status();
                    self.dirty = true;
                }
            }
            Ok((None, _)) => {}
            Err(error) => self.status_message = Some(format!("layout reload: {error}")),
        }
    }

    /// Drain pending core events and apply them. Returns whether anything arrived.
    pub fn drain_events(&mut self) -> bool {
        let mut any = false;
        while let Ok(event) = self.events.try_recv() {
            any = true;
            self.handle_core_event(event);
        }
        any
    }

    fn handle_core_event(&mut self, event: CoreEvent) {
        self.dirty = true;
        match event {
            CoreEvent::Output { channel, bytes } => {
                if let Some(pane) = self.panes.get_mut(&channel) {
                    pane.feed(&bytes);
                }
            }
            CoreEvent::Resized { channel, cols, rows } => {
                if let Some(pane) = self.panes.get_mut(&channel) {
                    pane.resize(cols, rows);
                }
            }
            CoreEvent::StreamClosed { channel, reason } => {
                if let Some(terminal) =
                    self.channels.iter().find_map(|(terminal, &ch)| (ch == channel).then(|| terminal.clone()))
                {
                    self.channels.remove(&terminal);
                    self.panes.remove(&channel);
                    self.requested_sizes.remove(&channel);
                    if self.focused_channel == Some(channel) {
                        self.focused_channel = None;
                    }
                }
                if !reason.is_empty() {
                    self.status_message = Some(format!("stream closed: {reason}"));
                }
                if let Err(error) = self.refresh_terminals() {
                    self.status_message = Some(format!("refresh: {error}"));
                }
            }
            CoreEvent::Event(params) => {
                let kind = params.get("type").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                if kind == "doc" {
                    let name = params
                        .get("data")
                        .and_then(|data| data.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let version = params.get("data").and_then(|data| data.get("version")).and_then(|v| v.as_u64());
                    if name == LAYOUT_DOC && version.is_some_and(|version| version > self.layout_version) {
                        self.reload_layout_from_doc();
                    }
                } else if let Err(error) = self.refresh_terminals() {
                    self.status_message = Some(format!("refresh: {error}"));
                }
            }
            CoreEvent::Missed(_) => {
                if let Err(error) = self.refresh_terminals() {
                    self.status_message = Some(format!("refresh: {error}"));
                }
            }
            CoreEvent::Disconnected(reason) => {
                self.exit_error = Some(format!("term-core disconnected: {reason}"));
                self.should_quit = true;
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Result<(), String> {
        if is_release(&key) {
            return Ok(());
        }
        if self.workspace_picker.is_some() {
            return self.handle_workspace_picker_key(key);
        }
        if self.prefix {
            self.prefix = false;
            self.dirty = true;
            if key.code == KeyCode::Esc {
                return Ok(());
            }
            if self.config.keymap.prefix_matches(&key) {
                if let Some(channel) = self.focused_channel {
                    let byte = self.config.keymap.prefix_byte;
                    self.client.send_input(channel, &[byte]);
                }
                return Ok(());
            }
            if let Some(action) = self.config.keymap.action_for(&key, true) {
                return self.dispatch_action(action);
            }
            return Ok(());
        }
        if self.config.keymap.prefix_matches(&key) {
            self.prefix = true;
            self.dirty = true;
            return Ok(());
        }
        if self.show_help {
            if key.code == KeyCode::Esc || self.config.keymap.action_for(&key, false) == Some(KeyAction::Help) {
                self.show_help = false;
                self.dirty = true;
            }
            return Ok(());
        }
        if let Some(action) = self.config.keymap.action_for(&key, false) {
            return self.dispatch_action(action);
        }
        if let Some(bytes) = encode_key(&key)
            && let Some(channel) = self.focused_channel
            && self.jarvis_input_allowed(channel)
        {
            self.client.send_input(channel, &bytes);
        }
        Ok(())
    }

    fn dispatch_action(&mut self, action: KeyAction) -> Result<(), String> {
        self.dirty = true;
        match action {
            KeyAction::Detach => {
                self.should_quit = true;
                self.detaching = true;
            }
            KeyAction::FocusLeft => self.move_focus(Direction::Left),
            KeyAction::FocusRight => self.move_focus(Direction::Right),
            KeyAction::FocusUp => self.move_focus(Direction::Up),
            KeyAction::FocusDown => self.move_focus(Direction::Down),
            KeyAction::NewTab => self.new_tab()?,
            KeyAction::CloseTab => self.close_active_tab()?,
            KeyAction::NextTab => self.cycle_tab(1),
            KeyAction::PreviousTab => self.cycle_tab(-1),
            KeyAction::SplitVertical => self.new_split(Axis::Vertical)?,
            KeyAction::SplitHorizontal => self.new_split(Axis::Horizontal)?,
            KeyAction::ClosePane => self.kill_focused()?,
            KeyAction::Zoom => self.toggle_zoom(),
            KeyAction::ToggleSidebar => {
                self.layout.show_sidebar = !self.layout.show_sidebar;
                self.layout_dirty = true;
                self.sync_or_status();
                self.maybe_persist();
            }
            KeyAction::ReloadConfig => self.reload_config(),
            KeyAction::WorkspacePicker => self.open_workspace_picker(),
            KeyAction::PreviousWorkspace => self.cycle_workspace(-1),
            KeyAction::NextWorkspace => self.cycle_workspace(1),
            KeyAction::SwitchWorkspace(index) => {
                if index >= 1 {
                    self.switch_workspace_index(index - 1);
                }
            }
            KeyAction::SwitchTab(index) => self.switch_tab(index.saturating_sub(1)),
            KeyAction::NewWorkspace => self.new_workspace()?,
            KeyAction::ToggleKeep => self.toggle_keep()?,
            KeyAction::JarvisTakeover => self.jarvis_takeover(),
            KeyAction::JarvisRelease => self.jarvis_release(),
            KeyAction::Help => {
                self.show_help = !self.show_help;
                self.dirty = true;
            }
            KeyAction::Command(index) => self.run_key_command(index)?,
            KeyAction::Cancel => {}
        }
        Ok(())
    }

    fn handle_workspace_picker_key(&mut self, key: KeyEvent) -> Result<(), String> {
        if self.workspace_picker.is_none() {
            return Ok(());
        }
        self.dirty = true;
        let count = self.layout.workspaces.len();
        if key.code == KeyCode::Esc {
            self.workspace_picker = None;
            return Ok(());
        }
        let down = key.code == KeyCode::Down || self.config.keymap.navigate_workspace_down.matches(&key);
        let up = key.code == KeyCode::Up || self.config.keymap.navigate_workspace_up.matches(&key);
        if down {
            if let Some(picker) = self.workspace_picker.as_mut() {
                picker.selected = picker_step(picker.selected, count, 1);
            }
            return Ok(());
        }
        if up {
            if let Some(picker) = self.workspace_picker.as_mut() {
                picker.selected = picker_step(picker.selected, count, -1);
            }
            return Ok(());
        }
        if key.code == KeyCode::Enter {
            let selected = self.workspace_picker.take().map(|picker| picker.selected).unwrap_or(0);
            if selected < count {
                self.switch_workspace_index(selected);
            }
            return Ok(());
        }
        if key.code == KeyCode::Char('n') && key.modifiers.is_empty() {
            self.workspace_picker = None;
            return self.new_workspace();
        }
        Ok(())
    }

    fn open_workspace_picker(&mut self) {
        let count = self.layout.workspaces.len();
        let selected = if count == 0 { 0 } else { self.layout.active_workspace.min(count - 1) };
        self.workspace_picker = Some(WorkspacePickerState { selected });
        self.dirty = true;
    }

    fn toggle_zoom(&mut self) {
        let has_tab = self.layout.active_tab().is_some();
        self.zoomed = toggle_zoom_flag(self.zoomed, has_tab);
        self.dirty = true;
        self.sync_or_status();
    }

    fn reload_config(&mut self) {
        match Config::load(self.config_path.as_deref()) {
            Ok(config) => {
                self.config = config;
                self.prefix = false;
                self.set_notice("Config reloaded");
                self.sync_or_status();
                self.dirty = true;
            }
            Err(error) => {
                self.status_message = Some(format!("config reload failed: {error}"));
                self.dirty = true;
            }
        }
    }

    fn run_key_command(&mut self, index: usize) -> Result<(), String> {
        let Some(command) = self.config.keys.command.get(index).cloned() else {
            return Ok(());
        };
        if command.command.trim().is_empty() {
            return Ok(());
        }
        let expanded = expand_command(&command.command);
        let argv = vec!["sh".to_string(), "-lc".to_string(), expanded];
        self.zoomed = false;
        let (cols, rows) = self.default_shell_size();
        let meta = self.client.run_command(&argv, None, cols, rows, false)?;
        self.terminals.insert(meta.address.clone(), meta.clone());
        let as_tab = command.r#type.as_deref().is_some_and(|kind| kind.eq_ignore_ascii_case("tab"));
        let focused_exists = self.layout.active_tab().is_some_and(|tab| {
            pane_rects(&tab.root, Rect::new(0, 0, 1, 1)).iter().any(|(terminal, _)| *terminal == tab.focused)
        });
        if as_tab || !focused_exists {
            self.add_tab_for(&meta);
        } else if !self.layout.split_focused(Axis::Horizontal, meta.address.clone()) {
            return Ok(());
        }
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    fn add_tab_for(&mut self, meta: &TerminalMeta) {
        if self.layout.workspaces.is_empty() {
            self.layout.workspaces.push(Workspace {
                id: "main".into(),
                name: "main".into(),
                tabs: Vec::new(),
                active_tab: 0,
            });
            self.layout.active_workspace = 0;
        }
        let wi = self.layout.active_workspace.min(self.layout.workspaces.len() - 1);
        let workspace = &mut self.layout.workspaces[wi];
        let tab_id = format!("tab-{}", meta.address);
        let title = meta.display_label();
        workspace.tabs.push(Tab::new(tab_id, title, meta.address.clone()));
        workspace.active_tab = workspace.tabs.len() - 1;
    }

    fn new_split(&mut self, axis: Axis) -> Result<(), String> {
        self.zoomed = false;
        let focused_exists = self.layout.active_tab().is_some_and(|tab| {
            pane_rects(&tab.root, Rect::new(0, 0, 1, 1)).iter().any(|(terminal, _)| *terminal == tab.focused)
        });
        if !focused_exists {
            return self.new_tab();
        }
        let meta = self.create_shell()?;
        if !self.layout.split_focused(axis, meta.address) {
            return Ok(());
        }
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        Ok(())
    }

    fn new_tab(&mut self) -> Result<(), String> {
        self.zoomed = false;
        let meta = self.create_shell()?;
        self.add_tab_for(&meta);
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        Ok(())
    }

    fn new_workspace(&mut self) -> Result<(), String> {
        self.zoomed = false;
        let meta = self.create_shell()?;
        let index = self.layout.workspaces.len() + 1;
        let workspace = Workspace {
            id: format!("ws-{}", meta.address),
            name: format!("ws {index}"),
            tabs: vec![Tab::new(format!("tab-{}", meta.address), meta.display_label(), meta.address)],
            active_tab: 0,
        };
        self.layout.workspaces.push(workspace);
        self.layout.active_workspace = self.layout.workspaces.len() - 1;
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        Ok(())
    }

    fn close_active_tab(&mut self) -> Result<(), String> {
        self.zoomed = false;
        let Some(workspace) = self.layout.active_workspace() else {
            return Ok(());
        };
        let Some(tab) = workspace.active_tab() else {
            return Ok(());
        };
        let terminals: Vec<String> =
            pane_rects(&tab.root, Rect::new(0, 0, 1, 1)).into_iter().map(|(terminal, _)| terminal).collect();
        for terminal in terminals {
            self.client.kill_terminal(&terminal)?;
            self.layout.close_pane(&terminal);
            self.terminals.remove(&terminal);
        }
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    fn move_focus(&mut self, direction: Direction) {
        let areas = self.screen_areas();
        if self.layout.move_focus(direction, areas.panes) {
            self.layout_dirty = true;
            self.sync_or_status();
            self.maybe_persist();
        }
    }

    fn cycle_workspace(&mut self, delta: isize) {
        let count = self.layout.workspaces.len();
        if count <= 1 {
            return;
        }
        let current = self.layout.active_workspace.min(count - 1) as isize;
        let next = (current + delta).rem_euclid(count as isize) as usize;
        self.switch_workspace_index(next);
    }

    fn switch_workspace_index(&mut self, index: usize) {
        if index >= self.layout.workspaces.len() {
            return;
        }
        self.layout.active_workspace = index;
        self.zoomed = false;
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
    }

    fn cycle_tab(&mut self, delta: isize) {
        let Some(workspace) = self.layout.active_workspace() else {
            return;
        };
        let count = workspace.tabs.len();
        if count == 0 {
            return;
        }
        let current = workspace.active_tab.min(count - 1) as isize;
        let next = (current + delta).rem_euclid(count as isize) as usize;
        self.switch_tab(next);
    }

    fn switch_tab(&mut self, index: usize) {
        let Some(workspace) = self.layout.active_workspace_mut() else {
            return;
        };
        if index < workspace.tabs.len() {
            workspace.active_tab = index;
            self.zoomed = false;
            self.layout_dirty = true;
            self.sync_or_status();
            self.maybe_persist();
            self.dirty = true;
        }
    }

    fn toggle_keep(&mut self) -> Result<(), String> {
        let Some(terminal) = self.layout.focused_terminal().map(str::to_string) else {
            return Ok(());
        };
        let current = self.terminals.get(&terminal).map(|meta| meta.keep).unwrap_or(false);
        let next = !current;
        self.client.set_keep(&terminal, next)?;
        if let Some(meta) = self.terminals.get_mut(&terminal) {
            meta.keep = next;
        }
        self.status_message = Some(format!("{terminal}: keep {}", if next { "on" } else { "off" }));
        self.dirty = true;
        Ok(())
    }

    fn kill_focused(&mut self) -> Result<(), String> {
        self.zoomed = false;
        let Some(terminal) = self.layout.focused_terminal().map(str::to_string) else {
            return Ok(());
        };
        self.client.kill_terminal(&terminal)?;
        self.layout.close_pane(&terminal);
        self.terminals.remove(&terminal);
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    pub fn handle_paste(&mut self, text: String) {
        if self.show_help || self.workspace_picker.is_some() {
            return;
        }
        let Some(channel) = self.focused_channel else {
            return;
        };
        if !self.jarvis_input_allowed(channel) {
            return;
        }
        let bracketed = self.panes.get(&channel).is_some_and(|pane| pane.parser.screen().bracketed_paste());
        let bytes = encode_paste(&text, bracketed);
        self.client.send_input(channel, &bytes);
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return;
        }
        let (column, row) = (mouse.column, mouse.row);
        let contains = |rect: Rect| {
            column >= rect.x
                && column < rect.x.saturating_add(rect.width)
                && row >= rect.y
                && row < rect.y.saturating_add(rect.height)
        };
        if let Some((index, _)) = self.last_render.tab_hits.iter().find(|(_, rect)| contains(*rect)) {
            let index = *index;
            self.switch_tab(index);
            return;
        }
        if let Some(hit) = self.last_render.sidebar_hits.iter().find(|hit| contains(hit.rect)).cloned() {
            self.layout.active_workspace = hit.workspace;
            self.zoomed = false;
            if let Some(tab_index) = hit.tab
                && let Some(workspace) = self.layout.active_workspace_mut()
                && tab_index < workspace.tabs.len()
            {
                workspace.active_tab = tab_index;
            }
            self.layout_dirty = true;
            self.sync_or_status();
            self.maybe_persist();
            return;
        }
        if let Some((terminal, _)) = self.last_render.pane_areas.iter().find(|(_, rect)| contains(*rect)).cloned()
            && let Some(tab) = self.layout.active_tab_mut()
            && tab.focused != terminal
        {
            tab.focused = terminal;
            self.layout_dirty = true;
            self.sync_or_status();
            self.maybe_persist();
        }
    }

    pub fn handle_resize(&mut self, width: u16, height: u16) {
        self.screen_size = (width.max(1), height.max(1));
        self.sync_or_status();
        self.dirty = true;
    }

    pub fn render_model(&self) -> RenderModel<'_> {
        RenderModel {
            layout: &self.layout,
            terminals: &self.terminals,
            channels: &self.channels,
            panes: &self.panes,
            prefix: self.prefix,
            show_help: self.show_help,
            status: self.status_message.as_deref(),
            notice: self.notice.as_ref().map(|(text, _)| text.as_str()),
            jarvis_configured: self.jarvis.is_some(),
            jarvis_connected: self.jarvis_connected,
            jarvis_me: self.jarvis_me.as_deref(),
            jarvis_locks: &self.jarvis_locks,
            config: &self.config,
            zoomed: self.zoomed,
            workspace_picker: self.workspace_picker.as_ref(),
        }
    }

    /// Close attach streams and the core socket, persisting the layout first.
    /// Terminals stay alive in `term-core`.
    pub fn detach(&mut self) {
        self.maybe_persist();
        self.jarvis = None;
        self.jarvis_events = None;
        let channels: Vec<u32> = self.channels.values().copied().collect();
        for channel in channels {
            self.client.detach_channel(channel);
        }
        self.channels.clear();
        self.panes.clear();
        self.requested_sizes.clear();
        self.focused_channel = None;
        self.client.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(state: &str, holder: &str) -> LockInfo {
        LockInfo { state: state.into(), epoch: 1, holder: holder.into(), reason: String::new() }
    }

    #[test]
    fn jarvis_input_decisions_cover_lock_states_and_inflight() {
        assert_eq!(on_jarvis_input_decision(None, None, false), InputLockAction::Allow);
        let driven = lock("ASSISTANT_DRIVEN", "");
        assert_eq!(on_jarvis_input_decision(Some(&driven), None, false), InputLockAction::AutoTakeover);
        assert_eq!(on_jarvis_input_decision(Some(&driven), None, true), InputLockAction::Allow);
        let waiting = lock("WAITING_HUMAN", "");
        assert_eq!(on_jarvis_input_decision(Some(&waiting), Some("human:me"), false), InputLockAction::AutoTakeover);
        assert_eq!(on_jarvis_input_decision(Some(&waiting), Some("human:me"), true), InputLockAction::Allow);
        let mine = lock("HUMAN_LOCKED", "human:me");
        assert_eq!(on_jarvis_input_decision(Some(&mine), Some("human:me"), false), InputLockAction::Allow);
        assert_eq!(on_jarvis_input_decision(Some(&mine), None, false), InputLockAction::AutoTakeover);
        let theirs = lock("HUMAN_LOCKED", "human:alice");
        assert_eq!(
            on_jarvis_input_decision(Some(&theirs), Some("human:me"), false),
            InputLockAction::BlockedByOther("human:alice".into())
        );
        assert_eq!(on_jarvis_input_decision(Some(&theirs), None, false), InputLockAction::AutoTakeover);
        assert_eq!(on_jarvis_input_decision(Some(&theirs), None, true), InputLockAction::Allow);
        let observing = lock("RE_OBSERVING", "human:me");
        assert_eq!(on_jarvis_input_decision(Some(&observing), None, false), InputLockAction::AutoTakeover);
    }

    #[test]
    fn zoom_toggle_and_workspace_picker_navigation() {
        assert!(toggle_zoom_flag(false, true));
        assert!(!toggle_zoom_flag(true, true));
        assert!(!toggle_zoom_flag(false, false));

        assert_eq!(picker_step(0, 3, 1), 1);
        assert_eq!(picker_step(2, 3, 1), 0, "down wraps");
        assert_eq!(picker_step(0, 3, -1), 2, "up wraps");
        assert_eq!(picker_step(1, 0, 1), 0, "empty picker stays at zero");
        assert_eq!(picker_step(9, 3, -1), 1, "out-of-range selection clamps");
    }
}
