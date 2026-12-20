//! aqelio-tray: a StatusNotifierItem (SNI) tray icon for waybar/KDE-style
//! trays (Hyprland), showing aqeliod's dictation state.
//!
//! ksni owns a background D-Bus service (its own executor thread); this
//! binary's main thread is a plain std poll loop that calls `Handle::update`
//! only when the polled snapshot actually changed. Menu clicks never touch
//! the socket on the SNI thread — each spawns its own worker with its own
//! blocking `Client` connection.

mod state;

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use aqelio_core::protocol::{request, Client};
use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Status, ToolTip, Tray};
use serde_json::Map;

use state::{
    icon_name_for_phase, poll_snapshot, snapshot_changed, tooltip_description, tooltip_title,
    POLL_INTERVAL, RPC_TIMEOUT,
};

/// ksni tray state: polled snapshot + the daemon socket (captured by menu
/// callbacks). All reads/writes happen under ksni's service mutex.
struct AqelioTray {
    socket: PathBuf,
    snap: state::Snapshot,
}

/// Fire a one-shot command at the daemon from a fresh thread with a fresh
/// connection, so menu callbacks return immediately (ksni docs: keep
/// activate handlers lightweight or the menu freezes).
fn spawn_daemon_call(socket: PathBuf, command: &'static str) {
    let spawned = std::thread::Builder::new()
        .name(format!("aqelio-tray-{command}"))
        .spawn(move || {
            let mut client = match Client::connect(&socket) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("aqelio-tray: {command}: {e:#}");
                    return;
                }
            };
            let _ = client.set_timeout(RPC_TIMEOUT);
            if let Err(e) = client.call_ok(request(command, Map::new())) {
                eprintln!("aqelio-tray: {command}: {e:#}");
            }
        });
    if spawned.is_err() {
        eprintln!("aqelio-tray: could not spawn {command} worker (thread limit?)");
    }
}

impl Tray for AqelioTray {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        // Unique per app and stable across sessions (SNI Id guidance).
        "aqelio".to_string()
    }

    fn title(&self) -> String {
        tooltip_title(&self.snap)
    }

    fn status(&self) -> Status {
        // Hide ourselves from auto-hiding trays when the daemon is gone.
        if self.snap.daemon_ok {
            Status::Active
        } else {
            Status::Passive
        }
    }

    fn icon_name(&self) -> String {
        icon_name_for_phase(&self.snap).to_string()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: self.icon_name(),
            title: tooltip_title(&self.snap),
            description: tooltip_description(&self.snap),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, icon: &str, command: &'static str| {
            let socket = self.socket.clone();
            StandardItem {
                label: label.to_string(),
                icon_name: icon.to_string(),
                activate: Box::new(move |_this| spawn_daemon_call(socket.clone(), command)),
                ..Default::default()
            }
        };
        vec![
            item("Start/Stop recording", "media-record", "toggle").into(),
            item("Cancel", "process-stop", "cancel").into(),
            StandardItem {
                label: "Settings".to_string(),
                icon_name: "preferences-system".to_string(),
                activate: Box::new(|_this| {
                    std::thread::spawn(|| {
                        let panel = std::env::current_exe()
                            .ok()
                            .and_then(|path| path.parent().map(|dir| dir.join("aqelio-panel")))
                            .filter(|path| path.is_file())
                            .unwrap_or_else(|| PathBuf::from("aqelio-panel"));
                        match Command::new(panel).status() {
                            Ok(status) if status.success() => {}
                            Ok(status) => eprintln!("aqelio-tray: settings exited with {status}"),
                            Err(error) => eprintln!("aqelio-tray: could not open settings: {error}"),
                        }
                    });
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".to_string(),
                icon_name: "application-exit".to_string(),
                activate: Box::new(|_this| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn main() -> ExitCode {
    // Requirement: no session bus → nothing to attach to; say so and leave
    // quietly (waybar restarts us on every session, this is not an error).
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS")
        .filter(|v| !v.is_empty())
        .is_none()
    {
        println!("aqelio-tray: DBUS_SESSION_BUS_ADDRESS is unset — no D-Bus session bus, not starting the tray icon.");
        return ExitCode::SUCCESS;
    }

    let socket = aqelio_core::paths::control_socket();
    // Seed the tray with the current state so the first registration is
    // already truthful (spawn() publishes the property values it reads).
    let snap = poll_snapshot(&socket);
    let tray = AqelioTray {
        socket: socket.clone(),
        snap: snap.clone(),
    };

    let handle = match tray.spawn() {
        Ok(handle) => handle,
        Err(e) => {
            // ksni tried to register with org.kde.StatusNotifierWatcher.
            println!("aqelio-tray: {e}");
            match e {
                ksni::Error::Dbus(_) => println!(
                    "aqelio-tray: cannot reach the D-Bus session bus — tray icon not started; \
                     the daemon works without it."
                ),
                _ => println!(
                    "aqelio-tray: no tray host — nothing owns \
                     org.kde.StatusNotifierWatcher (enable waybar's \"tray\" module, or run \
                     under KDE/Plasma, Xfce, etc.). Tray icon not started; the daemon works \
                     without it."
                ),
            }
            return ExitCode::SUCCESS;
        }
    };

    // Poll loop: std::thread sleep loop on the main thread. Only push a new
    // snapshot through Handle::update when something actually changed, so a
    // steady idle state costs zero D-Bus traffic.
    let mut last = snap;
    loop {
        std::thread::sleep(POLL_INTERVAL);
        let next = poll_snapshot(&socket);
        if snapshot_changed(&last, &next) {
            // None once the tray service has shut down.
            if handle.update(|tray| tray.snap = next.clone()).is_none() {
                break;
            }
            last = next;
        }
        if handle.is_closed() {
            break;
        }
    }
    ExitCode::SUCCESS
}
