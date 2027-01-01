//! Clippa: one executable, several short-lived roles. See docs/ARCHITECTURE.md.
#![deny(clippy::undocumented_unsafe_blocks)]
pub mod capture;
pub mod clipboard;
pub mod codec;
pub mod config;
pub mod editor;
pub mod gfx;
pub mod history;
pub mod host;
pub mod image;
pub mod output;
pub mod overlay;
pub mod pin;
pub mod resident;
pub mod settings;
pub mod system;
pub mod theme;
pub mod toast;
pub mod ui;
pub mod uia;
pub mod win;
pub mod worker;
