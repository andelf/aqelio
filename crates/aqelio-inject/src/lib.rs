//! Text injection for aqelio.
//!
//! Paste through Hyprland or a Wayland virtual keyboard. The clipboard
//! implementation preserves MIME types, and fcitx5 can deliver directly.

mod clipboard;
mod desktop;
mod keyinject;

pub use clipboard::clipboard_owner_if_requested;
pub use desktop::{deliver, PasteTarget};

pub use keyinject::virtual_keyboard_available;

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};

pub fn wayland_available() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn have(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|p| p.join(bin).is_file()))
        .unwrap_or(false)
}

/// How long to wait before restoring the clipboard after pasting, so the
/// target app has fetched the selection (Superwhisper: restoreClipboardTimeDelay=1.0s).
pub const CLIPBOARD_RESTORE_DELAY: Duration = Duration::from_millis(1000);

pub fn copy_to_clipboard(text: &str) -> Result<()> {
    if !have("wl-copy") {
        bail!("wl-copy not installed (package: wl-clipboard)");
    }
    let mut child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn wl-copy")?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait().context("wait wl-copy")?;
    if !status.success() {
        bail!("wl-copy exited with {status}");
    }
    Ok(())
}

/// Commit text through the Fcitx5 addon in the current input context.
pub fn fcitx5_commit(socket: &std::path::Path, text: &str) -> Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let mut msg = serde_json::to_vec(&serde_json::json!({ "text": text }))?;
    msg.push(b'\n');
    if msg.len() > 64 * 1024 {
        bail!("text exceeds the Fcitx5 addon's 64 KiB request limit");
    }
    let mut stream = UnixStream::connect(socket).context("connect to the Aqelio Fcitx5 addon")?;
    let timeout = Some(Duration::from_millis(500));
    stream.set_write_timeout(timeout)?;
    stream.set_read_timeout(timeout)?;
    stream.write_all(&msg).context("send text to Fcitx5")?;
    let mut reply = String::new();
    stream.take(256).read_to_string(&mut reply).context("read Fcitx5 reply")?;
    match reply.trim_end() {
        "ok" => Ok(()),
        other if other.starts_with("err ") => bail!("Fcitx5: {}", &other[4..]),
        _ => bail!("invalid reply from the Aqelio Fcitx5 addon"),
    }
}

/// Split a chord like "ctrl+shift+v" / "shift+insert" / "ctrl+v" into
/// (modifiers, key). Modifier names follow wtype: ctrl, alt, shift, super.
pub fn parse_chord(chord: &str) -> Result<(Vec<String>, String)> {
    let parts: Vec<&str> = chord.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
    let Some((last, mods)) = parts.split_last() else {
        bail!("empty paste chord");
    };
    const MODS: &[&str] = &["ctrl", "alt", "shift", "super", "logo"];
    for m in mods {
        if !MODS.contains(&m.to_lowercase().as_str()) {
            bail!("paste chord '{chord}': '{m}' is not a modifier (ctrl/alt/shift/super)");
        }
    }
    Ok((mods.iter().map(|m| m.to_lowercase()).collect(), (*last).to_string()))
}

/// Send a chord through the Wayland virtual keyboard.
pub fn send_combo(chord: &str) -> Result<()> {
    let (mods, key) = parse_chord(chord)?;
    keyinject::send_chord_wayland(&mods, &key)
}

/// Send a chord through the Wayland virtual keyboard — for experiments.
pub fn send_combo_direct(chord: &str) -> Result<()> {
    let (mods, key) = parse_chord(chord)?;
    keyinject::send_chord_wayland(&mods, &key)
}

/// Send Ctrl+V to the focused window.
pub fn send_paste_combo() -> Result<()> {
    send_combo("ctrl+v")
}

/// Clipboard → paste chord → (optionally) restore old clipboard.
pub fn paste_text(text: &str, restore_clipboard: bool) -> Result<()> {
    paste_text_with(text, "ctrl+v", restore_clipboard, CLIPBOARD_RESTORE_DELAY)
}

/// Full form: caller picks the chord and the clipboard-restore delay.
pub fn paste_text_with(
    text: &str,
    chord: &str,
    restore_clipboard: bool,
    restore_delay: Duration,
) -> Result<()> {
    if text.trim().is_empty() {
        return Ok(());
    }
    if !wayland_available() {
        bail!("WAYLAND_DISPLAY not set — cannot inject text");
    }
    desktop::paste(text, chord, restore_clipboard, restore_delay, &desktop::PasteTarget::capture())
}

#[cfg(test)]
mod tests {
    use super::parse_chord;

    #[test]
    fn chords_parse() {
        assert_eq!(parse_chord("ctrl+v").unwrap(), (vec!["ctrl".to_string()], "v".into()));
        assert_eq!(
            parse_chord("ctrl+shift+v").unwrap(),
            (vec!["ctrl".to_string(), "shift".to_string()], "v".into())
        );
        assert_eq!(parse_chord("shift+insert").unwrap(), (vec!["shift".to_string()], "insert".into()));
        assert_eq!(parse_chord("v").unwrap(), (vec![], "v".into()));
        assert!(parse_chord("hyper+v").is_err());
        assert!(parse_chord("").is_err());
    }
}
