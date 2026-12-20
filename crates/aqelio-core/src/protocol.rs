//! NDJSON control protocol (pattern copied from Superwhisper's
//! `$XDG_RUNTIME_DIR/<app>/control.sock`: one JSON object per line in,
//! one JSON reply per line out; `error` field means failure).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

pub const PROTOCOL_VERSION: u64 = 1;

/// Build a request line object.
pub fn request(command: &str, args: Map<String, Value>) -> Value {
    let mut obj = Map::new();
    obj.insert("version".into(), Value::from(PROTOCOL_VERSION));
    obj.insert("command".into(), Value::String(command.to_string()));
    for (k, v) in args {
        obj.insert(k, v);
    }
    Value::Object(obj)
}

/// Success reply: {"ok": true, ...fields}.
pub fn ok_reply(fields: Map<String, Value>) -> Value {
    let mut obj = fields;
    obj.insert("ok".into(), Value::Bool(true));
    Value::Object(obj)
}

/// Failure reply: {"ok": false, "error": "..."}.
pub fn err_reply(msg: impl std::fmt::Display) -> Value {
    let mut obj = Map::new();
    obj.insert("ok".into(), Value::Bool(false));
    obj.insert("error".into(), Value::String(msg.to_string()));
    Value::Object(obj)
}

pub fn error_of(reply: &Value) -> Option<String> {
    match reply.get("error") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Blocking client for one connection (the CLI calls and exits).
pub struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Client {
    pub fn connect(path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(path)
            .with_context(|| format!("connect {} — is aqeliod running?", path.display()))?;
        let reader = BufReader::new(stream.try_clone().context("clone socket")?);
        Ok(Self { stream, reader })
    }

    pub fn set_timeout(&mut self, t: Duration) -> Result<()> {
        self.stream
            .set_read_timeout(Some(t))
            .context("set read timeout")?;
        self.stream.set_write_timeout(Some(t)).context("set write timeout")?;
        Ok(())
    }

    /// Send one request, read one reply line.
    pub fn call(&mut self, req: Value) -> Result<Value> {
        let mut line = serde_json::to_vec(&req).context("encode request")?;
        line.push(b'\n');
        self.stream.write_all(&line).context("write request")?;
        self.stream.flush().context("flush request")?;
        let mut buf = Vec::new();
        let n = self.reader.read_until(b'\n', &mut buf).context("read reply")?;
        if n == 0 {
            bail!("daemon closed the connection");
        }
        let reply: Value =
            serde_json::from_slice(&buf).context("malformed reply from daemon")?;
        Ok(reply)
    }

    /// Call and fail on `error`.
    pub fn call_ok(&mut self, req: Value) -> Result<Value> {
        let reply = self.call(req)?;
        if let Some(err) = error_of(&reply) {
            bail!("{err}");
        }
        Ok(reply)
    }
}

/// Send a one-way line without waiting for a reply (bridge → daemon).
pub fn send_oneway(stream: &UnixStream, req: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&req).context("encode event")?;
    line.push(b'\n');
    let mut s = stream.try_clone().context("clone socket")?;
    s.write_all(&line).context("write event")?;
    s.flush().context("flush event")?;
    Ok(())
}

/// True if a daemon socket exists and accepts a ping.
pub fn daemon_alive(socket: &Path) -> bool {
    socket.exists() && UnixStream::connect(socket).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shape() {
        let mut args = Map::new();
        args.insert("limit".into(), Value::from(5));
        let req = request("history_list", args);
        assert_eq!(req["version"], PROTOCOL_VERSION);
        assert_eq!(req["command"], "history_list");
        assert_eq!(req["limit"], 5);
    }

    #[test]
    fn error_detection() {
        assert_eq!(error_of(&err_reply("boom")).as_deref(), Some("boom"));
        assert_eq!(error_of(&ok_reply(Map::new())), None);
    }
}
