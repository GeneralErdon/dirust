//! `dirust-core`: the engine behind `dirust`.
//!
//! This crate never prints, prompts, reads stdin or exits the process. It takes
//! plain structs and returns typed, serializable results so any interface (CLI,
//! Tauri) can render them.
#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod classify;
pub mod config;
pub mod execute;
pub mod fsops;
pub mod journal;
pub mod names;
pub mod organize;
pub mod pathcodec;
pub mod paths;
pub mod pins;
pub mod plan;
pub mod plan_store;
pub mod profile;
pub mod progress;
pub mod session;
pub mod template;
pub mod undo;
pub mod usage;
