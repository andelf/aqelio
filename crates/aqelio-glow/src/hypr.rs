//! Focused-window and monitor geometry via `hyprctl -j` (JSON).
//!
//! All queries degrade to `None`/empty when hyprctl is missing or fails —
//! nothing here ever panics.

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing::debug;

/// Geometry of the currently focused window, in global (compositor) pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveWindow {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// A monitor as reported by `hyprctl monitors -j`.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
}

/// Parse the window's logical position and size.
fn parse_rect(v: &Value) -> Option<(i32, i32, u32, u32)> {
    let pos = v.get("at")?.as_array()?;
    let size = v.get("size")?.as_array()?;
    let x = pos.first()?.as_i64()? as i32;
    let y = pos.get(1)?.as_i64()? as i32;
    let w = size.first()?.as_i64()? as u32;
    let h = size.get(1)?.as_i64()? as u32;
    Some((x, y, w, h))
}

/// Parse one `hyprctl activewindow -j` object.
pub fn parse_active_window(v: &Value) -> Option<ActiveWindow> {
    let (x, y, w, h) = parse_rect(v)?;
    (w > 0 && h > 0).then_some(ActiveWindow { x, y, w, h })
}

/// Parse the `hyprctl monitors -j` array.
pub fn parse_monitors(v: &Value) -> Vec<Monitor> {
    let mut out = Vec::new();
    if let Some(arr) = v.as_array() {
        for m in arr {
            let Some(name) = m.get("name").and_then(Value::as_str) else {
                continue;
            };
            let (Some(x), Some(y)) = (m["x"].as_i64(), m["y"].as_i64()) else {
                continue;
            };
            out.push(Monitor {
                name: name.to_string(),
                x: x as i32,
                y: y as i32,
            });
        }
    }
    out
}

fn hyprctl_json(args: &[&str]) -> Option<Value> {
    let out = Command::new("hyprctl").args(args).output().ok()?;
    if !out.status.success() {
        debug!(target: "aqelio_glow", "hyprctl {args:?} exited with error");
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// Cached hyprland state with the spec's re-query cadence (activewindow on
/// phase change / every 120 ms, monitors every 5 s).
pub struct Hypr {
    pub win: Option<ActiveWindow>,
    pub monitors: Vec<Monitor>,
    win_at: Option<Instant>,
    mon_at: Option<Instant>,
    /// Set once hyprctl turns out to be unavailable; we stop spawning it
    /// and keep the focused-window geometry unavailable.
    missing: bool,
}

impl Hypr {
    pub fn new() -> Self {
        Hypr {
            win: None,
            monitors: Vec::new(),
            win_at: None,
            mon_at: None,
            missing: false,
        }
    }

    /// Re-query if stale (`force` = phase change). Cheap when fresh.
    pub fn refresh(&mut self, now: Instant, force: bool) {
        if self.missing {
            return;
        }
        if force || self.win_at.map_or(true, |t| now - t >= Duration::from_millis(120)) {
            match hyprctl_json(&["activewindow", "-j"]) {
                Some(v) => {
                    self.win = parse_active_window(&v);
                    self.win_at = Some(now);
                }
                None => {
                    // Distinguish "hyprctl not installed" (permanent) from a
                    // transient failure (focus transition) by retrying later.
                    self.win = None;
                    self.win_at = Some(now);
                    if Command::new("hyprctl").output().is_err() {
                        debug!(target: "aqelio_glow", "hyprctl not available; focused-window geometry unavailable");
                        self.missing = true;
                    }
                }
            }
        }
        if force || self.mon_at.map_or(true, |t| now - t >= Duration::from_secs(5)) {
            if let Some(v) = hyprctl_json(&["monitors", "-j"]) {
                self.monitors = parse_monitors(&v);
            }
            self.mon_at = Some(now);
        }
    }

    /// Monitor with the given wl_output name, if hyprctl knows it.
    pub fn monitor_named(&self, name: Option<&str>) -> Option<&Monitor> {
        let name = name?;
        self.monitors.iter().find(|m| m.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_activewindow_geometry() {
        let v: Value = serde_json::from_str(
            r#"{"address":"0x...","at":[2100,540],"size":[1240,980],"workspace":{"id":2,"name":"2"},"floating":1,"monitor":1}"#,
        )
        .unwrap();
        let w = parse_active_window(&v).unwrap();
        assert_eq!((w.x, w.y, w.w, w.h), (2100, 540, 1240, 980));
    }

    #[test]
    fn parses_activewindow_tiled() {
        let v: Value = serde_json::from_str(
            r#"{"at":[40,40],"size":[1840,1320],"floating":0}"#,
        )
        .unwrap();
        let w = parse_active_window(&v).unwrap();
        assert_eq!((w.x, w.y, w.w, w.h), (40, 40, 1840, 1320));
    }

    #[test]
    fn activewindow_missing_or_bad() {
        assert!(parse_active_window(&Value::Null).is_none());
        assert!(parse_active_window(&serde_json::json!({"at":[1,2]})).is_none());
        assert!(parse_active_window(&serde_json::json!({"at":[0,0],"size":[0,10]})).is_none());
    }

    #[test]
    fn parses_monitors() {
        let v: Value = serde_json::from_str(
            r#"[{"name":"DP-1","x":0,"y":86,"width":2560,"height":1600,"scale":1.25,"reserved":[0,26,0,0]},
                {"name":"DP-3","x":1920,"y":-360,"width":2560,"height":1440,"scale":1.6}]"#,
        )
        .unwrap();
        let ms = parse_monitors(&v);
        assert_eq!(ms.len(), 2);
        assert_eq!(ms[1].name, "DP-3");
        assert_eq!((ms[0].x, ms[0].y), (0, 86));
        assert_eq!((ms[1].x, ms[1].y), (1920, -360));
        assert!(parse_monitors(&Value::Null).is_empty());
    }

    #[test]
    fn monitor_lookup_by_name() {
        let mut h = Hypr::new();
        h.monitors = vec![Monitor {
            name: "eDP-1".into(),
            x: 0,
            y: 86,
        }];
        assert_eq!(h.monitor_named(Some("eDP-1")).map(|m| m.y), Some(86));
        assert!(h.monitor_named(Some("DP-9")).is_none());
        assert!(h.monitor_named(None).is_none());
    }
}
