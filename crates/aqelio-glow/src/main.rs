//! aqelio-glow: the recording overlay (edgeGlow / pill indicator).
//!
//! A transparent, fullscreen, input-transparent layer-shell surface per
//! monitor that draws a light band around the focused Hyprland window while
//! aqeliod is recording or transcribing. Talks to the daemon over
//! control.sock (`glow_state`, ~30 Hz visible / 4 Hz hidden) and to Hyprland
//! over `hyprctl -j`. See DESIGN.md §5.3.

mod daemon;
mod hypr;
mod overlay;
mod render;

use std::time::Duration;

use anyhow::{bail, Context, Result};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::Connection;
use tracing::{info, warn};

use overlay::Overlay;

fn main() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("aqelio_glow=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    if let Err(e) = run() {
        eprintln!("aqelio-glow: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY")
        .filter(|v| !v.is_empty())
        .is_none()
    {
        bail!("WAYLAND_DISPLAY is not set — aqelio-glow must run inside a running Wayland session");
    }
    let conn = Connection::connect_to_env()
        .context("cannot connect to the Wayland compositor (is Hyprland running?)")?;
    let (globals, event_queue) = registry_queue_init(&conn)
        .context("wayland registry handshake failed")?;
    let qh = event_queue.handle();

    let mut overlay = Overlay::new(&globals, &qh)?;

    let socket = aqelio_core::paths::control_socket();
    if !socket.exists() {
        warn!(target: "aqelio_glow",
            "daemon socket {} not found yet; the overlay will stay dark until aqeliod starts",
            socket.display());
    }

    let mut event_loop: EventLoop<Overlay> =
        EventLoop::try_new().context("failed to create the calloop event loop")?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .context("failed to hook the wayland socket into the event loop")?;
    handle
        .insert_source(Timer::from_duration(overlay.poll_interval()), |_ev, _timer, app| {
            TimeoutAction::ToDuration(app.tick())
        })
        .map_err(|e| anyhow::anyhow!("failed to create the poll timer: {e:?}"))?;

    info!(target: "aqelio_glow", "aqelio-glow up; namespace aqelio-glow, waiting for outputs");
    loop {
        event_loop
            .dispatch(Duration::from_millis(1000), &mut overlay)
            .context("wayland event loop error (compositor gone?)")?;
        if overlay.should_exit() {
            break;
        }
    }
    info!(target: "aqelio_glow", "exiting");
    Ok(())
}
