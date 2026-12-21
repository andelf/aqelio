//! Well-known locations, XDG-style (mirrors Superwhisper's layout).

use std::path::PathBuf;

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("aqelio")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("aqelio")
}

/// `$XDG_RUNTIME_DIR/aqelio`, falling back to a per-user temp dir.
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(r) if !r.is_empty() => PathBuf::from(r).join("aqelio"),
        _ => fallback_runtime_dir(),
    }
}

pub fn fallback_runtime_dir() -> PathBuf {
    // SAFETY: getuid has no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/aqelio-runtime-{uid}"))
}

pub fn control_socket() -> PathBuf {
    runtime_dir().join("control.sock")
}

pub fn shortcut_socket() -> PathBuf {
    runtime_dir().join("shortcuts.sock")
}

/// fcitx5 addon connects *us* → actually the addon listens? No: the addon
/// listens on this socket and the daemon writes commit texts to it.
pub fn fcitx5_socket() -> PathBuf {
    runtime_dir().join("fcitx5.sock")
}

pub fn history_file() -> PathBuf {
    data_dir().join("history.jsonl")
}

/// Where model packages live (same as `models::models_base_dir`).
pub fn models_dir() -> PathBuf {
    crate::models::models_base_dir()
}

pub fn recordings_dir() -> PathBuf {
    data_dir().join("recordings")
}

/// Create config/data/runtime dirs; returns Ok(()) on success.
pub fn ensure_dirs() -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir())?;
    for dir in [data_dir(), recordings_dir(), runtime_dir()] {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
