//! Persistent Workspace -> Tab -> split Pane layout tree.
//!
//! The model is pure data: everything here is deterministic and can be
//! serialized, round-tripped through `term-core`'s `doc.get`/`doc.set`, and
//! tested without a terminal.

use crate::client::TerminalMeta;
use ratatui::layout::Rect;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const MIN_RATIO: u16 = 15;
pub const MAX_RATIO: u16 = 85;
pub const DEFAULT_RATIO: u16 = 50;

pub fn clamp_ratio(ratio: u16) -> u16 {
    ratio.clamp(MIN_RATIO, MAX_RATIO)
}

fn normalize_cwd_path(value: &str) -> &str {
    let trimmed = value.trim();
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() && trimmed.starts_with('/') { "/" } else { stripped }
}

pub fn workspace_name_from_cwd(cwd: Option<&str>, home: Option<&str>) -> String {
    let Some(cwd) = cwd else {
        return "main".into();
    };
    let cwd = normalize_cwd_path(cwd);
    if cwd.is_empty() {
        return "main".into();
    }
    if let Some(home) = home {
        let home = normalize_cwd_path(home);
        if !home.is_empty() && home == cwd {
            return "~".into();
        }
    }
    if cwd == "/" || cwd == "~" {
        return cwd.into();
    }
    std::path::Path::new(cwd)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(String::from)
        .unwrap_or_else(|| "main".into())
}

pub fn workspace_name_for_cwd(cwd: Option<&str>) -> String {
    workspace_name_from_cwd(cwd, std::env::var("HOME").ok().as_deref())
}

fn default_ratio() -> u16 {
    DEFAULT_RATIO
}

fn deserialize_ratio<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let ratio = u16::deserialize(deserializer).map_err(de::Error::custom)?;
    Ok(clamp_ratio(ratio))
}

fn default_true() -> bool {
    true
}

/// `Vertical` splits left/right side-by-side; `Horizontal` stacks top/bottom.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Pane {
        terminal: String,
    },
    Split {
        axis: Axis,
        #[serde(default = "default_ratio", deserialize_with = "deserialize_ratio")]
        ratio: u16,
        left: Box<Node>,
        right: Box<Node>,
    },
}

impl Node {
    pub fn pane(terminal: impl Into<String>) -> Node {
        Node::Pane { terminal: terminal.into() }
    }

    pub fn split(axis: Axis, ratio: u16, left: Node, right: Node) -> Node {
        Node::Split { axis, ratio: clamp_ratio(ratio), left: Box::new(left), right: Box::new(right) }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Tab {
    pub id: String,
    pub title: String,
    pub root: Node,
    pub focused: String,
}

impl Tab {
    pub fn new(id: impl Into<String>, title: impl Into<String>, terminal: impl Into<String>) -> Tab {
        let terminal = terminal.into();
        Tab { id: id.into(), title: title.into(), root: Node::pane(terminal.clone()), focused: terminal }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub active_tab: usize,
}

impl Workspace {
    pub fn new(id: impl Into<String>, name: impl Into<String>, tab: Tab) -> Workspace {
        Workspace { id: id.into(), name: name.into(), tabs: vec![tab], active_tab: 0 }
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab).or_else(|| self.tabs.first())
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let index = self.active_tab.min(self.tabs.len().saturating_sub(1));
        self.tabs.get_mut(index)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LayoutState {
    #[serde(default)]
    pub workspaces: Vec<Workspace>,
    #[serde(default)]
    pub active_workspace: usize,
    #[serde(default = "default_true")]
    pub show_sidebar: bool,
}

impl Default for LayoutState {
    fn default() -> Self {
        LayoutState { workspaces: Vec::new(), active_workspace: 0, show_sidebar: true }
    }
}

impl LayoutState {
    pub fn active_workspace(&self) -> Option<&Workspace> {
        self.workspaces.get(self.active_workspace).or_else(|| self.workspaces.first())
    }

    pub fn active_workspace_mut(&mut self) -> Option<&mut Workspace> {
        let index = self.active_workspace.min(self.workspaces.len().saturating_sub(1));
        self.workspaces.get_mut(index)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_workspace().and_then(Workspace::active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.active_workspace_mut().and_then(Workspace::active_tab_mut)
    }

    pub fn focused_terminal(&self) -> Option<&str> {
        self.active_tab().map(|tab| tab.focused.as_str())
    }

    /// All terminals referenced by any workspace, tab or pane.
    pub fn pane_terminals(&self) -> Vec<String> {
        fn walk(node: &Node, out: &mut Vec<String>) {
            match node {
                Node::Pane { terminal } => out.push(terminal.clone()),
                Node::Split { left, right, .. } => {
                    walk(left, out);
                    walk(right, out);
                }
            }
        }
        let mut out = Vec::new();
        for workspace in &self.workspaces {
            for tab in &workspace.tabs {
                walk(&tab.root, &mut out);
            }
        }
        out
    }

    /// Keeps active indices valid and ratios clamped.
    pub fn normalize(&mut self) -> bool {
        let mut changed = false;
        if self.workspaces.is_empty() {
            if self.active_workspace != 0 {
                self.active_workspace = 0;
                changed = true;
            }
            return changed;
        }
        if self.active_workspace >= self.workspaces.len() {
            self.active_workspace = self.workspaces.len() - 1;
            changed = true;
        }
        for workspace in &mut self.workspaces {
            if !workspace.tabs.is_empty() && workspace.active_tab >= workspace.tabs.len() {
                workspace.active_tab = workspace.tabs.len() - 1;
                changed = true;
            }
            for tab in &mut workspace.tabs {
                changed |= normalize_ratios(&mut tab.root);
            }
        }
        changed
    }

    /// Splits the focused pane of the active tab, putting the new terminal on
    /// the right (Vertical) or bottom (Horizontal) and focusing it.
    pub fn split_focused(&mut self, axis: Axis, new_terminal: String) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let focused = tab.focused.clone();
        if !split_node(&mut tab.root, &focused, axis, &new_terminal) {
            return false;
        }
        tab.focused = new_terminal;
        true
    }

    /// Removes `terminal` anywhere in the layout, collapsing a split to its
    /// surviving sibling and removing empty tabs/workspaces.
    pub fn close_pane(&mut self, terminal: &str) -> bool {
        let Some((wi, ti)) = self.locate(terminal) else {
            return false;
        };
        let tab = &mut self.workspaces[wi].tabs[ti];
        let placeholder = Node::pane(String::new());
        let root = std::mem::replace(&mut tab.root, placeholder);
        let (new_root, found) = remove_node(root, terminal);
        if !found {
            return false;
        }
        match new_root {
            Some(new_root) => {
                tab.root = new_root;
                if tab.focused == terminal || !node_contains(&tab.root, &tab.focused) {
                    tab.focused = first_pane(&tab.root).unwrap_or_default();
                }
            }
            None => {
                self.workspaces[wi].tabs.remove(ti);
                if self.workspaces[wi].tabs.is_empty() {
                    self.workspaces.remove(wi);
                    if wi < self.active_workspace {
                        self.active_workspace -= 1;
                    }
                    if self.active_workspace >= self.workspaces.len() {
                        self.active_workspace = self.workspaces.len().saturating_sub(1);
                    }
                } else {
                    let workspace = &mut self.workspaces[wi];
                    if ti < workspace.active_tab {
                        workspace.active_tab -= 1;
                    }
                    if workspace.active_tab >= workspace.tabs.len() {
                        workspace.active_tab = workspace.tabs.len() - 1;
                    }
                }
            }
        }
        true
    }

    /// Renames a tab; a blank title or a bad index changes nothing.
    pub fn rename_tab(&mut self, workspace: usize, tab: usize, title: impl Into<String>) -> bool {
        let title = title.into();
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        let Some(workspace) = self.workspaces.get_mut(workspace) else {
            return false;
        };
        let Some(tab) = workspace.tabs.get_mut(tab) else {
            return false;
        };
        tab.title = title.to_string();
        true
    }

    /// Renames a workspace; a blank name or a bad index changes nothing.
    pub fn rename_workspace(&mut self, workspace: usize, name: impl Into<String>) -> bool {
        let name = name.into();
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let Some(workspace) = self.workspaces.get_mut(workspace) else {
            return false;
        };
        workspace.name = name.to_string();
        true
    }

    /// Every terminal inside one workspace, in tab and pane order.
    pub fn workspace_terminals(&self, workspace: usize) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(workspace) = self.workspaces.get(workspace) {
            for tab in &workspace.tabs {
                out.extend(node_terminals(&tab.root));
            }
        }
        out
    }

    /// Removes a whole workspace and returns the terminals it held.
    pub fn close_workspace(&mut self, workspace: usize) -> Vec<String> {
        if workspace >= self.workspaces.len() {
            return Vec::new();
        }
        let terminals = self.workspace_terminals(workspace);
        self.workspaces.remove(workspace);
        if workspace < self.active_workspace {
            self.active_workspace -= 1;
        }
        if self.active_workspace >= self.workspaces.len() {
            self.active_workspace = self.workspaces.len().saturating_sub(1);
        }
        self.normalize();
        terminals
    }

    /// Moves focus to the geometrically nearest pane in `dir`.
    pub fn move_focus(&mut self, dir: Direction, area: Rect) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let rects = pane_rects(&tab.root, area);
        let Some((current_terminal, current)) = rects.iter().find(|(terminal, _)| *terminal == tab.focused).cloned()
        else {
            return false;
        };
        let current_bottom = current.y.saturating_add(current.height);
        let current_right = current.x.saturating_add(current.width);
        let current_cx = i64::from(current.x) * 2 + i64::from(current.width);
        let current_cy = i64::from(current.y) * 2 + i64::from(current.height);

        let mut best: Option<(u64, String)> = None;
        for (terminal, rect) in rects {
            if terminal == current_terminal {
                continue;
            }
            let bottom = rect.y.saturating_add(rect.height);
            let right = rect.x.saturating_add(rect.width);
            let (along, overlap, perpendicular) = match dir {
                Direction::Left => {
                    if right > current.x {
                        continue;
                    }
                    let overlap = overlap_len(rect.y, bottom, current.y, current_bottom);
                    let other_cy = i64::from(rect.y) * 2 + i64::from(rect.height);
                    (current.x - right, overlap, (current_cy - other_cy).unsigned_abs())
                }
                Direction::Right => {
                    if rect.x < current_right {
                        continue;
                    }
                    let overlap = overlap_len(rect.y, bottom, current.y, current_bottom);
                    let other_cy = i64::from(rect.y) * 2 + i64::from(rect.height);
                    (rect.x - current_right, overlap, (current_cy - other_cy).unsigned_abs())
                }
                Direction::Up => {
                    if bottom > current.y {
                        continue;
                    }
                    let overlap = overlap_len(rect.x, right, current.x, current_right);
                    let other_cx = i64::from(rect.x) * 2 + i64::from(rect.width);
                    (current.y - bottom, overlap, (current_cx - other_cx).unsigned_abs())
                }
                Direction::Down => {
                    if rect.y < current_bottom {
                        continue;
                    }
                    let overlap = overlap_len(rect.x, right, current.x, current_right);
                    let other_cx = i64::from(rect.x) * 2 + i64::from(rect.width);
                    (rect.y - current_bottom, overlap, (current_cx - other_cx).unsigned_abs())
                }
            };
            let penalty = if overlap > 0 { 0 } else { 1_000_000 };
            let score = penalty + u64::from(along) * 1000 + perpendicular;
            if best.as_ref().is_none_or(|(best_score, _)| score < *best_score) {
                best = Some((score, terminal));
            }
        }
        if let Some((_, terminal)) = best {
            tab.focused = terminal;
            true
        } else {
            false
        }
    }

    /// Prunes panes whose terminal is no longer live and adopts live terminals
    /// not present in the layout. Jarvis sessions get their own `Jarvis`
    /// workspace; other external terminals become tabs.
    pub fn reconcile(&mut self, live_terminals: &[TerminalMeta]) -> bool {
        let live: HashMap<&str, &TerminalMeta> =
            live_terminals.iter().filter(|t| t.is_live()).map(|t| (t.address.as_str(), t)).collect();
        let mut changed = false;

        let stale: Vec<String> =
            self.pane_terminals().into_iter().filter(|terminal| !live.contains_key(terminal.as_str())).collect();
        for terminal in stale {
            changed |= self.close_pane(&terminal);
        }

        let mut known: Vec<String> = self.pane_terminals();
        for meta in live_terminals.iter().filter(|t| t.is_live()) {
            if known.iter().any(|address| address == &meta.address) {
                continue;
            }
            if let Some(session) = meta.jarvis_session() {
                let workspace_index = self.workspaces.iter().position(|w| w.name == "Jarvis").unwrap_or_else(|| {
                    let id = unique_id("jarvis", self.workspaces.iter().map(|w| w.id.as_str()));
                    self.workspaces.push(Workspace { id, name: "Jarvis".into(), tabs: Vec::new(), active_tab: 0 });
                    self.workspaces.len() - 1
                });
                let workspace = &mut self.workspaces[workspace_index];
                let title = if session.trim().is_empty() { meta.display_label() } else { session.to_string() };
                let tab_id =
                    unique_id(&format!("jarvis-{}", meta.address), workspace.tabs.iter().map(|t| t.id.as_str()));
                let was_empty = workspace.tabs.is_empty();
                workspace.tabs.push(Tab::new(tab_id, title, meta.address.clone()));
                if was_empty || workspace_index == self.active_workspace {
                    workspace.active_tab = workspace.tabs.len() - 1;
                }
            } else {
                if self.workspaces.is_empty() {
                    self.workspaces.push(Workspace {
                        id: "main".into(),
                        name: workspace_name_for_cwd(meta.effective_cwd()),
                        tabs: Vec::new(),
                        active_tab: 0,
                    });
                    self.active_workspace = 0;
                }
                let wi = self.active_workspace.min(self.workspaces.len() - 1);
                let workspace = &mut self.workspaces[wi];
                let tab_id = unique_id(&format!("tab-{}", meta.address), workspace.tabs.iter().map(|t| t.id.as_str()));
                let title = meta.display_label();
                let was_empty = workspace.tabs.is_empty();
                workspace.tabs.push(Tab::new(tab_id, title, meta.address.clone()));
                if was_empty {
                    workspace.active_tab = workspace.tabs.len() - 1;
                }
            }
            known.push(meta.address.clone());
            changed = true;
        }
        changed |= self.normalize();
        changed
    }

    fn locate(&self, terminal: &str) -> Option<(usize, usize)> {
        for (wi, workspace) in self.workspaces.iter().enumerate() {
            for (ti, tab) in workspace.tabs.iter().enumerate() {
                if node_contains(&tab.root, terminal) {
                    return Some((wi, ti));
                }
            }
        }
        None
    }
}

fn node_terminals(node: &Node) -> Vec<String> {
    match node {
        Node::Pane { terminal } => vec![terminal.clone()],
        Node::Split { left, right, .. } => {
            let mut out = node_terminals(left);
            out.extend(node_terminals(right));
            out
        }
    }
}

fn unique_id<'a>(base: &str, existing: impl Iterator<Item = &'a str>) -> String {
    let used: Vec<&str> = existing.collect();
    if !used.contains(&base) {
        return base.to_string();
    }
    for n in 2.. {
        let candidate = format!("{base}-{n}");
        if !used.iter().any(|id| *id == candidate) {
            return candidate;
        }
    }
    unreachable!("an id suffix always exists")
}

fn normalize_ratios(node: &mut Node) -> bool {
    match node {
        Node::Pane { .. } => false,
        Node::Split { ratio, left, right, .. } => {
            let clamped = clamp_ratio(*ratio);
            let changed = clamped != *ratio;
            *ratio = clamped;
            changed || normalize_ratios(left) || normalize_ratios(right)
        }
    }
}

fn split_rect(area: Rect, axis: Axis, ratio: u16) -> (Rect, Rect) {
    let ratio = u32::from(clamp_ratio(ratio));
    match axis {
        Axis::Vertical => {
            let left_width = (u32::from(area.width) * ratio / 100) as u16;
            let right_width = area.width.saturating_sub(left_width);
            (
                Rect::new(area.x, area.y, left_width, area.height),
                Rect::new(area.x.saturating_add(left_width), area.y, right_width, area.height),
            )
        }
        Axis::Horizontal => {
            let top_height = (u32::from(area.height) * ratio / 100) as u16;
            let bottom_height = area.height.saturating_sub(top_height);
            (
                Rect::new(area.x, area.y, area.width, top_height),
                Rect::new(area.x, area.y.saturating_add(top_height), area.width, bottom_height),
            )
        }
    }
}

fn split_rect_gapped(area: Rect, axis: Axis, ratio: u16, gaps: bool) -> (Rect, Rect) {
    if !gaps {
        return split_rect(area, axis, ratio);
    }
    let ratio = u32::from(clamp_ratio(ratio));
    match axis {
        Axis::Vertical => {
            if area.width < 3 {
                return split_rect(area, axis, ratio as u16);
            }
            let usable = area.width - 1;
            let left_width = ((u32::from(usable) * ratio / 100) as u16).clamp(1, usable - 1);
            let right_width = usable - left_width;
            (
                Rect::new(area.x, area.y, left_width, area.height),
                Rect::new(area.x.saturating_add(left_width).saturating_add(1), area.y, right_width, area.height),
            )
        }
        Axis::Horizontal => {
            if area.height < 3 {
                return split_rect(area, axis, ratio as u16);
            }
            let usable = area.height - 1;
            let top_height = ((u32::from(usable) * ratio / 100) as u16).clamp(1, usable - 1);
            let bottom_height = usable - top_height;
            (
                Rect::new(area.x, area.y, area.width, top_height),
                Rect::new(area.x, area.y.saturating_add(top_height).saturating_add(1), area.width, bottom_height),
            )
        }
    }
}

/// Deterministic pane rectangles in reading order (left/top before right/bottom).
pub fn pane_rects(node: &Node, area: Rect) -> Vec<(String, Rect)> {
    pane_rects_with_gaps(node, area, false)
}

/// Pane rectangles, optionally reserving one hairline cell between splits.
pub fn pane_rects_with_gaps(node: &Node, area: Rect, gaps: bool) -> Vec<(String, Rect)> {
    let mut out = Vec::new();
    fn walk(node: &Node, area: Rect, gaps: bool, out: &mut Vec<(String, Rect)>) {
        match node {
            Node::Pane { terminal } => out.push((terminal.clone(), area)),
            Node::Split { axis, ratio, left, right } => {
                let (left_area, right_area) = split_rect_gapped(area, *axis, *ratio, gaps);
                walk(left, left_area, gaps, out);
                walk(right, right_area, gaps, out);
            }
        }
    }
    walk(node, area, gaps, &mut out);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneDivider {
    pub rect: Rect,
    pub axis: Axis,
    pub active: bool,
}

/// One-cell divider rectangles between borderless split panes.
pub fn pane_dividers(node: &Node, area: Rect, focused: &str) -> Vec<PaneDivider> {
    let mut out = Vec::new();
    fn walk(node: &Node, area: Rect, focused: &str, out: &mut Vec<PaneDivider>) {
        match node {
            Node::Pane { .. } => {}
            Node::Split { axis, ratio, left, right } => {
                let (left_area, right_area) = split_rect_gapped(area, *axis, *ratio, true);
                let rect = match axis {
                    Axis::Vertical => Rect::new(left_area.x.saturating_add(left_area.width), area.y, 1, area.height),
                    Axis::Horizontal => Rect::new(area.x, left_area.y.saturating_add(left_area.height), area.width, 1),
                };
                let active = node_contains(left, focused) || node_contains(right, focused);
                out.push(PaneDivider { rect, axis: *axis, active });
                walk(left, left_area, focused, out);
                walk(right, right_area, focused, out);
            }
        }
    }
    walk(node, area, focused, &mut out);
    out
}

fn node_contains(node: &Node, terminal: &str) -> bool {
    match node {
        Node::Pane { terminal: at } => at == terminal,
        Node::Split { left, right, .. } => node_contains(left, terminal) || node_contains(right, terminal),
    }
}

fn first_pane(node: &Node) -> Option<String> {
    match node {
        Node::Pane { terminal } => Some(terminal.clone()),
        Node::Split { left, right, .. } => first_pane(left).or_else(|| first_pane(right)),
    }
}

fn split_node(node: &mut Node, target: &str, axis: Axis, new_terminal: &str) -> bool {
    match node {
        Node::Pane { terminal } if terminal == target => {
            let old = terminal.clone();
            *node = Node::Split {
                axis,
                ratio: DEFAULT_RATIO,
                left: Box::new(Node::pane(old)),
                right: Box::new(Node::pane(new_terminal)),
            };
            true
        }
        Node::Pane { .. } => false,
        Node::Split { left, right, .. } => {
            split_node(left, target, axis, new_terminal) || split_node(right, target, axis, new_terminal)
        }
    }
}

fn remove_node(node: Node, target: &str) -> (Option<Node>, bool) {
    match node {
        Node::Pane { terminal } => {
            let found = terminal == target;
            (if found { None } else { Some(Node::Pane { terminal }) }, found)
        }
        Node::Split { axis, ratio, left, right } => {
            let (left_new, found_left) = remove_node(*left, target);
            if found_left {
                return match left_new {
                    Some(left_node) => (Some(Node::Split { axis, ratio, left: Box::new(left_node), right }), true),
                    None => (Some(*right), true),
                };
            }
            let left = Box::new(left_new.expect("left survives when target is not in it"));
            let (right_new, found_right) = remove_node(*right, target);
            if found_right {
                return match right_new {
                    Some(right_node) => (Some(Node::Split { axis, ratio, left, right: Box::new(right_node) }), true),
                    None => (Some(*left), true),
                };
            }
            (
                Some(Node::Split {
                    axis,
                    ratio,
                    left,
                    right: Box::new(right_new.expect("right survives when target is not in it")),
                }),
                false,
            )
        }
    }
}

fn overlap_len(a_start: u16, a_end: u16, b_start: u16, b_end: u16) -> u16 {
    let start = a_start.max(b_start);
    let end = a_end.min(b_end);
    end.saturating_sub(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn meta(address: &str, labels: &[(&str, &str)]) -> TerminalMeta {
        TerminalMeta {
            address: address.into(),
            state: "live".into(),
            labels: labels.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect::<BTreeMap<_, _>>(),
            cols: 80,
            rows: 24,
            ..Default::default()
        }
    }

    fn loaded() -> LayoutState {
        let mut layout = LayoutState::default();
        layout.workspaces.push(Workspace::new("main", "main", Tab::new("t1", "main", "t1")));
        layout
    }

    #[test]
    fn pane_rects_splits_left_right_and_top_bottom_with_clamped_ratio() {
        let area = Rect::new(0, 0, 100, 30);
        let vertical = Node::split(Axis::Vertical, 50, Node::pane("a"), Node::pane("b"));
        let rects = pane_rects(&vertical, area);
        assert_eq!(rects[0], ("a".into(), Rect::new(0, 0, 50, 30)));
        assert_eq!(rects[1], ("b".into(), Rect::new(50, 0, 50, 30)));

        let horizontal = Node::split(Axis::Horizontal, 5, Node::pane("top"), Node::pane("bottom"));
        let rects = pane_rects(&horizontal, area);
        assert_eq!(rects[0].1, Rect::new(0, 0, 100, 4), "ratio clamps to 15%");
        assert_eq!(rects[1].1, Rect::new(0, 4, 100, 26));

        let nested = Node::split(
            Axis::Vertical,
            50,
            Node::pane("left"),
            Node::split(Axis::Horizontal, 50, Node::pane("right-top"), Node::pane("right-bottom")),
        );
        let rects = pane_rects(&nested, area);
        let names: Vec<&str> = rects.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["left", "right-top", "right-bottom"]);
        assert_eq!(rects[0].1, Rect::new(0, 0, 50, 30));
        assert_eq!(rects[1].1, Rect::new(50, 0, 50, 15));
        assert_eq!(rects[2].1, Rect::new(50, 15, 50, 15));
    }

    #[test]
    fn split_focused_splits_vertical_and_horizontal_and_focuses_new_pane() {
        let mut layout = loaded();
        assert!(layout.split_focused(Axis::Vertical, "t2".into()));
        let tab = layout.active_tab().unwrap();
        assert_eq!(tab.focused, "t2");
        assert_eq!(tab.root, Node::split(Axis::Vertical, 50, Node::pane("t1"), Node::pane("t2")));
        assert!(layout.split_focused(Axis::Horizontal, "t3".into()));
        let tab = layout.active_tab().unwrap();
        assert_eq!(tab.focused, "t3");
        let rects = pane_rects(&tab.root, Rect::new(0, 0, 100, 40));
        assert_eq!(rects[0], ("t1".into(), Rect::new(0, 0, 50, 40)));
        assert_eq!(rects[1], ("t2".into(), Rect::new(50, 0, 50, 20)));
        assert_eq!(rects[2], ("t3".into(), Rect::new(50, 20, 50, 20)));

        let mut empty = LayoutState::default();
        assert!(!empty.split_focused(Axis::Vertical, "x".into()));
    }

    #[test]
    fn close_pane_collapses_split_and_removes_empty_tab_and_workspace() {
        let mut layout = loaded();
        assert!(layout.split_focused(Axis::Vertical, "t2".into()));
        assert!(layout.split_focused(Axis::Horizontal, "t3".into()));
        assert!(layout.close_pane("t3"));
        assert_eq!(layout.active_tab().unwrap().focused, "t1");
        assert_eq!(
            layout.active_tab().unwrap().root,
            Node::split(Axis::Vertical, 50, Node::pane("t1"), Node::pane("t2"))
        );
        assert!(!layout.close_pane("missing"));

        assert!(layout.close_pane("t2"));
        assert_eq!(layout.active_tab().unwrap().root, Node::pane("t1"));
        assert!(layout.close_pane("t1"));
        assert!(layout.workspaces.is_empty());
        assert_eq!(layout.active_workspace, 0);
    }

    #[test]
    fn close_focused_pane_moves_focus_to_surviving_sibling() {
        let mut layout = loaded();
        layout.split_focused(Axis::Vertical, "t2".into());
        assert!(layout.close_pane("t2"));
        assert_eq!(layout.focused_terminal(), Some("t1"));
    }

    #[test]
    fn move_focus_follows_geometry_in_all_four_directions() {
        let mut tab = Tab::new("t", "t", "left");
        tab.root = Node::split(
            Axis::Vertical,
            50,
            Node::pane("left"),
            Node::split(Axis::Horizontal, 25, Node::pane("right-top"), Node::pane("right-bottom")),
        );
        let mut layout = LayoutState::default();
        layout.workspaces.push(Workspace::new("main", "main", tab));
        // left | (right-top / right-bottom), focus starts on left.
        let area = Rect::new(0, 0, 100, 40);
        assert!(layout.move_focus(Direction::Right, area));
        assert_eq!(layout.focused_terminal(), Some("right-bottom"));
        assert!(layout.move_focus(Direction::Up, area));
        assert_eq!(layout.focused_terminal(), Some("right-top"));
        assert!(layout.move_focus(Direction::Down, area));
        assert_eq!(layout.focused_terminal(), Some("right-bottom"));
        assert!(!layout.move_focus(Direction::Right, area));
        assert!(!layout.move_focus(Direction::Down, area));
        assert!(layout.move_focus(Direction::Left, area));
        assert_eq!(layout.focused_terminal(), Some("left"));
        assert!(!layout.move_focus(Direction::Left, area));
        assert!(!layout.move_focus(Direction::Up, area));
    }

    #[test]
    fn layout_round_trips_through_json_and_clamps_loaded_ratio() {
        let mut layout = loaded();
        layout.show_sidebar = false;
        layout.split_focused(Axis::Horizontal, "t2".into());
        layout.workspaces.push(Workspace::new("jarvis", "Jarvis", Tab::new("j1", "sess", "t9")));
        layout.active_workspace = 1;

        let json = serde_json::to_string(&layout).unwrap();
        let decoded: LayoutState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, layout);

        let raw = r#"{
            "workspaces": [{
                "id": "w", "name": "w", "active_tab": 0,
                "tabs": [{
                    "id": "t", "title": "t", "focused": "a",
                    "root": {
                        "kind": "split", "axis": "vertical", "ratio": 200,
                        "left": {"kind": "pane", "terminal": "a"},
                        "right": {"kind": "pane", "terminal": "b"}
                    }
                }]
            }],
            "active_workspace": 0
        }"#;
        let decoded: LayoutState = serde_json::from_str(raw).unwrap();
        assert!(decoded.show_sidebar, "missing sidebar defaults to visible");
        match &decoded.workspaces[0].tabs[0].root {
            Node::Split { ratio, .. } => assert_eq!(*ratio, MAX_RATIO),
            _ => panic!("expected split"),
        }
    }

    #[test]
    fn reconcile_prunes_dead_panes_and_adopts_jarvis_and_external_terminals() {
        let mut layout = loaded();
        layout.split_focused(Axis::Vertical, "t_gone".into());
        let live = vec![meta("t1", &[]), meta("t2", &[("jarvis_session", "sess_demo")]), meta("t3", &[])];
        assert!(layout.reconcile(&live));
        let terminals = layout.pane_terminals();
        assert!(!terminals.contains(&"t_gone".to_string()));
        assert!(terminals.contains(&"t1".to_string()));
        assert!(terminals.contains(&"t2".to_string()));
        assert!(terminals.contains(&"t3".to_string()));

        let jarvis = layout.workspaces.iter().find(|w| w.name == "Jarvis").expect("Jarvis workspace");
        assert_eq!(jarvis.tabs.len(), 1);
        assert_eq!(jarvis.tabs[0].title, "sess_demo");
        assert_eq!(jarvis.tabs[0].root, Node::pane("t2"));

        let main = layout.workspaces.iter().find(|w| w.name == "main").unwrap();
        assert!(main.tabs.iter().any(|tab| tab.root == Node::pane("t3") || tab.root == Node::pane("t1")));
        assert!(!layout.reconcile(&live), "second reconcile is idempotent");
        let jarvis_count = layout.workspaces.iter().filter(|w| w.name == "Jarvis").count();
        assert_eq!(jarvis_count, 1);
    }

    #[test]
    fn workspace_name_from_cwd_uses_basename_home_and_fallbacks() {
        let home = Some("/home/tester");
        assert_eq!(workspace_name_from_cwd(Some("/home/tester/project"), home), "project");
        assert_eq!(workspace_name_from_cwd(Some("/home/tester/project///"), home), "project");
        assert_eq!(workspace_name_from_cwd(Some("  /home/tester/project/  "), home), "project");
        assert_eq!(workspace_name_from_cwd(Some("/home/tester"), home), "~");
        assert_eq!(workspace_name_from_cwd(Some("/home/tester/"), Some("/home/tester/")), "~");
        assert_eq!(workspace_name_from_cwd(Some("/home/tester/src"), home), "src");
        assert_eq!(workspace_name_from_cwd(Some("/"), home), "/");
        assert_eq!(workspace_name_from_cwd(Some("///"), home), "/");
        assert_eq!(workspace_name_from_cwd(Some("~"), home), "~");
        assert_eq!(workspace_name_from_cwd(None, home), "main");
        assert_eq!(workspace_name_from_cwd(Some(""), home), "main");
        assert_eq!(workspace_name_from_cwd(Some("   "), home), "main");
        assert_eq!(workspace_name_from_cwd(Some("."), home), "main");
    }

    #[test]
    fn reconcile_names_an_initial_workspace_from_cwd_and_foreground_cwd() {
        let mut layout = LayoutState::default();
        let mut launch = meta("t1", &[]);
        launch.cwd = "/term-ui-test/launch-dir".into();
        assert!(layout.reconcile(&[launch]));
        assert_eq!(layout.workspaces[0].id, "main");
        assert_eq!(layout.workspaces[0].name, "launch-dir");

        let mut layout = LayoutState::default();
        let mut foreground = meta("t2", &[]);
        foreground.cwd = "/term-ui-test/launch-dir".into();
        foreground.foreground_cwd = Some("/term-ui-test/foreground-dir".into());
        assert!(layout.reconcile(&[foreground]));
        assert_eq!(layout.workspaces[0].id, "main");
        assert_eq!(layout.workspaces[0].name, "foreground-dir");
    }

    #[test]
    fn reconcile_creates_a_workspace_from_an_empty_layout() {
        let mut layout = LayoutState::default();
        let live = vec![meta("t7", &[("jarvis_session", "session-1")])];
        assert!(layout.reconcile(&live));
        assert_eq!(layout.workspaces.len(), 1);
        assert_eq!(layout.workspaces[0].name, "Jarvis");
        assert_eq!(layout.workspaces[0].tabs[0].title, "session-1");
        assert_eq!(layout.focused_terminal(), Some("t7"));
    }

    #[test]
    fn rename_tab_and_workspace_apply_trimmed_names_and_reject_blank_ones() {
        let mut layout = loaded();
        layout.workspaces.push(Workspace::new("two", "logs", Tab::new("t2", "tail", "t2")));

        assert!(layout.rename_tab(0, 0, "  deploy logs  "));
        assert_eq!(layout.workspaces[0].tabs[0].title, "deploy logs");
        assert!(layout.rename_workspace(1, "sessions"));
        assert_eq!(layout.workspaces[1].name, "sessions");

        assert!(!layout.rename_tab(0, 0, "   "), "blank titles are ignored");
        assert_eq!(layout.workspaces[0].tabs[0].title, "deploy logs");
        assert!(!layout.rename_workspace(0, ""), "blank names are ignored");
        assert_eq!(layout.workspaces[0].name, "main");
        assert!(!layout.rename_tab(9, 9, "nowhere"));
        assert!(!layout.rename_workspace(9, "nowhere"));
    }

    #[test]
    fn close_workspace_reports_its_terminals_and_keeps_the_active_index_valid() {
        let mut layout = loaded();
        layout.workspaces[0].tabs[0].root = Node::split(Axis::Vertical, 50, Node::pane("t1"), Node::pane("t2"));
        layout.workspaces.push(Workspace::new("two", "logs", Tab::new("t3", "logs", "t3")));
        layout.active_workspace = 1;

        assert_eq!(layout.workspace_terminals(0), vec!["t1".to_string(), "t2".to_string()]);
        assert_eq!(layout.close_workspace(0), vec!["t1".to_string(), "t2".to_string()]);
        assert_eq!(layout.workspaces.len(), 1);
        assert_eq!(layout.workspaces[0].name, "logs");
        assert_eq!(layout.active_workspace, 0, "closing an earlier workspace shifts the index down");
        assert_eq!(layout.focused_terminal(), Some("t3"));

        assert!(layout.close_workspace(0).contains(&"t3".to_string()));
        assert!(layout.workspaces.is_empty());
        assert_eq!(layout.active_workspace, 0);
        assert!(layout.close_workspace(0).is_empty(), "closing a missing workspace does nothing");
    }
}
