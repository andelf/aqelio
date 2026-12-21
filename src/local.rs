//! In-process fallbacks (no daemon) + the Hyprland bridge/integration/unit
//! file writers used by `aqelio bridge`, `aqelio hyprland`, `aqelio service`.

use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{bail, Context, Result};

use aqelio_asr::SenseVoice;
use aqelio_core::config::Settings;
use aqelio_core::paths;
use aqelio_homophone::{dictation, embedded_lexicon};

fn settings() -> Result<Settings> {
    Settings::load_or_default(&Settings::default_path())
}

// ---------------- local pipeline (daemon not running) ----------------

pub fn record_local(device: Option<String>, no_paste: bool) -> Result<()> {
    let s = settings()?;
    let wanted = device.as_deref().or(if s.audio.input_device.is_empty() { None } else { Some(&s.audio.input_device) });
    let rec = aqelio_capture::record_until_enter(wanted)?;
    eprintln!("[aqelio] captured {:.1}s", rec.duration_secs());
    if rec.samples.is_empty() {
        bail!("nothing captured — check the microphone");
    }
    let target = aqelio_inject::PasteTarget::capture();
    let samples = rec.to_16k();
    let text = run_in_process(&s, &samples)?;
    println!("{text}");
    if !no_paste && !text.is_empty() {
        if let Err(e) = aqelio_inject::deliver(&s, &text, s.general.auto_paste, &target) {
            eprintln!("[aqelio] inject failed: {e:#}");
        }
    }
    Ok(())
}

pub fn transcribe_local(path: &Path, insert: bool) -> Result<()> {
    let s = settings()?;
    let target = if insert { aqelio_inject::PasteTarget::capture() } else { aqelio_inject::PasteTarget::default() };
    let (samples, rate) = aqelio_core::wav::load_wav(path)?;
    let samples = aqelio_core::resample::resample(&samples, rate, aqelio_capture::TARGET_RATE);
    eprintln!(
        "[aqelio] {} ({:.1}s)",
        path.display(),
        samples.len() as f32 / aqelio_capture::TARGET_RATE as f32
    );
    let text = run_in_process(&s, &samples)?;
    println!("{text}");
    if insert && !text.is_empty() {
        aqelio_inject::deliver(&s, &text, true, &target)?;
    }
    Ok(())
}

fn run_in_process(s: &Settings, samples_16k: &[f32]) -> Result<String> {
    let profile = s.active_profile();
    if samples_16k.is_empty() {
        bail!("no audio captured");
    }
    let t0 = std::time::Instant::now();
    let language = s.asr_language();
    let text = match profile.engine.as_str() {
        "http" => aqelio_core::httpengine::transcribe(&profile, samples_16k, &language)?,
        "sherpa" if profile.model == "sensevoice-small-int8" => {
            let model_dir = if profile.model_dir.is_empty() {
                aqelio_core::models::ensure_sensevoice_model()?
            } else {
                PathBuf::from(&profile.model_dir)
            };
            SenseVoice::with_options(&model_dir, &language, profile.use_itn, profile.num_threads)?
                .transcribe(samples_16k)?
        }
        "sherpa" => bail!("unsupported SenseVoice model '{}'", profile.model),
        engine => bail!("unsupported engine '{engine}'"),
    };
    eprintln!("[aqelio] transcribed in {:.0}ms", t0.elapsed().as_millis());
    let lexicon = embedded_lexicon();
    let rules = dictation::build_rules(&lexicon, &s.vocab.terms);
    Ok(dictation::postprocess(&lexicon, &rules, s, &text))
}

pub fn devices_local() -> Result<()> {
    println!("backend: {}", aqelio_capture::backend_name());
    for d in aqelio_capture::list_input_devices()? {
        let def = if d.is_default { " (system default)" } else { "" };
        println!("- {}{def}", d.name);
    }
    Ok(())
}

pub fn models_list_local() -> Result<()> {
    let dir = paths::models_dir().join(aqelio_core::models::SENSEVOICE_MODEL_DIR);
    let installed = aqelio_core::models::sensevoice_ready(&dir);
    let size = std::fs::metadata(dir.join("model.int8.onnx")).map(|m| m.len()).unwrap_or(0);
    println!(
        "sensevoice-small-int8  ({}, {:.1} MiB)\n  {}",
        if installed { "installed" } else { "missing — aqelio models download" },
        size as f64 / 1_048_576.0,
        dir.display()
    );
    Ok(())
}

// ---------------- Hyprland shortcut bridge ----------------

/// Forward press/release edges in order. A failed connection is dropped so
/// the next edge can reach a restarted daemon without reloading Hyprland.
pub fn bridge() -> Result<()> {
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut daemon = None;
    for line in std::io::stdin().lock().lines() {
        let line = line.context("read bridge stdin")?;
        let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        match request["command"].as_str() {
            Some("bridge_close") => break,
            Some("shortcut_event" | "bridge_close_armed") => {}
            _ => continue,
        }
        let result = (|| -> Result<()> {
            if daemon.is_none() {
                let mut stream = UnixStream::connect(paths::control_socket())?;
                stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                writeln!(stream, r#"{{"version":1,"command":"bridge_close_armed"}}"#)?;
                daemon = Some(BufReader::new(stream));
            }
            if request["command"] == "bridge_close_armed" {
                return Ok(());
            }
            let stream = daemon.as_mut().unwrap();
            writeln!(stream.get_mut(), "{line}")?;
            let mut reply = String::new();
            if stream.read_line(&mut reply)? == 0 {
                bail!("daemon disconnected");
            }
            Ok(())
        })();
        if let Err(e) = result {
            tracing::debug!("shortcut bridge: {e:#}");
            daemon = None;
        }
    }
    Ok(())
}

// ---------------- Hyprland integration (generated lua) ----------------

/// Accept Superwhisper's side-specific modifier names and existing Hyprland aliases.
fn hypr_chord(chord: &str) -> Result<(String, bool)> {
    let chord = chord.trim();
    if chord.is_empty() || chord.eq_ignore_ascii_case("none") {
        return Ok((String::new(), false));
    }
    let mut parts: Vec<_> = chord.split('+').map(str::trim).collect();
    let key = parts.pop().unwrap();
    let side = match key.to_ascii_lowercase().as_str() {
        "leftalt" | "alt_l" => Some("Alt_L"),
        "rightalt" | "alt_r" | "altgr" => Some("Alt_R"),
        "leftsuper" | "super_l" | "sup_l" => Some("Super_L"),
        "rightsuper" | "super_r" | "sup_r" => Some("Super_R"),
        "leftcontrol" | "leftctrl" | "control_l" => Some("Control_L"),
        "rightcontrol" | "rightctrl" | "control_r" => Some("Control_R"),
        "leftshift" | "shift_l" => Some("Shift_L"),
        "rightshift" | "shift_r" => Some("Shift_R"),
        _ => None,
    };
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        bail!("invalid shortcut key '{key}'");
    }
    let solo = parts.is_empty() && side.is_some();
    let mut mods = parts.into_iter().map(|part| match part.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Ok("CTRL"),
        "alt" => Ok("ALT"),
        "shift" => Ok("SHIFT"),
        "super" | "sup" | "meta" | "cmd" => Ok("SUPER"),
        _ => bail!("invalid shortcut modifier '{part}'"),
    }).collect::<Result<Vec<_>>>()?;
    mods.sort_unstable();
    mods.dedup();
    mods.push(side.unwrap_or(key));
    Ok((mods.join("+"), solo))
}

pub fn hypr_lua_body(toggle: &str, hold: &str, cancel: &str) -> Result<String> {
    fn lua_path(path: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;

        let mut literal = String::from("\"");
        for &byte in path.as_os_str().as_bytes() {
            if (b' '..=b'~').contains(&byte) && !matches!(byte, b'"' | b'\\') {
                literal.push(char::from(byte));
            } else {
                write!(literal, "\\{byte:03}").unwrap();
            }
        }
        literal.push('"');
        literal
    }

    let module = lua_path(&paths::config_dir().join("aqelio-shortcuts-v1.so"));
    let fallback = lua_path(&paths::fallback_runtime_dir());
    let mut out = format!(
        "local socket_module_path = {module}\nlocal fallback_runtime_dir = {fallback}\n{}",
        include_str!("shortcuts.lua")
    );
    let mut seen = Vec::<String>::new();
    for (id, chord) in [("toggle", toggle), ("hold", hold), ("cancel", cancel)] {
        let (chord, solo) = hypr_chord(chord)?;
        if !chord.is_empty() {
            let canonical = chord.to_ascii_uppercase();
            if seen.contains(&canonical) {
                bail!("shortcut '{chord}' is assigned more than once");
            }
            seen.push(canonical);
            writeln!(out, r#"bind("{id}", "{chord}", {solo})"#)?;
        }
    }
    Ok(out)
}

/// Create or remove `~/.config/hypr/aqelio.lua` + the hook line in
/// `hyprland.lua`. Safe: only touches its own marker block.
pub fn hypr_write(toggle: &str, hold: &str, cancel: &str, install: bool) -> Result<()> {
    let hypr_dir = dirs::config_dir().context("no XDG config dir")?.join("hypr");
    let lua_path = hypr_dir.join("aqelio.lua");
    let main = hypr_dir.join("hyprland.lua");
    if !main.is_file() {
        bail!("{} not found — aqelio's Hyprland integration targets Omarchy-style lua configs", main.display());
    }
    let main_text = std::fs::read_to_string(&main)?;
    const BEGIN: &str = "-- aqelio managed BEGIN";
    const END: &str = "-- aqelio managed END";
    let mut lines: Vec<String> = main_text.lines().map(str::to_string).collect();
    let begin = lines.iter().position(|l| l.trim() == BEGIN);
    let end = lines.iter().position(|l| l.trim() == END);
    if let (Some(b), Some(e)) = (begin, end) {
        if e >= b {
            lines.drain(b..=e);
        }
    }
    // Omarchy's dictation-backend.lua dofiles ~/.config/<backend>/shortcuts.lua
    // when aqelio is the selected dictation default; ship that copy too so
    // both integration paths exist.
    let omarchy_lua = dirs::config_dir().map(|c| c.join("aqelio").join("shortcuts.lua"));
    let socket_module = paths::config_dir().join("aqelio-shortcuts-v1.so");
    if install {
        let body = hypr_lua_body(toggle, hold, cancel)?;
        std::fs::create_dir_all(paths::config_dir())?;
        // Replace the file atomically: a running compositor may still have the
        // previous inode mapped and must never see that inode truncated.
        let mut pending = tempfile::NamedTempFile::new_in(paths::config_dir())?;
        pending.write_all(include_bytes!(concat!(env!("OUT_DIR"), "/aqelio-shortcuts.so")))?;
        pending.persist(&socket_module)?;
        std::fs::write(&lua_path, &body).with_context(|| format!("write {}", lua_path.display()))?;
        if let Some(om) = &omarchy_lua {
            std::fs::write(om, &body)?;
        }
        lines.push(String::new());
        lines.push(BEGIN.into());
        lines.push("require(\"hypr.aqelio\")".into());
        lines.push(END.into());
    } else {
        if lua_path.is_file() {
            std::fs::remove_file(&lua_path)?;
        }
        if let Some(om) = omarchy_lua {
            if om.is_file() {
                std::fs::remove_file(om).ok();
            }
        }
        if socket_module.is_file() {
            std::fs::remove_file(socket_module)?;
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    if main_text != out {
        std::fs::write(&main, &out).with_context(|| format!("update {}", main.display()))?;
        eprintln!("[aqelio] {} {}", if install { "installed" } else { "removed" }, lua_path.display());
    } else {
        eprintln!("[aqelio] {} unchanged", main.display());
    }
    Ok(())
}

// ---------------- systemd user service ----------------

pub fn ensure_unit_file() -> Result<()> {
    let dir = dirs::config_dir()
        .context("no XDG config dir")?
        .join("systemd")
        .join("user");
    std::fs::create_dir_all(&dir).ok();
    let unit = dir.join("aqelio.service");
    if unit.is_file() {
        return Ok(());
    }
    let daemon = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("aqeliod")))
        .unwrap_or_else(|| PathBuf::from("/usr/bin/aqeliod"));
    let body = format!(
        r#"[Unit]
Description=aqelio dictation daemon
After=graphical-session.target pipewire.service
PartOf=graphical-session.target

[Service]
Type=simple
ExecStart={daemon}
Restart=on-failure
RestartSec=2
KillMode=control-group
TimeoutStopSec=15
UMask=0077

[Install]
WantedBy=graphical-session.target
"#,
        daemon = daemon.display()
    );
    std::fs::write(&unit, body)?;
    eprintln!("[aqelio] wrote {}", unit.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::hypr_lua_body;

    #[test]
    fn lua_has_binds_and_nonblocking_socket() {
        let lua = hypr_lua_body("CTRL+ALT+space", "ALT_R", "Escape").unwrap();
        assert!(lua.contains("luaopen_aqelio_shortcuts"));
        assert!(!lua.contains("io.popen"));
        assert!(lua.contains("shortcut_event"));
        assert!(lua.contains(r#"bind("toggle", "ALT+CTRL+space", false)"#));
        assert!(lua.contains(r#"bind("hold", "Alt_R", true)"#));
        assert!(lua.contains("input.keyboard.key"));
        assert!(lua.contains(r#"bind("cancel", "Escape", false)"#));
        assert!(lua.contains("no_anim"));
    }

    #[test]
    fn lua_without_hold() {
        let lua = hypr_lua_body("F9", "none", "Escape").unwrap();
        assert!(!lua.contains(r#"bind("hold", "#));
        assert!(lua.contains(r#"bind("toggle", "F9", false)"#));
    }
}

/// Run `hyprctl reload` best-effort (used after install/uninstall).
#[allow(dead_code)]
pub fn hyprctl_reload() {
    let _ = std::process::Command::new("hyprctl")
        .arg("reload")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
