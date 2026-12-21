//! NDJSON control and shortcut sockets in the Aqelio runtime directory.
//! Control requests use replies, including events from legacy bridges. The
//! shortcut socket is one-way and scopes each hold to its client connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::app::App;

const MAX_CONNECTIONS: usize = 64;
const MAX_CONTROL_LINE: u64 = 1024 * 1024;

struct SocketPath(PathBuf);

impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn serve(app: Arc<App>, shutdown: UnixStream) -> Result<()> {
    let path = aqelio_core::paths::control_socket();
    let (control, _control_path) = bind(&path)?;
    let (shortcuts, _shortcut_path) = bind(&aqelio_core::paths::shortcut_socket())?;
    eprintln!("[aqeliod] control socket: {}", path.display());
    let sockets = [(&control, handle_conn as Handler), (&shortcuts, handle_shortcuts)];
    let result = accept(&sockets, &app, &shutdown);
    app.shutdown();
    result
}

fn bind(path: &Path) -> Result<(UnixListener, SocketPath)> {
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
    let cleanup = SocketPath(path.to_owned());
    listener.set_nonblocking(true)?;
    Ok((listener, cleanup))
}

type Handler = fn(UnixStream, Arc<App>) -> Result<()>;

fn accept(sockets: &[(&UnixListener, Handler); 2], app: &Arc<App>, shutdown: &UnixStream) -> Result<()> {
    let poll_fd = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let mut ready = [poll_fd(sockets[0].0.as_raw_fd()), poll_fd(sockets[1].0.as_raw_fd()), poll_fd(shutdown.as_raw_fd())];
    // Each live worker keeps a clone. Shortcut clients have independent capacity.
    let connections = [Arc::new(()), Arc::new(())];
    loop {
        // SAFETY: ready is a live, initialized array of descriptors for this call.
        if unsafe { libc::poll(ready.as_mut_ptr(), ready.len() as libc::nfds_t, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("poll daemon sockets");
        }
        if ready[2].revents != 0 {
            return Ok(());
        }
        for (((listener, handle), event), count) in sockets.iter().zip(&ready).zip(&connections) {
            if event.revents & libc::POLLIN == 0 {
                continue;
            }
            let (stream, _) = match listener.accept() {
                Ok(conn) => conn,
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => continue,
                Err(error) => {
                    tracing::warn!(%error, "accept failed");
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
            };
            if Arc::strong_count(count) > MAX_CONNECTIONS {
                continue;
            }
            let app = app.clone();
            let connection = count.clone();
            let handle = *handle;
            if let Err(error) = thread::Builder::new().spawn(move || {
                let _connection = connection;
                if let Err(e) = handle(stream, app) {
                    tracing::debug!("conn closed: {e}");
                }
            }) {
                tracing::warn!(%error, "could not start socket worker");
            }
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
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone().context("clone")?);
    let mut writer = stream;
    let mut line = String::new();
    loop {
        line.clear();
        let n = (&mut reader).take(MAX_CONTROL_LINE).read_line(&mut line).context("read request")?;
        if n == 0 {
            return Ok(()); // EOF (bridge or CLI went away)
        }
        if !line.ends_with('\n') {
            anyhow::bail!("incomplete or oversized control request");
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
