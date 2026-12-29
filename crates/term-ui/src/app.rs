//! UI application state, core-event handling and keybindings.

use crate::client::{CoreEvent, TermCoreClient, TerminalMeta};
use crate::config::{Config, expand_command};
use crate::input::{KeyAction, encode_key, encode_paste, is_release};
use crate::jarvis::{JarvisBridge, JarvisEvent, LockInfo};
use crate::layout::{
    Axis, Direction, LayoutState, Tab, Workspace, pane_rects, pane_rects_with_gaps, workspace_name_for_cwd,
};
use crate::render::{
    PaneState, RenderModel, RenderOutput, ScreenAreas, SidebarAction, pane_content_rect_for, screen_areas_with,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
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

/// Where a right click landed; picks which context menu opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuTarget {
    SidebarTab { workspace: usize, tab: usize },
    SidebarWorkspace { workspace: usize },
    SidebarEmpty,
    Pane { terminal: String },
}

/// What a context menu entry does once chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    NewTab(usize),
    NewWorkspace,
    RenameTab(usize, usize),
    RenameWorkspace(usize),
    SplitVertical,
    SplitHorizontal,
    ToggleZoom,
    CloseTab(usize, usize),
    CloseWorkspace(usize),
    ClosePane(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: ContextMenuAction,
}

/// Open context menu, anchored at the click position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuState {
    pub x: u16,
    pub y: u16,
    pub items: Vec<ContextMenuItem>,
    pub selected: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameTarget {
    Tab { workspace: usize, tab: usize },
    Workspace { workspace: usize },
}

/// Inline rename prompt, prefilled with the current title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameState {
    pub target: RenameTarget,
    pub value: String,
}

fn menu_item(label: &str, action: ContextMenuAction) -> ContextMenuItem {
    ContextMenuItem { label: label.to_string(), action }
}

/// Menu entries for a right-click target. Deciding code only: no IO.
pub fn context_menu_items(target: &ContextMenuTarget, active_workspace: usize, zoomed: bool) -> Vec<ContextMenuItem> {
    match target {
        ContextMenuTarget::SidebarTab { workspace, tab } => vec![
            menu_item("New tab", ContextMenuAction::NewTab(*workspace)),
            menu_item("Rename tab", ContextMenuAction::RenameTab(*workspace, *tab)),
            menu_item("Split right", ContextMenuAction::SplitVertical),
            menu_item("Split down", ContextMenuAction::SplitHorizontal),
            menu_item("Close tab", ContextMenuAction::CloseTab(*workspace, *tab)),
        ],
        ContextMenuTarget::SidebarWorkspace { workspace } => vec![
            menu_item("New tab", ContextMenuAction::NewTab(*workspace)),
            menu_item("New workspace", ContextMenuAction::NewWorkspace),
            menu_item("Rename workspace", ContextMenuAction::RenameWorkspace(*workspace)),
            menu_item("Close workspace", ContextMenuAction::CloseWorkspace(*workspace)),
        ],
        ContextMenuTarget::SidebarEmpty => vec![
            menu_item("New tab", ContextMenuAction::NewTab(active_workspace)),
            menu_item("New workspace", ContextMenuAction::NewWorkspace),
        ],
        ContextMenuTarget::Pane { terminal } => vec![
            menu_item("Split right", ContextMenuAction::SplitVertical),
            menu_item("Split down", ContextMenuAction::SplitHorizontal),
            menu_item(if zoomed { "Unzoom" } else { "Zoom" }, ContextMenuAction::ToggleZoom),
            menu_item("New tab", ContextMenuAction::NewTab(active_workspace)),
            menu_item("Close pane", ContextMenuAction::ClosePane(terminal.clone())),
        ],
    }
}

/// What a click landed on, resolved from the last frame's hit rects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClickTarget {
    MenuItem(usize),
    SidebarAction(SidebarAction),
    TabBarNewTab,
    Tab(usize),
    Sidebar { workspace: usize, tab: Option<usize> },
    Pane(String),
}

pub fn rect_contains(rect: Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Hit-test the previous frame. Menus win so their rows stay clickable.
pub fn click_target(output: &RenderOutput, column: u16, row: u16) -> Option<ClickTarget> {
    let inside = |rect: Rect| rect_contains(rect, column, row);
    if let Some(entry) = output.menu_hits.iter().find(|entry| inside(entry.1)) {
        return Some(ClickTarget::MenuItem(entry.0));
    }
    if let Some(entry) = output.sidebar_actions.iter().find(|entry| inside(entry.1)) {
        return Some(ClickTarget::SidebarAction(entry.0));
    }
    if output.new_tab_hit.is_some_and(inside) {
        return Some(ClickTarget::TabBarNewTab);
    }
    if let Some(entry) = output.tab_hits.iter().find(|entry| inside(entry.1)) {
        return Some(ClickTarget::Tab(entry.0));
    }
    if let Some(hit) = output.sidebar_hits.iter().find(|hit| inside(hit.rect)) {
        return Some(ClickTarget::Sidebar { workspace: hit.workspace, tab: hit.tab });
    }
    if let Some(entry) = output.pane_areas.iter().find(|entry| inside(entry.1)) {
        return Some(ClickTarget::Pane(entry.0.clone()));
    }
    None
}

/// Which menu a right click opens, if any. Empty sidebar space is a target too.
pub fn context_menu_target(
    output: &RenderOutput,
    column: u16,
    row: u16,
    sidebar: Rect,
    active_workspace: usize,
) -> Option<ContextMenuTarget> {
    match click_target(output, column, row) {
        Some(ClickTarget::Tab(tab)) => Some(ContextMenuTarget::SidebarTab { workspace: active_workspace, tab }),
        Some(ClickTarget::Sidebar { workspace, tab }) => Some(match tab {
            Some(tab) => ContextMenuTarget::SidebarTab { workspace, tab },
            None => ContextMenuTarget::SidebarWorkspace { workspace },
        }),
        Some(ClickTarget::SidebarAction(SidebarAction::NewTab(workspace))) => {
            Some(ContextMenuTarget::SidebarWorkspace { workspace })
        }
        Some(ClickTarget::Pane(terminal)) => Some(ContextMenuTarget::Pane { terminal }),
        Some(ClickTarget::MenuItem(_))
        | Some(ClickTarget::SidebarAction(SidebarAction::NewWorkspace))
        | Some(ClickTarget::SidebarAction(SidebarAction::ToggleSidebar))
        | Some(ClickTarget::TabBarNewTab)
        | None => rect_contains(sidebar, column, row).then_some(ContextMenuTarget::SidebarEmpty),
    }
}

/// Current local wall-clock time as `HH:MM:SS`.
#[cfg(unix)]
pub fn current_clock_hms() -> String {
    let mut now: libc::time_t = 0;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        libc::time(&mut now);
        !libc::localtime_r(&now, &mut tm).is_null()
    };
    if !ok {
        return "--:--:--".to_string();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Current UTC wall-clock time as `HH:MM:SS`.
#[cfg(not(unix))]
pub fn current_clock_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60)
}

pub struct App {
    client: TermCoreClient,
    events: Receiver<CoreEvent>,
    pub config: Config,
    config_path: Option<PathBuf>,
    pub layout: LayoutState,
    pub zoomed: bool,
    pub workspace_picker: Option<WorkspacePickerState>,
    pub context_menu: Option<ContextMenuState>,
    pub rename: Option<RenameState>,
    pub terminals: HashMap<String, TerminalMeta>,
    pub channels: HashMap<String, u32>,
    pub panes: HashMap<u32, PaneState>,
    pub prefix: bool,
    pub show_help: bool,
    pub status_message: Option<String>,
    pub clock: String,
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
            context_menu: None,
            rename: None,
            terminals: HashMap::new(),
            channels: HashMap::new(),
            panes: HashMap::new(),
            prefix: false,
            show_help: false,
            status_message: None,
            clock: current_clock_hms(),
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

    /// Surface an error where a human sees it: the status text and the toast.
    pub fn report_error(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status_message = Some(text.clone());
        self.notice = Some((text, Instant::now()));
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
        let now = current_clock_hms();
        if now != self.clock {
            self.clock = now;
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
            let meta = self.create_shell()?;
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

    fn current_cwd(&self) -> Option<String> {
        self.layout
            .focused_terminal()
            .and_then(|terminal| self.terminals.get(terminal))
            .and_then(|meta| meta.effective_cwd())
            .map(str::to_string)
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .and_then(|path| path.to_str().map(str::to_string))
                    .filter(|cwd| !cwd.trim().is_empty())
            })
    }

    fn create_shell(&mut self) -> Result<TerminalMeta, String> {
        let (cols, rows) = self.default_shell_size();
        let cwd = self.current_cwd();
        let argv = self.config.terminal.shell_argv();
        let meta = self.client.run_shell_with_argv(cwd.as_deref(), argv.as_deref(), cols, rows, false)?;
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
        if self.rename.is_some() {
            return self.handle_rename_key(key);
        }
        if self.context_menu.is_some() {
            return self.handle_context_menu_key(key);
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

    fn handle_rename_key(&mut self, key: KeyEvent) -> Result<(), String> {
        match key.code {
            KeyCode::Esc => {
                self.rename = None;
                self.dirty = true;
                return Ok(());
            }
            KeyCode::Enter => {
                if let Some(rename) = self.rename.take() {
                    self.apply_rename(rename);
                }
                return Ok(());
            }
            _ => {}
        }
        let Some(rename) = self.rename.as_mut() else {
            return Ok(());
        };
        match key.code {
            KeyCode::Backspace => {
                rename.value.pop();
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                rename.value.push(character);
            }
            _ => return Ok(()),
        }
        self.dirty = true;
        Ok(())
    }

    fn handle_context_menu_key(&mut self, key: KeyEvent) -> Result<(), String> {
        let Some(menu) = self.context_menu.as_ref() else {
            return Ok(());
        };
        let selected = menu.selected;
        let count = menu.items.len();
        let down = key.code == KeyCode::Down || key.code == KeyCode::Char('j');
        let up = key.code == KeyCode::Up || key.code == KeyCode::Char('k');
        if down || up {
            let delta = if down { 1 } else { -1 };
            if let Some(menu) = self.context_menu.as_mut() {
                menu.selected = picker_step(selected, count, delta);
            }
            self.dirty = true;
            return Ok(());
        }
        match key.code {
            KeyCode::Esc => {
                self.context_menu = None;
                self.dirty = true;
            }
            KeyCode::Enter => {
                let action = self.take_menu_action(selected);
                self.context_menu = None;
                self.dirty = true;
                if let Some(action) = action {
                    self.dispatch_context_action(action);
                }
            }
            _ => {}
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
        let cwd = self.current_cwd();
        let meta = self.client.run_command(&argv, cwd.as_deref(), cols, rows, false)?;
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
            let fallback = self.current_cwd();
            self.layout.workspaces.push(Workspace {
                id: "main".into(),
                name: workspace_name_for_cwd(meta.effective_cwd().or(fallback.as_deref())),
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
        let fallback = self.current_cwd();
        let meta = self.create_shell()?;
        let workspace = Workspace {
            id: format!("ws-{}", meta.address),
            name: workspace_name_for_cwd(meta.effective_cwd().or(fallback.as_deref())),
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
        self.ensure_terminal()?;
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
        let Some(terminal) = self.layout.focused_terminal().map(str::to_string) else {
            return Ok(());
        };
        self.close_pane_at(&terminal)
    }

    fn close_pane_at(&mut self, terminal: &str) -> Result<(), String> {
        self.zoomed = false;
        self.client.kill_terminal(terminal)?;
        self.layout.close_pane(terminal);
        self.terminals.remove(terminal);
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.ensure_terminal()?;
        self.dirty = true;
        Ok(())
    }

    fn new_tab_in(&mut self, workspace: usize) -> Result<(), String> {
        if workspace < self.layout.workspaces.len() {
            self.layout.active_workspace = workspace;
        }
        self.new_tab()
    }

    fn close_tab_at(&mut self, workspace: usize, tab: usize) -> Result<(), String> {
        if !self.layout.workspaces.get(workspace).is_some_and(|workspace| tab < workspace.tabs.len()) {
            return Ok(());
        }
        self.layout.active_workspace = workspace;
        if let Some(workspace) = self.layout.active_workspace_mut() {
            workspace.active_tab = tab;
        }
        self.close_active_tab()
    }

    fn close_workspace(&mut self, workspace: usize) -> Result<(), String> {
        if workspace >= self.layout.workspaces.len() {
            return Ok(());
        }
        for terminal in self.layout.workspace_terminals(workspace) {
            if let Err(error) = self.client.kill_terminal(&terminal) {
                self.report_error(format!("kill {terminal}: {error}"));
            }
            self.terminals.remove(&terminal);
        }
        self.layout.close_workspace(workspace);
        self.zoomed = false;
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.ensure_terminal()?;
        self.dirty = true;
        Ok(())
    }

    /// Never leave the UI with no workspace at all: open a fresh shell instead.
    fn ensure_terminal(&mut self) -> Result<(), String> {
        if self.layout.workspaces.is_empty() {
            self.new_tab()?;
        }
        Ok(())
    }

    fn open_context_menu(&mut self, target: ContextMenuTarget, column: u16, row: u16) {
        let items = context_menu_items(&target, self.layout.active_workspace, self.zoomed);
        if items.is_empty() {
            return;
        }
        self.context_menu = Some(ContextMenuState { x: column, y: row, items, selected: 0 });
        self.dirty = true;
    }

    fn context_target_at(&self, column: u16, row: u16) -> Option<ContextMenuTarget> {
        let sidebar = self.screen_areas().sidebar;
        context_menu_target(&self.last_render, column, row, sidebar, self.layout.active_workspace)
    }

    fn take_menu_action(&self, index: usize) -> Option<ContextMenuAction> {
        self.context_menu.as_ref().and_then(|menu| menu.items.get(index)).map(|item| item.action.clone())
    }

    fn dispatch_context_action(&mut self, action: ContextMenuAction) {
        if let Err(error) = self.run_context_action(action) {
            self.report_error(error);
        }
    }

    fn run_context_action(&mut self, action: ContextMenuAction) -> Result<(), String> {
        self.dirty = true;
        match action {
            ContextMenuAction::NewTab(workspace) => self.new_tab_in(workspace),
            ContextMenuAction::NewWorkspace => self.new_workspace(),
            ContextMenuAction::RenameTab(workspace, tab) => self.prompt_rename_tab(workspace, tab),
            ContextMenuAction::RenameWorkspace(workspace) => self.prompt_rename_workspace(workspace),
            ContextMenuAction::SplitVertical => self.new_split(Axis::Vertical),
            ContextMenuAction::SplitHorizontal => self.new_split(Axis::Horizontal),
            ContextMenuAction::ToggleZoom => {
                self.toggle_zoom();
                Ok(())
            }
            ContextMenuAction::CloseTab(workspace, tab) => self.close_tab_at(workspace, tab),
            ContextMenuAction::CloseWorkspace(workspace) => self.close_workspace(workspace),
            ContextMenuAction::ClosePane(terminal) => self.close_pane_at(&terminal),
        }
    }

    fn prompt_rename_tab(&mut self, workspace: usize, tab: usize) -> Result<(), String> {
        let Some(title) = self.layout.workspaces.get(workspace).and_then(|w| w.tabs.get(tab)).map(|t| t.title.clone())
        else {
            return Ok(());
        };
        self.start_rename(RenameTarget::Tab { workspace, tab }, title);
        Ok(())
    }

    fn prompt_rename_workspace(&mut self, workspace: usize) -> Result<(), String> {
        let Some(name) = self.layout.workspaces.get(workspace).map(|w| w.name.clone()) else {
            return Ok(());
        };
        self.start_rename(RenameTarget::Workspace { workspace }, name);
        Ok(())
    }

    fn start_rename(&mut self, target: RenameTarget, value: String) {
        self.rename = Some(RenameState { target, value });
        self.dirty = true;
    }

    fn apply_rename(&mut self, rename: RenameState) {
        let value = rename.value.trim().to_string();
        if value.is_empty() {
            self.set_notice("Rename cancelled: empty name");
            return;
        }
        let renamed = match rename.target {
            RenameTarget::Tab { workspace, tab } => self.layout.rename_tab(workspace, tab, value),
            RenameTarget::Workspace { workspace } => self.layout.rename_workspace(workspace, value),
        };
        if renamed {
            self.layout_dirty = true;
            self.maybe_persist();
        }
        self.dirty = true;
    }

    fn select_sidebar(&mut self, workspace: usize, tab: Option<usize>) {
        self.layout.active_workspace = workspace;
        self.zoomed = false;
        if let Some(tab_index) = tab
            && let Some(workspace) = self.layout.active_workspace_mut()
            && tab_index < workspace.tabs.len()
        {
            workspace.active_tab = tab_index;
        }
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
    }

    fn focus_pane(&mut self, terminal: &str) {
        let Some(tab) = self.layout.active_tab_mut() else {
            return;
        };
        if tab.focused == terminal {
            return;
        }
        tab.focused = terminal.to_string();
        self.layout_dirty = true;
        self.sync_or_status();
        self.maybe_persist();
        self.dirty = true;
    }

    pub fn handle_paste(&mut self, text: String) {
        if self.show_help || self.workspace_picker.is_some() || self.context_menu.is_some() || self.rename.is_some() {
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
        // The rename prompt owns the frame: it is keyboard-only and modal.
        if self.rename.is_some() {
            return;
        }
        let (column, row) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Moved => {
                if self.context_menu.is_none() {
                    return;
                }
                let hovered = self
                    .last_render
                    .menu_hits
                    .iter()
                    .find(|entry| rect_contains(entry.1, column, row))
                    .map(|entry| entry.0);
                if let Some(index) = hovered
                    && let Some(menu) = self.context_menu.as_mut()
                    && index < menu.items.len()
                    && menu.selected != index
                {
                    menu.selected = index;
                    self.dirty = true;
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                self.context_menu = None;
                self.dirty = true;
                if let Some(target) = self.context_target_at(column, row) {
                    if let ContextMenuTarget::Pane { terminal } = &target {
                        let terminal = terminal.clone();
                        self.focus_pane(&terminal);
                    }
                    self.open_context_menu(target, column, row);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.context_menu.is_some() {
                    let action = match click_target(&self.last_render, column, row) {
                        Some(ClickTarget::MenuItem(index)) => self.take_menu_action(index),
                        _ => None,
                    };
                    self.context_menu = None;
                    self.dirty = true;
                    if let Some(action) = action {
                        self.dispatch_context_action(action);
                    }
                    return;
                }
                match click_target(&self.last_render, column, row) {
                    Some(ClickTarget::SidebarAction(SidebarAction::NewTab(workspace))) => {
                        self.dispatch_context_action(ContextMenuAction::NewTab(workspace));
                    }
                    Some(ClickTarget::SidebarAction(SidebarAction::NewWorkspace)) => {
                        self.dispatch_context_action(ContextMenuAction::NewWorkspace);
                    }
                    Some(ClickTarget::SidebarAction(SidebarAction::ToggleSidebar)) => {
                        self.layout.show_sidebar = !self.layout.show_sidebar;
                        self.layout_dirty = true;
                        self.sync_or_status();
                        self.maybe_persist();
                        self.dirty = true;
                    }
                    Some(ClickTarget::TabBarNewTab) => {
                        self.dispatch_context_action(ContextMenuAction::NewTab(self.layout.active_workspace));
                    }
                    Some(ClickTarget::Tab(index)) => self.switch_tab(index),
                    Some(ClickTarget::Sidebar { workspace, tab }) => self.select_sidebar(workspace, tab),
                    Some(ClickTarget::Pane(terminal)) => self.focus_pane(&terminal),
                    Some(ClickTarget::MenuItem(_)) | None => {}
                }
            }
            _ => {}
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
            clock: &self.clock,
            zoomed: self.zoomed,
            workspace_picker: self.workspace_picker.as_ref(),
            context_menu: self.context_menu.as_ref(),
            rename: self.rename.as_ref(),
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

    const SIDEBAR: Rect = Rect { x: 0, y: 0, width: 18, height: 24 };

    /// One frame of hit rects: workspace row, two tab rows, the `+` targets, the
    /// tab bar, a pane and an open menu.
    fn frame_output() -> RenderOutput {
        let mut output = RenderOutput::default();
        for (row, tab) in [(0u16, None), (1, Some(0)), (2, Some(1))] {
            output.sidebar_hits.push(crate::render::SidebarHit { workspace: 0, tab, rect: Rect::new(0, row, 18, 1) });
        }
        output.sidebar_actions.push((SidebarAction::NewTab(0), Rect::new(16, 0, 2, 1)));
        output.sidebar_actions.push((SidebarAction::NewWorkspace, Rect::new(0, 4, 18, 1)));
        output.tab_hits.push((0, Rect::new(20, 0, 7, 1)));
        output.new_tab_hit = Some(Rect::new(27, 0, 3, 1));
        output.pane_areas.push(("t1".into(), Rect::new(18, 1, 12, 10)));
        output.menu_hits.push((0, Rect::new(20, 5, 10, 1)));
        output.menu_hits.push((1, Rect::new(20, 6, 10, 1)));
        output
    }

    fn labels(target: &ContextMenuTarget) -> Vec<String> {
        context_menu_items(target, 0, false).into_iter().map(|item| item.label).collect()
    }

    fn actions(target: &ContextMenuTarget) -> Vec<ContextMenuAction> {
        context_menu_items(target, 0, false).into_iter().map(|item| item.action).collect()
    }

    #[test]
    fn right_click_on_a_sidebar_tab_row_offers_tab_actions() {
        let target = context_menu_target(&frame_output(), 3, 1, SIDEBAR, 0).expect("tab row target");
        assert_eq!(target, ContextMenuTarget::SidebarTab { workspace: 0, tab: 0 });
        assert_eq!(labels(&target), ["New tab", "Rename tab", "Split right", "Split down", "Close tab"]);
        assert_eq!(
            actions(&target),
            [
                ContextMenuAction::NewTab(0),
                ContextMenuAction::RenameTab(0, 0),
                ContextMenuAction::SplitVertical,
                ContextMenuAction::SplitHorizontal,
                ContextMenuAction::CloseTab(0, 0),
            ]
        );
    }

    #[test]
    fn right_click_on_a_workspace_row_or_empty_sidebar_offers_creation() {
        let output = frame_output();
        let target = context_menu_target(&output, 3, 0, SIDEBAR, 0).expect("workspace target");
        assert_eq!(target, ContextMenuTarget::SidebarWorkspace { workspace: 0 });
        assert_eq!(labels(&target), ["New tab", "New workspace", "Rename workspace", "Close workspace"]);
        assert_eq!(
            actions(&target),
            [
                ContextMenuAction::NewTab(0),
                ContextMenuAction::NewWorkspace,
                ContextMenuAction::RenameWorkspace(0),
                ContextMenuAction::CloseWorkspace(0),
            ]
        );

        let empty = context_menu_target(&output, 5, 12, SIDEBAR, 0).expect("empty sidebar target");
        assert_eq!(empty, ContextMenuTarget::SidebarEmpty);
        assert_eq!(labels(&empty), ["New tab", "New workspace"]);
        assert_eq!(actions(&empty), [ContextMenuAction::NewTab(0), ContextMenuAction::NewWorkspace]);
        assert!(context_menu_target(&output, 60, 20, SIDEBAR, 0).is_none(), "outside the sidebar is not a target");
    }

    #[test]
    fn right_click_on_a_pane_offers_splits_zoom_and_close() {
        let target = context_menu_target(&frame_output(), 20, 3, SIDEBAR, 0).expect("pane target");
        assert_eq!(target, ContextMenuTarget::Pane { terminal: "t1".into() });
        assert_eq!(labels(&target), ["Split right", "Split down", "Zoom", "New tab", "Close pane"]);
        assert_eq!(
            actions(&target),
            [
                ContextMenuAction::SplitVertical,
                ContextMenuAction::SplitHorizontal,
                ContextMenuAction::ToggleZoom,
                ContextMenuAction::NewTab(0),
                ContextMenuAction::ClosePane("t1".into()),
            ]
        );
        let zoomed = context_menu_items(&target, 0, true);
        assert_eq!(zoomed[2].label, "Unzoom", "a zoomed pane offers Unzoom");
    }

    #[test]
    fn plus_targets_create_tabs_and_workspaces_with_one_click() {
        let output = frame_output();
        assert_eq!(click_target(&output, 16, 0), Some(ClickTarget::SidebarAction(SidebarAction::NewTab(0))));
        assert_eq!(click_target(&output, 17, 0), Some(ClickTarget::SidebarAction(SidebarAction::NewTab(0))));
        assert_eq!(click_target(&output, 3, 0), Some(ClickTarget::Sidebar { workspace: 0, tab: None }));
        assert_eq!(click_target(&output, 3, 2), Some(ClickTarget::Sidebar { workspace: 0, tab: Some(1) }));
        assert_eq!(click_target(&output, 28, 0), Some(ClickTarget::TabBarNewTab));
        assert_eq!(click_target(&output, 20, 0), Some(ClickTarget::Tab(0)));
        assert_eq!(click_target(&output, 5, 4), Some(ClickTarget::SidebarAction(SidebarAction::NewWorkspace)));
        assert_eq!(click_target(&output, 19, 3), Some(ClickTarget::Pane("t1".into())));
        assert_eq!(click_target(&output, 60, 20), None, "clicks on empty chrome resolve to nothing");
    }

    #[test]
    fn toggle_sidebar_click_is_hit_tested_in_sidebar_and_top_bar() {
        let mut output = frame_output();
        output.sidebar_actions.push((SidebarAction::ToggleSidebar, Rect::new(12, 0, 3, 1)));
        assert_eq!(click_target(&output, 13, 0), Some(ClickTarget::SidebarAction(SidebarAction::ToggleSidebar)));
        assert_eq!(context_menu_target(&output, 13, 0, SIDEBAR, 0), Some(ContextMenuTarget::SidebarEmpty));

        let mut top_bar = RenderOutput::default();
        top_bar.sidebar_actions.push((SidebarAction::ToggleSidebar, Rect::new(1, 0, 3, 1)));
        assert_eq!(click_target(&top_bar, 2, 0), Some(ClickTarget::SidebarAction(SidebarAction::ToggleSidebar)));
        assert_eq!(context_menu_target(&top_bar, 2, 0, SIDEBAR, 0), Some(ContextMenuTarget::SidebarEmpty));
        assert_eq!(context_menu_target(&top_bar, 2, 0, Rect::default(), 0), None);
    }

    #[test]
    fn current_clock_hms_uses_hh_mm_ss_format() {
        let clock = current_clock_hms();
        assert_eq!(clock.len(), 8);
        assert_eq!(clock.as_bytes()[2], b':');
        assert_eq!(clock.as_bytes()[5], b':');
        assert!(clock.chars().enumerate().all(|(index, ch)| index == 2 || index == 5 || ch.is_ascii_digit()));
    }

    #[test]
    fn menu_rows_are_click_targets_and_navigation_wraps() {
        let output = frame_output();
        assert_eq!(click_target(&output, 21, 6), Some(ClickTarget::MenuItem(1)));
        assert_eq!(click_target(&output, 21, 12), None);
        assert_eq!(picker_step(0, 5, 1), 1);
        assert_eq!(picker_step(4, 5, 1), 0, "down wraps");
        assert_eq!(picker_step(0, 5, -1), 4, "up wraps");
    }
}
