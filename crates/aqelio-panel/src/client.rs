//! Everything that touches the daemon socket lives here (plus the worker
//! thread that owns it). The UI thread never blocks: it sends `Job`s over a
//! channel, and reads replies / the shared status slot back.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use serde_json::{json, Map, Value};

use aqelio_core::paths;
use aqelio_core::protocol;

/// A unit of work for the daemon thread.
pub enum Job {
    /// Poll `status` right now (the 500 ms ticker also does this).
    Poll,
    /// One request; the reply is sent back tagged.
    Call { req: Value, tag: String },
}

/// Latest `status` reply, refreshed by the worker every 500 ms.
#[derive(Debug)]
pub struct StatusSlot {
    pub value: Value,
    pub connected: bool,
    pub error: Option<String>,
}

impl Default for StatusSlot {
    fn default() -> Self {
        Self { value: Value::Null, connected: false, error: None }
    }
}

/// Build a protocol request `{"version":1,"command":cmd, ...args}`.
pub fn request_json(cmd: &str, args: &[(&str, Value)]) -> Value {
    let mut m = Map::new();
    for (k, v) in args {
        m.insert((*k).to_string(), v.clone());
    }
    protocol::request(cmd, m)
}

fn call(req: Value) -> Value {
    match connect_and_call(&req) {
        Ok(reply) => reply,
        Err(e) => json!({ "ok": false, "error": format!("{e:#}") }),
    }
}

fn connect_and_call(req: &Value) -> anyhow::Result<Value> {
    let mut c = protocol::Client::connect(&paths::control_socket())?;
    c.set_timeout(Duration::from_secs(3))?;
    c.call(req.clone())
}

pub fn error_of(reply: &Value) -> Option<String> {
    protocol::error_of(reply)
}

/// Spawn the daemon worker thread; returns (jobs in, tagged replies out,
/// shared status slot).
pub fn spawn_worker(
    ctx: &egui::Context,
) -> (Sender<Job>, Receiver<(String, Value)>, Arc<Mutex<StatusSlot>>) {
    let (jobs_tx, jobs_rx) = mpsc::channel::<Job>();
    let (replies_tx, replies_rx) = mpsc::channel();
    let status = Arc::new(Mutex::new(StatusSlot::default()));
    let ctx = ctx.clone();
    let slot = Arc::clone(&status);

    thread::spawn(move || {
        let mut tick = Instant::now();
        loop {
            if tick.elapsed() >= Duration::from_millis(500) {
                tick = Instant::now();
                poll_status(&slot, &ctx);
            }
            match jobs_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Job::Poll) => poll_status(&slot, &ctx),
                Ok(Job::Call { req, tag }) => {
                    let reply = call(req);
                    let _ = replies_tx.send((tag, reply));
                    ctx.request_repaint();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (jobs_tx, replies_rx, status)
}

fn poll_status(slot: &Arc<Mutex<StatusSlot>>, ctx: &egui::Context) {
    let reply = call(request_json("status", &[]));
    let ok = reply.get("ok").and_then(Value::as_bool).unwrap_or(false);
    {
        let mut s = slot.lock().unwrap();
        s.connected = ok;
        s.error = reply.get("error").and_then(Value::as_str).map(str::to_string);
        if ok {
            s.value = reply;
        }
    }
    ctx.request_repaint();
}

// ---------------- dot-path helpers over the settings JSON ----------------

pub fn get_path<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = doc;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

pub fn get_str(doc: &Value, path: &str, default: &str) -> String {
    get_path(doc, path)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| default.to_string())
}

pub fn get_bool(doc: &Value, path: &str, default: bool) -> bool {
    get_path(doc, path).and_then(Value::as_bool).unwrap_or(default)
}

pub fn get_f64(doc: &Value, path: &str, default: f64) -> f64 {
    get_path(doc, path).and_then(Value::as_f64).unwrap_or(default)
}

pub fn get_i64(doc: &Value, path: &str, default: i64) -> i64 {
    get_path(doc, path).and_then(Value::as_i64).unwrap_or(default)
}

/// Set `dot.path` in a JSON document; only existing keys may be replaced
/// (mirrors the daemon's `set_path`), returns false on unknown paths.
pub fn set_path(doc: &mut Value, path: &str, value: Value) -> bool {
    let parts: Vec<&str> = path.split('.').collect();
    if parts.is_empty() {
        return false;
    }
    let mut cur = doc;
    for part in &parts[..parts.len() - 1] {
        cur = match cur.get_mut(*part) {
            Some(v) => v,
            None => return false,
        };
    }
    let obj = match cur.as_object_mut() {
        Some(o) => o,
        None => return false,
    };
    let last = parts[parts.len() - 1];
    if !obj.contains_key(last) {
        return false;
    }
    obj.insert(last.to_string(), value);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shape_via_client() {
        let req = request_json("settings_set", &[("path", json!("general.language"))]);
        assert_eq!(req["version"], protocol::PROTOCOL_VERSION);
        assert_eq!(req["command"], "settings_set");
        assert_eq!(req["path"], "general.language");
    }

    #[test]
    fn path_get_set() {
        let mut doc = json!({"general": {"language": "zh", "autoPaste": true}});
        assert_eq!(get_str(&doc, "general.language", "?"), "zh");
        assert_eq!(get_bool(&doc, "general.autoPaste", false), true);
        assert_eq!(get_str(&doc, "general.nope", "dflt"), "dflt");
        assert!(set_path(&mut doc, "general.language", json!("en")));
        assert_eq!(get_str(&doc, "general.language", "?"), "en");
        assert!(!set_path(&mut doc, "general.unknown", json!(1)));
        assert!(!set_path(&mut doc, "nope.language", json!(1)));
    }
}
