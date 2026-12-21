//! Polling of the `glow_state` command over the aqelio control socket.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Map, Value};
use tracing::{debug, warn};

use aqelio_core::protocol::{request, Client};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    Recording,
    Transcribing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    EdgeGlow,
    Pill,
    None,
}

/// One `glow_state` reply.
#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    pub phase: Phase,
    pub seconds: f64,
    pub rms: f32,
    pub show: bool,
    pub style: Style,
    pub recording_limit_warning_age: Option<f32>,
}

impl Snapshot {
    /// Nothing to display (daemon unreachable / `show:false` / style none).
    pub fn hidden() -> Self {
        Snapshot {
            phase: Phase::Idle,
            seconds: 0.0,
            rms: 0.0,
            show: false,
            style: Style::None,
            recording_limit_warning_age: None,
        }
    }

    /// True while something must be drawn (glow or pill).
    pub fn active(&self) -> bool {
        self.show && self.style != Style::None && self.phase != Phase::Idle
    }
}

/// Lenient parse of a `{"ok":true,"phase":...,"seconds":...,"rms":...,
/// "show":...,"style":...}` reply; anything unrecognized means hidden.
pub fn parse_state(reply: &Value) -> Snapshot {
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return Snapshot::hidden();
    }
    let phase = match reply.get("phase").and_then(Value::as_str) {
        Some("recording") => Phase::Recording,
        Some("transcribing") => Phase::Transcribing,
        _ => Phase::Idle,
    };
    let seconds = reply.get("seconds").and_then(Value::as_f64).unwrap_or(0.0);
    let rms = reply
        .get("rms")
        .and_then(Value::as_f64)
        .map(|r| r.clamp(0.0, 1.0) as f32)
        .unwrap_or(0.0);
    let show = reply.get("show").and_then(Value::as_bool).unwrap_or(true);
    let style = match reply.get("style").and_then(Value::as_str) {
        Some("pill") => Style::Pill,
        Some("none") => Style::None,
        _ => Style::EdgeGlow,
    };
    Snapshot {
        phase,
        seconds,
        rms,
        show,
        style,
        recording_limit_warning_age: reply
            .get("recordingLimitWarningAge")
            .and_then(Value::as_f64)
            .map(|age| age as f32),
    }
}

/// Blocking `glow_state` client with reconnect-on-error. The caller decides
/// how often to poll (30 Hz visible / 4 Hz hidden).
pub struct Daemon {
    path: PathBuf,
    client: Option<Client>,
    warned: bool,
}

impl Daemon {
    pub fn new(path: PathBuf) -> Self {
        Daemon {
            path,
            client: None,
            warned: false,
        }
    }

    /// Poll once; returns the current snapshot or `hidden()` on any error
    /// (the connection is dropped and re-established on the next poll).
    pub fn poll(&mut self) -> Snapshot {
        if self.client.is_none() {
            match Client::connect(&self.path) {
                Ok(mut c) => {
                    // Never let a wedged daemon stall the wayland loop.
                    let _ = c.set_timeout(Duration::from_millis(150));
                    self.client = Some(c);
                }
                Err(e) => {
                    if !self.warned {
                        warn!(target: "aqelio_glow", "cannot reach aqeliod ({}): {e:#}", self.path.display());
                        self.warned = true;
                    }
                    return Snapshot::hidden();
                }
            }
        }
        match self
            .client
            .as_mut()
            .expect("just connected")
            .call_ok(request("glow_state", Map::new()))
        {
            Ok(reply) => {
                self.warned = false;
                parse_state(&reply)
            }
            Err(e) => {
                debug!(target: "aqelio_glow", "glow_state failed, reconnecting: {e:#}");
                self.client = None;
                Snapshot::hidden()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recording_reply() {
        let v: Value = serde_json::from_str(
            r#"{"ok":true,"phase":"recording","seconds":3.2,"rms":0.42,"show":true,"style":"edgeGlow"}"#,
        )
        .unwrap();
        let s = parse_state(&v);
        assert_eq!(s.phase, Phase::Recording);
        assert!((s.seconds - 3.2).abs() < 1e-9);
        assert!((s.rms - 0.42).abs() < 1e-6);
        assert!(s.show);
        assert_eq!(s.style, Style::EdgeGlow);
        assert!(s.active());
    }

    #[test]
    fn parses_transcribing_pill_and_hidden() {
        let v: Value = serde_json::from_str(
            r#"{"ok":true,"phase":"transcribing","seconds":12.0,"rms":0.0,"show":true,"style":"pill"}"#,
        )
        .unwrap();
        let s = parse_state(&v);
        assert_eq!(s.phase, Phase::Transcribing);
        assert_eq!(s.style, Style::Pill);
        assert!(s.active());

        let v: Value = serde_json::from_str(
            r#"{"ok":true,"phase":"recording","seconds":1.0,"rms":0.5,"show":false,"style":"edgeGlow"}"#,
        )
        .unwrap();
        assert!(!parse_state(&v).active(), "show:false behaves like none");

        let v: Value = serde_json::from_str(
            r#"{"ok":true,"phase":"idle","seconds":0.0,"rms":0.0,"show":true,"style":"none"}"#,
        )
        .unwrap();
        assert!(!parse_state(&v).active());

        let v: Value = serde_json::from_str(r#"{"ok":false,"error":"nope"}"#).unwrap();
        assert!(!parse_state(&v).active());
    }

    #[test]
    fn tolerant_of_missing_and_bad_fields() {
        let v: Value = serde_json::from_str(r#"{"ok":true,"phase":"bogus","rms":9.0}"#).unwrap();
        let s = parse_state(&v);
        assert_eq!(s.phase, Phase::Idle);
        assert!((s.rms - 1.0).abs() < 1e-6, "rms must clamp");
        assert!(!s.active());
    }
}
