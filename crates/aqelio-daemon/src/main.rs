//! aqeliod — the aqelio dictation daemon.
//!
//! Runs as a systemd user service (or from a terminal). Owns the microphone,
//! the ASR worker and the `control.sock`; every UI is a thin client.

mod app;
mod asr;
mod asr_api;
mod history;
mod llm;
mod playback;
mod server;
mod sounds;

use std::os::unix::net::UnixStream;
use std::sync::Arc;

use anyhow::Result;

use crate::app::App;

fn main() {
    if let Some(result) = aqelio_inject::clipboard_owner_if_requested() {
        if let Err(e) = result {
            eprintln!("[aqelio] clipboard owner: {e:#}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();

    if let Err(e) = run() {
        eprintln!("[aqeliod] fatal: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // a second daemon already listening? bail early with a clear message.
    let sock = aqelio_core::paths::control_socket();
    if aqelio_core::protocol::daemon_alive(&sock) {
        anyhow::bail!("another aqeliod is already running (socket {})", sock.display());
    }
    let (shutdown, signal_writer) = UnixStream::pair()?;
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::low_level::pipe::register(signal, signal_writer.try_clone()?)?;
    }
    drop(signal_writer);
    aqelio_core::paths::ensure_dirs()?;
    let settings_path = aqelio_core::config::Settings::default_path();
    let app: Arc<App> = App::new(settings_path)?;
    app.refresh_asr_api();
    eprintln!(
        "[aqeliod] {} ready (pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
    server::serve(app, shutdown)
}
