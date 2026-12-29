//! `term` (crate `term-ui`): a multi-workspace, multi-tab, split-pane TUI for term-core.

pub mod app;
pub mod client;
pub mod config;
pub mod input;
pub mod jarvis;
pub mod layout;
pub mod render;

pub use app::App;
pub use client::{
    AttachHandle, CoreEvent, TermCoreClient, TerminalMeta, connect_or_start_core, is_stale_holder_error,
    resolve_core_bin, restart_core,
};
pub use config::{Config, ThemePalette};
pub use input::{KeyAction, KeyChord, Keymap};
pub use jarvis::{JarvisBridge, JarvisConfig, JarvisEvent, LockInfo};
pub use layout::{Axis, Direction, LayoutState, Node, Tab, Workspace};
