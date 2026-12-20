//! NDJSON control and shortcut sockets in the Aqelio runtime directory.
//! Control requests use replies, including events from legacy bridges. The
//! shortcut socket is one-way and scopes each hold to its client connection.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::app::App;

pub fn serve(app: Arc<App>) -> Result<()> {
    let path = aqelio_core::paths::control_socket();
    let control = bind(&path)?;
    let shortcut_path = aqelio_core::paths::shortcut_socket();
    let shortcuts = bind(&shortcut_path)?;
    eprintln!("[aqeliod] control socket: {}", path.display());
    let shortcut_app = app.clone();
    std::thread::spawn(move || accept(shortcuts, shortcut_app, handle_shortcuts));
    accept(control, app, handle_conn);
    Ok(())
}

fn bind(path: &Path) -> Result<UnixListener> {
    if path.exists() {
        // stale socket? refuse if something is actually listening
        if UnixStream::connect(path).is_ok() {
            anyhow::bail!("another aqeliod is already listening on {}", path.display());
        }
        std::fs::remove_file(path).ok();
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let listener = UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).ok();
    }
    Ok(listener)
}

fn accept(listener: UnixListener, app: Arc<App>, handle: fn(UnixStream, Arc<App>) -> Result<()>) {
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let app = app.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle(stream, app) {
                        tracing::debug!("conn closed: {e}");
                    }
                });
            }
            Err(e) => tracing::warn!("accept failed: {e}"),
        }
    }
}

static NEXT_BRIDGE: AtomicU64 = AtomicU64::new(1);

struct ShortcutSource<'a> {
    app: &'a Arc<App>,
    id: u64,
}

impl<'a> ShortcutSource<'a> {
    fn new(app: &'a Arc<App>) -> Self {
        app.bridges.fetch_add(1, Ordering::SeqCst);
        tracing::info!("shortcut bridge connected");
        Self {
            app,
            id: NEXT_BRIDGE.fetch_add(1, Ordering::Relaxed),
        }
    }

    fn event(&self, request: &Value) {
        let id = request
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let edge = request
            .get("edge")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.app.shortcut_event(id, edge, self.id);
    }
}

impl Drop for ShortcutSource<'_> {
    fn drop(&mut self) {
        self.app.shortcut_event("hold", "disconnect", self.id);
        self.app.bridges.fetch_sub(1, Ordering::SeqCst);
        tracing::info!("shortcut bridge closed");
    }
}

fn handle_shortcuts(stream: UnixStream, app: Arc<App>) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let source = ShortcutSource::new(&app);
    let mut line = Vec::new();
    loop {
        line.clear();
        (&mut reader).take(256).read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            // EOF, an oversized request, or an incomplete write. The source
            // is dropped and cancels any hold that belonged to this client.
            return Ok(());
        }
        let request: Value = serde_json::from_slice(&line)?;
        if request.get("version").and_then(Value::as_u64) != Some(1)
            || request.get("command").and_then(Value::as_str) != Some("shortcut_event")
        {
            anyhow::bail!("invalid shortcut socket request");
        }
        source.event(&request);
    }
}

fn handle_conn(stream: UnixStream, app: Arc<App>) -> Result<()> {
    let mut bridge = None;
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
                write_reply(
                    &mut writer,
                    &aqelio_core::protocol::err_reply(format!("bad json: {e}")),
                )?;
                continue;
            }
        };
        let cmd = req.get("command").and_then(Value::as_str).unwrap_or("");
        match cmd {
            "bridge_close_armed" => {
                bridge.get_or_insert_with(|| ShortcutSource::new(&app));
                continue;
            }
            "bridge_close" => return Ok(()),
            "shortcut_event" if bridge.is_some() => {
                if let Some(source) = &bridge {
                    source.event(&req);
                }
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
