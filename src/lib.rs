//! DisplayStretch — GPU geometric pre-compensation for LED walls on Windows.
//!
//! The crate is intentionally Windows-only. All `unsafe` Win32 / COM / D3D11
//! calls live under `platform`, `hotkey`, `ui` and the engine's window glue;
//! the geometry and persistence modules are safe, deterministic Rust.

#![cfg_attr(not(windows), allow(unused))]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::field_reassign_with_default)]

#[cfg(not(windows))]
compile_error!("DisplayStretch targets Windows 10 (2004+) / Windows 11 x64 only.");

pub mod calibration;
pub mod engine;
pub mod hotkey;
pub mod logging;
pub mod model;
pub mod platform;
pub mod profile_store;
pub mod ui;
