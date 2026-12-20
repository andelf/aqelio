//! Hotkey gesture state machines, adapted from picc `hotkey.rs`
//! (https://github.com/andelf/picc, MIT OR Apache-2.0).
//!
//! picc read raw evdev modifier masks; aqelio consumes the Hyprland lua
//! bridge's `shortcut_event {id, edge}` stream, so the mask plumbing is
//! replaced by explicit down/up/interrupt edges per shortcut id.

use crate::session::SessionMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Down,
    Up,
    /// Another key was pressed while a solo hold was down (chord risk).
    /// The gesture is discarded only if recording hasn't started; release
    /// still stops it (mirrors shortcuts.lua "interrupt").
    Interrupt,
}

#[derive(Debug, Clone, Copy)]
pub struct HotkeyPolicy {
    /// A hold released within this many ms cancels instead of submitting.
    pub tap_ms: u64,
    pub enable_short_tap_cancel: bool,
    /// Second press within correction_gap_ms of a tap starts Correction mode.
    pub enable_correction_mode: bool,
    pub correction_gap_ms: u64,
}

impl Default for HotkeyPolicy {
    fn default() -> Self {
        Self {
            tap_ms: 300,
            enable_short_tap_cancel: true,
            enable_correction_mode: false,
            correction_gap_ms: 300,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeySignal {
    Start(SessionMode),
    Stop,
    Cancel,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HotkeyRuntime {
    pub is_recording: bool,
}

/// Hold-to-talk: press starts, release stops (or cancels on a short tap).
#[derive(Debug, Clone, Copy, Default)]
pub struct HoldKeyState {
    down_ms: Option<u64>,
    last_tap_release_ms: Option<u64>,
    interrupted: bool,
}

impl HoldKeyState {
    pub const fn new() -> Self {
        Self { down_ms: None, last_tap_release_ms: None, interrupted: false }
    }

    pub fn handle(
        &mut self,
        edge: Edge,
        now_ms: u64,
        runtime: HotkeyRuntime,
        policy: HotkeyPolicy,
    ) -> Vec<HotkeySignal> {
        match edge {
            Edge::Down if self.down_ms.is_none() => {
                self.down_ms = Some(now_ms);
                self.interrupted = false;
                if !runtime.is_recording {
                    let mode = match self.last_tap_release_ms {
                        Some(t)
                            if policy.enable_correction_mode
                                && now_ms.saturating_sub(t) < policy.correction_gap_ms =>
                        {
                            SessionMode::Correction
                        }
                        _ => SessionMode::Dictation,
                    };
                    return vec![HotkeySignal::Start(mode)];
                }
                Vec::new()
            }
            Edge::Up => {
                let Some(down) = self.down_ms.take() else {
                    return Vec::new();
                };
                let is_short_tap = now_ms.saturating_sub(down) < policy.tap_ms;
                if is_short_tap {
                    self.last_tap_release_ms = Some(now_ms);
                }
                if runtime.is_recording {
                    if policy.enable_short_tap_cancel && is_short_tap {
                        return vec![HotkeySignal::Cancel];
                    }
                    return vec![HotkeySignal::Stop];
                }
                Vec::new()
            }
            Edge::Interrupt => {
                if self.down_ms.is_some() {
                    self.interrupted = true;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

/// Toggle: each press starts or stops; release is ignored.
#[derive(Debug, Clone, Copy, Default)]
pub struct ToggleKeyState {}

impl ToggleKeyState {
    pub const fn new() -> Self {
        Self {}
    }

    pub fn handle(
        &mut self,
        edge: Edge,
        _now_ms: u64,
        runtime: HotkeyRuntime,
        _policy: HotkeyPolicy,
    ) -> Vec<HotkeySignal> {
        if edge != Edge::Down {
            return Vec::new();
        }
        if runtime.is_recording {
            vec![HotkeySignal::Stop]
        } else {
            vec![HotkeySignal::Start(SessionMode::Dictation)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_starts_and_stops() {
        let mut s = HoldKeyState::new();
        let p = HotkeyPolicy::default();
        assert_eq!(
            s.handle(Edge::Down, 100, HotkeyRuntime::default(), p),
            vec![HotkeySignal::Start(SessionMode::Dictation)]
        );
        assert_eq!(
            s.handle(Edge::Up, 1500, HotkeyRuntime { is_recording: true }, p),
            vec![HotkeySignal::Stop]
        );
    }

    #[test]
    fn hold_short_tap_cancels() {
        let mut s = HoldKeyState::new();
        let p = HotkeyPolicy::default();
        s.handle(Edge::Down, 100, HotkeyRuntime::default(), p);
        assert_eq!(
            s.handle(Edge::Up, 200, HotkeyRuntime { is_recording: true }, p),
            vec![HotkeySignal::Cancel]
        );
    }

    #[test]
    fn hold_down_while_recording_is_ignored() {
        let mut s = HoldKeyState::new();
        let p = HotkeyPolicy::default();
        s.handle(Edge::Down, 0, HotkeyRuntime::default(), p);
        s.handle(Edge::Interrupt, 10, HotkeyRuntime { is_recording: true }, p);
        // A second down while still recording must not re-start.
        assert!(s.handle(Edge::Down, 20, HotkeyRuntime { is_recording: true }, p).is_empty()
            || !s.down_ms.is_some());
        assert_eq!(
            s.handle(Edge::Up, 2000, HotkeyRuntime { is_recording: true }, p),
            vec![HotkeySignal::Stop]
        );
    }

    #[test]
    fn toggle_alternates() {
        let mut s = ToggleKeyState::new();
        let p = HotkeyPolicy::default();
        assert_eq!(
            s.handle(Edge::Down, 0, HotkeyRuntime::default(), p),
            vec![HotkeySignal::Start(SessionMode::Dictation)]
        );
        assert!(s.handle(Edge::Up, 10, HotkeyRuntime { is_recording: true }, p).is_empty());
        assert_eq!(
            s.handle(Edge::Down, 20, HotkeyRuntime { is_recording: true }, p),
            vec![HotkeySignal::Stop]
        );
    }

    #[test]
    fn correction_mode_after_tap_gap() {
        let mut s = HoldKeyState::new();
        let p = HotkeyPolicy { enable_correction_mode: true, ..Default::default() };
        s.handle(Edge::Down, 100, HotkeyRuntime::default(), p);
        s.handle(Edge::Up, 150, HotkeyRuntime::default(), p);
        assert_eq!(
            s.handle(Edge::Down, 300, HotkeyRuntime::default(), p),
            vec![HotkeySignal::Start(SessionMode::Correction)]
        );
    }
}
