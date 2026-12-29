//! susuharai-core: scan a directory tree, match it against cleanup rules and
//! produce explained suggestions.
//!
//! The GUI, the CLI and AI agents all use this crate, so every result is
//! plain, serializable data.

pub mod alerts;
pub mod clean;
pub mod format;
pub mod history;
pub mod progress;
pub mod rules;
pub mod scan;
pub mod suggest;
pub mod treemap;
