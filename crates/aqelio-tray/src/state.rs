//! Pure(ish) tray state: what we poll from aqeliod, and the side-effect-free
//! mappings from that state to icon names / tooltip text. Everything here is
//! unit-testable without a D-Bus session.

use std::path::Path;
use std::time::Duration;

use aqelio_core::protocol::{request, Client};
use serde_json::{Map, Value};

/// How often the poll thread asks the daemon for `status`.
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Per-call timeout for the daemon socket (poll + menu actions).
pub const RPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Longest the "last dictation" tooltip line gets before truncation.
pub const MAX_LAST_CHARS: usize = 80;

/// Everything the tray displays, reduced to comparable values.
///
/// `seconds` is floored to whole seconds on parse so a 500 ms poll tick
/// inside the same second never counts as a change (dbus spam guard).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub daemon_ok: bool,
    pub phase: String,
    pub seconds: u64,
    pub last: Option<String>,
}

/// Ask the daemon for `status`; on any failure return a daemon-down snapshot.
pub fn poll_snapshot(socket: &Path) -> Snapshot {
    match try_status(socket) {
        Ok(reply) => snapshot_from_status(&reply),
        Err(_) => Snapshot {
            daemon_ok: false,
            phase: String::new(),
            seconds: 0,
            last: None,
        },
    }
}

fn try_status(socket: &Path) -> anyhow::Result<Value> {
    // One fresh connection per poll: cheap on a unix socket, and it means a
    // daemon restart can never leave us holding a stale stream.
    let mut client = Client::connect(socket)?;
    client.set_timeout(RPC_TIMEOUT)?;
    client.call_ok(request("status", Map::new()))
}

/// Parse a `status` reply. Missing/odd fields fall back to calm defaults.
pub fn snapshot_from_status(reply: &Value) -> Snapshot {
    Snapshot {
        daemon_ok: true,
        phase: reply
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or("idle")
            .to_string(),
        seconds: reply
            .get("seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as u64,
        last: reply
            .get("last")
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("text"))
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// True if the tray needs to be updated (icon/tooltip/status recompute).
pub fn snapshot_changed(prev: &Snapshot, next: &Snapshot) -> bool {
    prev != next
}

/// Freedesktop icon NAME for the current phase (waybar/KDE resolve themes).
///
/// `media-playback-start` for transcribing: "process-working"/"emblem-
/// synchronizing" are semantically nicer but missing from common themes;
/// play-start is themed everywhere and still reads as "it's doing something".
pub fn icon_name_for_phase(snap: &Snapshot) -> &'static str {
    match snap.phase.as_str() {
        "recording" => "media-record",
        "transcribing" | "delivering" => "media-playback-start",
        _ => "audio-input-microphone",
    }
}

/// Tooltip (and SNI Title) heading.
pub fn tooltip_title(snap: &Snapshot) -> String {
    if snap.daemon_ok {
        format!("aqelio — {}", snap.phase)
    } else {
        "aqelio — offline".to_string()
    }
}

/// Tooltip body: elapsed-seconds line while recording, then the last
/// dictation truncated to [`MAX_LAST_CHARS`] (one line).
pub fn tooltip_description(snap: &Snapshot) -> String {
    if !snap.daemon_ok {
        return "daemon not running".to_string();
    }
    let mut lines = Vec::new();
    if snap.phase == "recording" {
        lines.push(format!("{}s", snap.seconds));
    }
    if let Some(text) = &snap.last {
        lines.push(format!("last: {}", truncate_line(text, MAX_LAST_CHARS)));
    }
    lines.join("\n")
}

/// Collapse newlines/tabs to spaces and cut to `max` chars (last char "…").
pub fn truncate_line(text: &str, max: usize) -> String {
    const ELLIPSIS: char = '…';
    let flat: String = text
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            c => c,
        })
        .collect();
    if flat.chars().count() <= max {
        return flat;
    }
    let keep = flat.chars().take(max - 1).collect::<String>();
    format!("{keep}{ELLIPSIS}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snap(phase: &str, seconds: u64, last: Option<&str>) -> Snapshot {
        Snapshot {
            daemon_ok: true,
            phase: phase.to_string(),
            seconds,
            last: last.map(str::to_string),
        }
    }

    #[test]
    fn icon_per_phase() {
        assert_eq!(
            icon_name_for_phase(&snap("idle", 0, None)),
            "audio-input-microphone"
        );
        assert_eq!(
            icon_name_for_phase(&snap("recording", 1, None)),
            "media-record"
        );
        assert_eq!(
            icon_name_for_phase(&snap("transcribing", 0, None)),
            "media-playback-start"
        );
        // Unknown/future phases fall back to the calm idle icon.
        assert_eq!(
            icon_name_for_phase(&snap("uploading", 0, None)),
            "audio-input-microphone"
        );
    }

    #[test]
    fn tooltip_title_and_body() {
        let s = snap("recording", 12, Some("hello world"));
        assert_eq!(tooltip_title(&s), "aqelio — recording");
        assert_eq!(tooltip_description(&s), "12s\nlast: hello world");

        // No seconds line outside recording.
        let s = snap("transcribing", 9, Some("hi"));
        assert_eq!(tooltip_description(&s), "last: hi");

        // Idle with no history: empty body, mic icon, active title.
        let s = snap("idle", 0, None);
        assert_eq!(tooltip_title(&s), "aqelio — idle");
        assert_eq!(tooltip_description(&s), "");

        let off = Snapshot {
            daemon_ok: false,
            phase: String::new(),
            seconds: 0,
            last: None,
        };
        assert_eq!(tooltip_title(&off), "aqelio — offline");
        assert_eq!(tooltip_description(&off), "daemon not running");
    }

    #[test]
    fn last_text_truncated_to_80() {
        let long = "x".repeat(120);
        let s = snap("idle", 0, Some(&long));
        let desc = tooltip_description(&s);
        let body = desc.strip_prefix("last: ").unwrap();
        assert_eq!(body.chars().count(), MAX_LAST_CHARS);
        assert!(body.ends_with('…'));

        // Exactly at the limit stays whole.
        let exact = "y".repeat(MAX_LAST_CHARS);
        let s = snap("idle", 0, Some(&exact));
        assert_eq!(tooltip_description(&s), format!("last: {exact}"));
    }

    #[test]
    fn truncate_flattens_newlines() {
        assert_eq!(truncate_line("a\nb\tc\r\n d", 80), "a b c   d");
        assert_eq!(truncate_line("abcdef", 4), "abc…");
    }

    #[test]
    fn status_reply_parsing_is_defensive() {
        let s = snapshot_from_status(&json!({
            "ok": true,
            "phase": "recording",
            "seconds": 3.9,
            "last": { "text": " prior note " },
            "daemon": { "version": "0.1.0" },
        }));
        assert_eq!(
            s,
            snap("recording", 3, Some(" prior note "))
        );

        // last:null / missing fields degrade to None and idle.
        let s = snapshot_from_status(&json!({ "ok": true, "last": null }));
        assert_eq!(s, snap("idle", 0, None));

        // last.text:null is not a string.
        let s = snapshot_from_status(&json!({ "phase": "idle", "last": { "text": null } }));
        assert_eq!(s, snap("idle", 0, None));
    }

    #[test]
    fn change_detection() {
        // Sub-second drift in `seconds` rounds away within the same second…
        let a = snapshot_from_status(&json!({ "phase": "recording", "seconds": 12.2 }));
        let b = snapshot_from_status(&json!({ "phase": "recording", "seconds": 12.9 }));
        assert!(!snapshot_changed(&a, &b));

        // …but a new whole second, a phase change, or new text updates.
        let c = snapshot_from_status(&json!({ "phase": "recording", "seconds": 13.0 }));
        assert!(snapshot_changed(&a, &c));
        let d = snapshot_from_status(&json!({ "phase": "transcribing", "seconds": 12.2 }));
        assert!(snapshot_changed(&a, &d));
        let e = snapshot_from_status(&json!({
            "phase": "idle", "last": { "text": "done" }
        }));
        let f = snapshot_from_status(&json!({
            "phase": "idle", "last": { "text": "done!" }
        }));
        assert!(snapshot_changed(&e, &f));

        // daemon up <-> down is always a change.
        let down = Snapshot {
            daemon_ok: false,
            phase: String::new(),
            seconds: 0,
            last: None,
        };
        assert!(snapshot_changed(&e, &down));
    }
}
