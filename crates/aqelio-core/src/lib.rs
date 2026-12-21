//! Shared, platform-free logic for aqelio.
//!
//! `postprocess` and `resample` are ported from picc
//! (https://github.com/andelf/picc, MIT OR Apache-2.0), as are the session
//! atomics and hotkey state machines (re-shaped for the Hyprland lua bridge).

pub mod config;
pub mod hotkey;
pub mod httpengine;
pub mod models;
pub mod paths;
pub mod postprocess;
pub mod protocol;
pub mod resample;
pub mod session;
pub mod wav;

pub use postprocess::{apply_dictation_transforms, DictationOptions};
