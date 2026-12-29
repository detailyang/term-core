//! `term` (crate `term-ui`): a multi-workspace, multi-tab, split-pane TUI for term-core.

pub mod app;
pub mod client;
pub mod input;
pub mod layout;
pub mod render;

pub use app::App;
pub use client::{AttachHandle, CoreEvent, TermCoreClient, TerminalMeta};
pub use layout::{Axis, Direction, LayoutState, Node, Tab, Workspace};
