use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use aqelio_core::{
    config::{Inject, Settings},
    paths,
};
use serde_json::Value;

#[derive(Default)]
pub struct PasteTarget {
    hyprland: bool,
    address: Option<String>,
    class: Option<String>,
    initial_class: Option<String>,
    terminal: bool,
}

impl PasteTarget {
    pub fn capture() -> Self {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return Self::default();
        }
        let window = Command::new("timeout")
            .args(["--kill-after=0.1s", "0.4s", "hyprctl", "-j", "activewindow"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| serde_json::from_slice(&out.stdout).ok())
            .unwrap_or(Value::Null);
        Self::from_window(&window)
    }

    fn from_window(window: &Value) -> Self {
        let property = |name: &str| {
            window[name]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Self {
            hyprland: true,
            address: property("address").filter(|s| {
                s.strip_prefix("0x").is_some_and(|hex| {
                    !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
                })
            }),
            class: property("class"),
            initial_class: property("initialClass"),
            terminal: window["tags"].as_array().is_some_and(|tags| {
                tags.iter()
                    .any(|tag| matches!(tag.as_str(), Some("terminal" | "terminal*")))
            }),
        }
    }

    pub fn class(&self) -> Option<&str> {
        self.class.as_deref().or(self.initial_class.as_deref())
    }

    pub fn chord<'a>(&self, inject: &'a Inject) -> &'a str {
        let classes = [self.class.as_deref(), self.initial_class.as_deref()];
        for class in classes.into_iter().flatten() {
            if let Some((_, chord)) = inject.paste_keys.iter().find(|(key, _)| {
                !key.eq_ignore_ascii_case("terminal") && key.eq_ignore_ascii_case(class)
            }) {
                return chord;
            }
        }
        let terminal = self.terminal
            || classes.into_iter().flatten().any(|class| {
                let class = class.to_ascii_lowercase();
                class.contains("term") || ["foot", "alacritty", "kitty"].contains(&class.as_str())
            });
        if terminal {
            if let Some(chord) = inject.paste_keys.get("terminal") {
                return chord;
            }
        }
        &inject.default_paste_key
    }

    fn still_focused(&self) -> bool {
        !self.hyprland
            || self
                .address
                .as_ref()
                .is_some_and(|address| Self::capture().address.as_ref() == Some(address))
    }
}

fn send_hyprland(chord: &str, address: &str) -> Result<()> {
    let (mods, key) = super::parse_chord(chord)?;
    if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        bail!("invalid Hyprland paste key '{key}'");
    }
    let mods = mods
        .iter()
        .map(|m| match m.as_str() {
            "ctrl" => "CTRL",
            "shift" => "SHIFT",
            "alt" => "ALT",
            _ => "SUPER",
        })
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!(
        r#"
        local w = hl.get_active_window()
        if not w or w.address ~= '{address}' then return 'focus_changed' end
        local function send(state)
          return hl.dispatch(hl.dsp.send_key_state({{mods='{mods}', key='{key}', state=state, window='address:{address}'}}))
        end
        local result = send('down')
        if not result or not result.ok then return 'dispatch_refused' end
        hl.timer(function() send('up') end, {{timeout=50, type='oneshot'}})
        return 'paste_sent'
    "#
    );
    let out = Command::new("hyprctl")
        .args(["repl", &script])
        .output()
        .context("dispatch Hyprland paste chord")?;
    let response = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || response.trim() != "paste_sent" {
        bail!("Hyprland paste chord: {}", response.trim());
    }
    Ok(())
}

static DELIVERY: Mutex<()> = Mutex::new(());

fn send_paste(
    text: &str,
    chord: &str,
    restore: bool,
    delay: Duration,
    target: &PasteTarget,
) -> Result<()> {
    super::clipboard::paste(text, restore, delay, || {
        match (&target.address, target.hyprland) {
            (Some(address), true) => send_hyprland(chord, address),
            (None, true) => bail!("no focused Hyprland window"),
            (_, false) => super::send_combo(chord),
        }
    })
}

pub fn paste(
    text: &str,
    chord: &str,
    restore: bool,
    delay: Duration,
    target: &PasteTarget,
) -> Result<()> {
    let _delivery = DELIVERY.lock().unwrap();
    send_paste(text, chord, restore, delay, target)
}

pub fn deliver(
    settings: &Settings,
    text: &str,
    auto_paste: bool,
    target: &PasteTarget,
) -> Result<String> {
    let _delivery = DELIVERY.lock().unwrap();
    let inject = &settings.inject;
    if inject.method == "fcitx5" {
        if !auto_paste {
            return Ok("no-insert".into());
        }
        if !target.still_focused() {
            bail!("focused window changed before Fcitx5 delivery");
        }
        super::fcitx5_commit(&paths::fcitx5_socket(), text)?;
        return Ok("fcitx5".into());
    }
    if !auto_paste || !target.still_focused() {
        super::copy_to_clipboard(text)?;
        return Ok("clipboard".into());
    }
    let chord = target.chord(inject);
    send_paste(
        text,
        chord,
        inject.restore_clipboard,
        Duration::from_millis(inject.clipboard_restore_ms),
        target,
    )?;
    Ok(format!("paste({chord})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_override_wins_over_terminal_tag_and_tag_handles_custom_class() {
        let inject = Inject::default();
        let window = PasteTarget::from_window(
            &json!({"class":"custom", "initialClass":"XTerm", "tags":["terminal*"]}),
        );
        assert_eq!(window.chord(&inject), "shift+insert");
        let window = PasteTarget::from_window(&json!({"class":"custom", "tags":["terminal*"]}));
        assert_eq!(window.chord(&inject), "ctrl+shift+v");
        let window = PasteTarget::from_window(&json!({"class":"Firefox"}));
        assert_eq!(window.chord(&inject), "ctrl+v");
    }
}
