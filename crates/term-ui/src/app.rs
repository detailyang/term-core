//! UI application state, core-event handling and keybindings.

use crate::client::{CoreEvent, TermCoreClient, TerminalMeta};
use crate::input::{PrefixAction, encode_key, encode_paste, is_prefix_key, is_release, prefix_action};
use crate::layout::{Axis, Direction, LayoutState, Tab, Workspace, pane_rects};
use crate::render::{PaneState, RenderModel, RenderOutput, pane_content_rect, screen_areas};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::HashMap;
use std::sync::mpsc::Receiver;

pub const LAYOUT_DOC: &str = "term-ui.layout";

pub struct App {
    client: TermCoreClient,
    events: Receiver<CoreEvent>,
    pub layout: LayoutState,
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
        let mut app = App {
            client,
            events,
            layout: LayoutState::default(),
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
            layout_dirty: false,
            layout_version: 0,
            screen_size: (screen_size.0.max(1), screen_size.1.max(1)),
            focused_channel: None,
            requested_sizes: HashMap::new(),
        };
        app.startup(no_sidebar)?;
        Ok(app)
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
        self.sync_attachments();
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    fn default_shell_size(&self) -> (u16, u16) {
        let area = Rect::new(0, 0, self.screen_size.0, self.screen_size.1);
        let areas = screen_areas(area, self.layout.show_sidebar);
        let pane = self
            .layout
            .active_tab()
            .and_then(|tab| {
                pane_rects(&tab.root, areas.panes)
                    .into_iter()
                    .find(|(terminal, _)| *terminal == tab.focused)
                    .map(|(_, rect)| rect)
            })
            .unwrap_or(areas.panes);
        let content = pane_content_rect(pane);
        (content.width.max(20), content.height.max(5))
    }

    fn create_shell(&mut self) -> Result<TerminalMeta, String> {
        let (cols, rows) = self.default_shell_size();
        let meta = self.client.run_shell(None, cols, rows, false)?;
        self.terminals.insert(meta.address.clone(), meta.clone());
        Ok(meta)
    }

    fn sync_attachments(&mut self) {
        let area = Rect::new(0, 0, self.screen_size.0, self.screen_size.1);
        let areas = screen_areas(area, self.layout.show_sidebar);
        let rects = self.layout.active_tab().map(|tab| pane_rects(&tab.root, areas.panes)).unwrap_or_default();
        let mut desired: Vec<(String, (u16, u16))> = Vec::new();
        for (terminal, rect) in &rects {
            let content = pane_content_rect(*rect);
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
                        self.status_message = Some(format!("attach {terminal}: {error}"));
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
        self.sync_attachments();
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
                    self.sync_attachments();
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
        if self.prefix {
            self.prefix = false;
            let action = prefix_action(&key);
            return self.handle_prefix_action(action);
        }
        if is_prefix_key(&key) {
            self.prefix = true;
            self.dirty = true;
            return Ok(());
        }
        if self.show_help {
            if key.code == KeyCode::Esc {
                self.show_help = false;
                self.dirty = true;
            }
            return Ok(());
        }
        if let Some(bytes) = encode_key(&key)
            && let Some(channel) = self.focused_channel
        {
            self.client.send_input(channel, &bytes);
        }
        Ok(())
    }

    fn handle_prefix_action(&mut self, action: Option<PrefixAction>) -> Result<(), String> {
        self.dirty = true;
        match action {
            Some(PrefixAction::LiteralPrefix) => {
                if let Some(channel) = self.focused_channel {
                    self.client.send_input(channel, &[0x02]);
                }
            }
            Some(PrefixAction::SplitVertical) => self.new_split(Axis::Vertical)?,
            Some(PrefixAction::SplitHorizontal) => self.new_split(Axis::Horizontal)?,
            Some(PrefixAction::NewTab) => self.new_tab()?,
            Some(PrefixAction::NewWorkspace) => self.new_workspace()?,
            Some(PrefixAction::FocusLeft) => self.move_focus(Direction::Left),
            Some(PrefixAction::FocusRight) => self.move_focus(Direction::Right),
            Some(PrefixAction::FocusUp) => self.move_focus(Direction::Up),
            Some(PrefixAction::FocusDown) => self.move_focus(Direction::Down),
            Some(PrefixAction::PrevWorkspace) => self.cycle_workspace(-1),
            Some(PrefixAction::NextWorkspace) => self.cycle_workspace(1),
            Some(PrefixAction::SwitchTab(index)) => self.switch_tab(index.saturating_sub(1)),
            Some(PrefixAction::ToggleSidebar) => {
                self.layout.show_sidebar = !self.layout.show_sidebar;
                self.layout_dirty = true;
                self.sync_attachments();
                self.maybe_persist();
            }
            Some(PrefixAction::ToggleKeep) => self.toggle_keep()?,
            Some(PrefixAction::KillPane) => self.kill_focused()?,
            Some(PrefixAction::Detach) => {
                self.should_quit = true;
                self.detaching = true;
            }
            Some(PrefixAction::ToggleHelp) => {
                self.show_help = !self.show_help;
                self.dirty = true;
            }
            Some(PrefixAction::Cancel) | None => {}
        }
        Ok(())
    }

    fn new_split(&mut self, axis: Axis) -> Result<(), String> {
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
        self.sync_attachments();
        self.maybe_persist();
        Ok(())
    }

    fn new_tab(&mut self) -> Result<(), String> {
        let meta = self.create_shell()?;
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
        workspace.tabs.push(Tab::new(tab_id, title, meta.address));
        workspace.active_tab = workspace.tabs.len() - 1;
        self.layout_dirty = true;
        self.sync_attachments();
        self.maybe_persist();
        Ok(())
    }

    fn new_workspace(&mut self) -> Result<(), String> {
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
        self.sync_attachments();
        self.maybe_persist();
        Ok(())
    }

    fn move_focus(&mut self, direction: Direction) {
        let area = Rect::new(0, 0, self.screen_size.0, self.screen_size.1);
        let areas = screen_areas(area, self.layout.show_sidebar);
        if self.layout.move_focus(direction, areas.panes) {
            self.layout_dirty = true;
            self.sync_attachments();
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
        self.layout.active_workspace = next;
        self.layout_dirty = true;
        self.sync_attachments();
        self.maybe_persist();
    }

    fn switch_tab(&mut self, index: usize) {
        let Some(workspace) = self.layout.active_workspace_mut() else {
            return;
        };
        if index < workspace.tabs.len() {
            workspace.active_tab = index;
            self.layout_dirty = true;
            self.sync_attachments();
            self.maybe_persist();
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
        self.client.kill_terminal(&terminal)?;
        self.layout.close_pane(&terminal);
        self.terminals.remove(&terminal);
        self.layout_dirty = true;
        self.sync_attachments();
        self.maybe_persist();
        self.dirty = true;
        Ok(())
    }

    pub fn handle_paste(&mut self, text: String) {
        if self.show_help {
            return;
        }
        let Some(channel) = self.focused_channel else {
            return;
        };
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
            if let Some(tab_index) = hit.tab
                && let Some(workspace) = self.layout.active_workspace_mut()
                && tab_index < workspace.tabs.len()
            {
                workspace.active_tab = tab_index;
            }
            self.layout_dirty = true;
            self.sync_attachments();
            self.maybe_persist();
            return;
        }
        if let Some((terminal, _)) = self.last_render.pane_areas.iter().find(|(_, rect)| contains(*rect)).cloned()
            && let Some(tab) = self.layout.active_tab_mut()
            && tab.focused != terminal
        {
            tab.focused = terminal;
            self.layout_dirty = true;
            self.sync_attachments();
            self.maybe_persist();
        }
    }

    pub fn handle_resize(&mut self, width: u16, height: u16) {
        self.screen_size = (width.max(1), height.max(1));
        self.sync_attachments();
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
        }
    }

    /// Close attach streams and the core socket, persisting the layout first.
    /// Terminals stay alive in `term-core`.
    pub fn detach(&mut self) {
        self.maybe_persist();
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
