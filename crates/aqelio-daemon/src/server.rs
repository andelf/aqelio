//! NDJSON control server on `$XDG_RUNTIME_DIR/aqelio/control.sock`.
//! One thread per connection (clients are short-lived CLI calls plus the
//! persistent Hyprland shortcut bridges). Replies: one JSON line per request;
//! `bridge_close_armed`/`bridge_close` are one-way and tracked in `bridges`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::app::App;

pub fn serve(app: Arc<App>) -> Result<()> {
    let path = aqelio_core::paths::control_socket();
    if path.exists() {
        // stale socket? refuse if something is actually listening
        if UnixStream::connect(&path).is_ok() {
            anyhow::bail!("another aqeliod is already listening on {}", path.display());
        }
        std::fs::remove_file(&path).ok();
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let listener = UnixListener::bind(&path).with_context(|| format!("bind {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok();
    }
    eprintln!("[aqeliod] control socket: {}", path.display());

    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_conn(stream, app) {
                        tracing::debug!("conn closed: {e}");
                    }
                });
            }
            Err(e) => tracing::warn!("accept failed: {e}"),
        }
    }
    Ok(())
}

fn handle_conn(stream: UnixStream, app: Arc<App>) -> Result<()> {
    static NEXT_BRIDGE: AtomicU64 = AtomicU64::new(1);
    let mut bridge = None;
    let result = receive(stream, &app, &mut bridge, &NEXT_BRIDGE);
    if let Some(source) = bridge {
        app.shortcut_event("hold", "disconnect", source);
        app.bridges.fetch_sub(1, Ordering::SeqCst);
        tracing::info!("shortcut bridge closed");
    }
    result
}

fn receive(stream: UnixStream, app: &Arc<App>, bridge: &mut Option<u64>, next_bridge: &AtomicU64) -> Result<()> {
    stream.set_read_timeout(None).ok();
    let mut reader = BufReader::new(stream.try_clone().context("clone")?);
    let mut writer = stream;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).context("read request")?;
        if n == 0 {
            return Ok(()); // EOF (bridge or CLI went away)
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                write_reply(&mut writer, &aqelio_core::protocol::err_reply(format!("bad json: {e}")))?;
                continue;
            }
        };
        let cmd = req.get("command").and_then(Value::as_str).unwrap_or("");
        match cmd {
            "bridge_close_armed" => {
                if bridge.is_none() {
                    *bridge = Some(next_bridge.fetch_add(1, Ordering::Relaxed));
                    app.bridges.fetch_add(1, Ordering::SeqCst);
                    tracing::info!("shortcut bridge connected");
                }
                continue;
            }
            "bridge_close" => return Ok(()),
            "shortcut_event" if bridge.is_some() => {
                let id = req.get("id").and_then(Value::as_str).unwrap_or_default();
                let edge = req.get("edge").and_then(Value::as_str).unwrap_or_default();
                app.shortcut_event(id, edge, bridge.unwrap());
                write_reply(&mut writer, &serde_json::json!({"ok": true, "seen": true}))?;
                continue;
            }
            _ => {}
        }
        let reply = app.handle(&req);
        write_reply(&mut writer, &reply)?;
    }
}

fn write_reply(writer: &mut UnixStream, reply: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(reply).context("encode reply")?;
    bytes.push(b'\n');
    writer.write_all(&bytes).context("write reply")?;
    writer.flush().ok();
    Ok(())
}
