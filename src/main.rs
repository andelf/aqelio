//! aqelio — Linux desktop dictation.
//!
//! Thin client of the aqeliod daemon (`$XDG_RUNTIME_DIR/aqelio/control.sock`).
//! `record`/`transcribe` fall back to running the pipeline in-process when no
//! daemon is up; everything else (settings, history, vocab, hotkeys) goes
//! through the daemon, Superwhisper-style.

mod local;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Map, Value};

use aqelio_core::protocol::Client;

#[derive(Parser)]
#[command(name = "aqelio", version, about = "Open-model dictation for the Linux desktop")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Daemon status (phase, device, model, last dictation).
    Status,
    /// Print the most recent dictation text (raw, for scripts/pipes).
    Read,
    /// Toggle recording (start, or stop if already recording).
    Record(RecordArgs),
    /// Start a recording.
    Start {
        /// Use this microphone for subsequent recordings
        #[arg(short, long)]
        device: Option<String>,
    },
    /// Stop the current recording and transcribe.
    Stop,
    /// Stop the current recording and discard it.
    Cancel,
    /// Show or change settings (values are JSON: '"zh"', true, 0.5).
    #[command(subcommand)]
    Settings(SettingsCmd),
    /// Language / tone / indicator / sound-effect settings.
    #[command(subcommand)]
    General(ShowSet),
    /// Microphone settings.
    #[command(subcommand)]
    Audio(AudioCmd),
    /// Hotkey chords (Hyprland lua bridge).
    #[command(subcommand)]
    Shortcuts(ShortcutCmd),
    /// Vocabulary: words the recognizer should know and mishearing fixes.
    #[command(subcommand)]
    Vocab(VocabCmd),
    /// Dictation history.
    #[command(subcommand)]
    History(HistoryCmd),
    /// Recognition models.
    #[command(subcommand)]
    Models(ModelsCmd),
    /// List input devices.
    Devices,
    /// Transcribe a wav file.
    Transcribe(TranscribeArgs),
    /// 注入自检:向当前聚焦窗口走一遍真实投递链路并报告决策明细;
    /// 屏幕上看到那段标记文字即为投递成功。
    InjectTest {
        /// 标记文本(默认带时间戳的自检标记)
        text: Option<String>,
    },
    /// Run the recognition pipeline in-process (no daemon).
    Local(LocalArgs),
    /// Start the daemon (foreground; used by the systemd user service).
    Serve,
    /// Run the recording overlay (edgeGlow / pill). Talks to the daemon.
    Glow,
    /// Run the SNI tray icon (waybar `tray` module, KDE, …).
    #[command(name = "tray-icon")]
    TrayIcon,
    /// Open the settings window (aqelio-panel GUI). Talks to the daemon.
    #[command(name = "settings-window")]
    SettingsWindow,
    /// Forward stdin NDJSON shortcut events to the daemon (Hyprland bridge).
    Bridge,
    /// Environment checks: deps, devices, model, socket, lua bridge.
    Doctor,
    /// Print waybar-compatible status JSON (for a `custom/aqelio` module).
    /// With --watch it streams one object per line as the daemon state changes.
    Tray {
        #[arg(long)]
        watch: bool,
        /// Poll interval (ms) when watching
        #[arg(long, default_value_t = 500)]
        interval_ms: u64,
    },
    /// Manage the Hyprland integration (generated shortcuts.lua).
    #[command(subcommand)]
    Hyprland(HyprCmd),
    /// Manage the systemd user service.
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Send a raw control command (debug): `aqelio ctl status`.
    Ctl {
        /// Command name
        command: String,
        /// Extra args as JSON object, e.g. '{"limit":5}'
        args: Option<String>,
    },
}

#[derive(Args)]
struct RecordArgs {
    /// Pick a microphone (local mode / start without daemon)
    #[arg(short, long)]
    device: Option<String>,
    /// Only print the text; skip clipboard/paste
    #[arg(long)]
    no_paste: bool,
}

#[derive(Subcommand)]
enum SettingsCmd {
    /// Print the whole config (TOML) or one dot-path.
    Show { path: Option<String> },
    /// Set a dot-path, e.g. `settings set general.language '"en"'`.
    Set { path: String, value: String },
    /// Print the daemon's option lists (languages, tones, …).
    Options,
}

#[derive(Subcommand)]
enum ShowSet {
    /// Show current values.
    Show,
    /// Set a key (camelCase, e.g. autoPaste, language, tone).
    Set { key: String, value: String },
}

#[derive(Subcommand)]
enum AudioCmd {
    /// Show devices and the current selection.
    Show,
    /// Select the input device by name substring.
    Select { device: String },
    /// Set an audio.* key.
    Set { key: String, value: String },
}

#[derive(Subcommand)]
enum ShortcutCmd {
    /// Show configured chords.
    Show,
    /// Set a chord: key is toggle|hold|cancel, e.g. `set hold RightAlt`.
    Set { key: String, chord: String },
    /// Regenerate the Hyprland lua from current chords.
    Apply,
}

#[derive(Subcommand)]
enum VocabCmd {
    /// List terms.
    Show,
    /// Add a word (optionally with one known mishearing).
    Add { word: String, replacement: Option<String> },
    /// Remove a term.
    Remove { word: String },
    /// Set the misheard forms for a word.
    Pronounce {
        word: String,
        #[arg(required = true)]
        pronunciations: Vec<String>,
    },
    /// Always rewrite `from` into `to`.
    Replace { from: String, to: String },
    /// Show what postprocessing would output for a text.
    Preview { text: String },
    /// Export terms as CSV.
    Export {
        #[arg(default_value = "-")]
        path: String,
    },
    /// Import terms from CSV (word,pron1|pron2).
    Import { path: String },
}

#[derive(Subcommand)]
enum HistoryCmd {
    /// List dictations.
    List {
        #[arg(long, default_value_t = 50)]
        limit: u64,
        #[arg(long)]
        query: Option<String>,
    },
    /// Delete one entry (permanent).
    Delete { ts: u64, #[arg(long)] confirm: bool },
    /// Delete all entries (permanent).
    Clear { #[arg(long)] confirm: bool },
    /// Re-transcribe a saved recording.
    Retry { ts: u64 },
}

#[derive(Subcommand)]
enum ModelsCmd {
    /// List known models and install state.
    List,
    /// Download missing models.
    Download,
    /// Delete model files.
    Remove { #[arg(long)] confirm: bool },
}

#[derive(Args)]
struct TranscribeArgs {
    /// wav file to transcribe
    file: PathBuf,
    /// Paste the result into the focused window
    #[arg(long)]
    insert: bool,
}

#[derive(Args)]
struct LocalArgs {
    #[command(subcommand)]
    cmd: LocalCmd,
}

#[derive(Subcommand)]
enum LocalCmd {
    /// Record from the mic until Enter (in-process).
    Record {
        #[arg(short, long)]
        device: Option<String>,
        #[arg(long)]
        no_paste: bool,
    },
    /// Transcribe a wav in-process.
    Transcribe {
        file: PathBuf,
        #[arg(long)]
        insert: bool,
    },
    /// List devices in-process.
    Devices,
}

#[derive(Subcommand)]
enum HyprCmd {
    /// Write ~/.config/hypr/aqelio.lua and hook it into hyprland.lua.
    Install,
    /// Remove the generated lua and the hook line.
    Uninstall,
    /// Show whether the bridge is loaded and connected.
    Status,
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// systemctl --user enable --now aqelio.service.
    Enable,
    /// systemctl --user disable --now.
    Disable,
    /// Start/stop/restart (start is default).
    Start,
    Stop,
    Restart,
    /// systemctl status tail.
    Status,
}

fn main() -> ExitCode {
    if let Some(result) = aqelio_inject::clipboard_owner_if_requested() {
        if let Err(e) = result {
            eprintln!("[aqelio] clipboard owner: {e:#}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    // behave like a CLI when piped into `head`: exit quietly on EPIPE
    ignore_sigpipe();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[aqelio] error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Status => cmd_status(),
        Commands::Read => {
            let st = daemon_call("status", Map::new())?;
            let text = st["last"]["text"].as_str().unwrap_or("");
            println!("{text}");
            Ok(())
        }
        Commands::Record(args) => cmd_record(args),
        Commands::Start { device } => cmd_start(device),
        Commands::Stop => daemon_call("stop", Map::new()).and_then(print_pretty),
        Commands::Cancel => daemon_call("cancel", Map::new()).and_then(print_pretty),
        Commands::Settings(cmd) => cmd_settings(cmd),
        Commands::General(cmd) => cmd_general(cmd),
        Commands::Audio(cmd) => cmd_audio(cmd),
        Commands::Shortcuts(cmd) => cmd_shortcuts(cmd),
        Commands::Vocab(cmd) => cmd_vocab(cmd),
        Commands::History(cmd) => cmd_history(cmd),
        Commands::Models(cmd) => cmd_models(cmd),
        Commands::Devices => cmd_devices(),
        Commands::Transcribe(args) => cmd_transcribe(args),
        Commands::InjectTest { text } => cmd_inject_test(text),
        Commands::Local(args) => match args.cmd {
            LocalCmd::Record { device, no_paste } => local::record_local(device, no_paste),
            LocalCmd::Transcribe { file, insert } => local::transcribe_local(&file, insert),
            LocalCmd::Devices => local::devices_local(),
        },
        Commands::Serve => cmd_serve(),
        Commands::Glow => exec_sibling("aqelio-glow", &[]),
        Commands::TrayIcon => exec_sibling("aqelio-tray", &[]),
        Commands::SettingsWindow => exec_sibling("aqelio-panel", &[]),
        Commands::Bridge => local::bridge(),
        Commands::Tray { watch, interval_ms } => cmd_tray(watch, interval_ms),
        Commands::Doctor => cmd_doctor(),
        Commands::Hyprland(cmd) => cmd_hyprland(cmd),
        Commands::Service(cmd) => cmd_service(cmd),
        Commands::Ctl { command, args } => {
            let mut map = Map::new();
            if let Some(a) = args {
                match serde_json::from_str::<Value>(&a) {
                    Ok(Value::Object(o)) => map = o,
                    Ok(_) => bail!("args must be a JSON object"),
                    Err(e) => bail!("bad args json: {e}"),
                }
            }
            daemon_call(&command, map).and_then(print_pretty)
        }
    }
}

// ---------------- daemon plumbing ----------------

fn socket_path() -> PathBuf {
    aqelio_core::paths::control_socket()
}

fn daemon_up() -> bool {
    aqelio_core::protocol::daemon_alive(&socket_path())
}

fn daemon_call(command: &str, mut args: Map<String, Value>) -> Result<Value> {
    let mut client = Client::connect(&socket_path())?;
    client.set_timeout(std::time::Duration::from_secs(600))?;
    args.insert("command".into(), json!(command));
    let reply = client.call(Value::Object(args))?;
    if let Some(err) = aqelio_core::protocol::error_of(&reply) {
        bail!("{err}");
    }
    Ok(reply)
}

fn print_pretty(v: Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

fn parse_value(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_string()))
}

fn require_daemon() -> Result<()> {
    if !daemon_up() {
        bail!(
            "the aqelio daemon is not running — start it with:\n  systemctl --user start aqelio   (or: aqelio serve)"
        );
    }
    Ok(())
}

// ---------------- commands ----------------

fn cmd_status() -> Result<()> {
    if !daemon_up() {
        println!("daemon: not running (start with `systemctl --user start aqelio` or `aqelio serve`)");
        return Ok(());
    }
    let st = daemon_call("status", Map::new())?;
    let phase = st["phase"].as_str().unwrap_or("?");
    println!("daemon: running ({}), phase: {phase}", st["daemon"]["version"].as_str().unwrap_or("?"));
    if let Some(dev) = st["device"].as_object() {
        println!("mic:    {} @ {} Hz", dev["name"].as_str().unwrap_or("?"), dev["rate"].as_i64().unwrap_or(0));
    } else {
        println!("mic:    (none!)");
    }
    println!("model:  {}", st["model"].as_str().unwrap_or("(not loaded yet)"));
    println!(
        "bridge: {} hyprland shortcut bridge(s)",
        st["bridge"]["connected"].as_i64().unwrap_or(0)
    );
    println!("history: {} entries", st["history"]["count"].as_i64().unwrap_or(0));
    if let Some(last) = st["last"].as_object() {
        let secs = last["audio_seconds"].as_f64().unwrap_or(0.0);
        let ms = last["transcribe_ms"].as_i64().unwrap_or(0);
        let del = last["delivery"].as_str().unwrap_or("");
        let failed = last["failed"].as_bool().unwrap_or(false);
        let text = last["text"].as_str().unwrap_or("");
        if failed {
            println!("last:   FAILED — {}", last["error"].as_str().unwrap_or(""));
        } else {
            println!("last:   {text}\n        ({secs:.1}s audio, {ms}ms, via {del})");
        }
    }
    if let Some(e) = st["lastError"].as_str().filter(|s| !s.is_empty()) {
        println!("error:  {e}");
    }
    Ok(())
}

fn cmd_record(args: RecordArgs) -> Result<()> {
    if daemon_up() {
        let st = daemon_call("status", Map::new())?;
        let recording = st["phase"].as_str() == Some("recording");
        let cmd = if recording { "stop" } else { "start" };
        if let Some(_d) = args.device {
            eprintln!("[aqelio] note: --device only applies without a daemon; use `aqelio audio select NAME`");
        }
        let reply = daemon_call(cmd, Map::new())?;
        println!("{}", reply["phase"].as_str().unwrap_or("?"));
        return Ok(());
    }
    // no daemon: in-process one-shot
    local::record_local(args.device, args.no_paste)
}

fn cmd_start(device: Option<String>) -> Result<()> {
    require_daemon()?;
    if let Some(d) = device {
        let mut m = Map::new();
        m.insert("device".into(), json!(d));
        daemon_call("audio_select", m)?;
    }
    daemon_call("start", Map::new()).and_then(print_pretty)
}

fn cmd_settings(cmd: SettingsCmd) -> Result<()> {
    match cmd {
        SettingsCmd::Show { path } => {
            let reply = daemon_call("settings_get", Map::new())?;
            let cfg = &reply["config"];
            match path {
                None => {
                    let as_toml = json_to_toml_string(cfg);
                    print!("{as_toml}");
                }
                Some(p) => {
                    let mut cur = cfg;
                    for part in p.split('.') {
                        cur = cur.get(part).with_context(|| format!("unknown path '{p}'"))?;
                    }
                    println!("{}", serde_json::to_string_pretty(cur)?);
                }
            }
            Ok(())
        }
        SettingsCmd::Set { path, value } => {
            let mut m = Map::new();
            m.insert("path".into(), json!(path));
            m.insert("value".into(), parse_value(&value));
            daemon_call("settings_set", m).and_then(print_pretty)
        }
        SettingsCmd::Options => {
            let reply = daemon_call("settings_get", Map::new())?;
            print_pretty(reply["options"].clone())
        }
    }
}

/// Map friendly general keys to config paths (Superwhisper CLI parity).
fn general_key_path(key: &str) -> Result<String> {
    let k = match key {
        "autoPasteEnabled" => "autoPaste",
        "launchAtLogin" | "loginItem" => "launchAtLogin",
        "enableSoundEffects" => "enableSoundEffects",
        "soundEffectVolume" => "soundEffectVolume",
        "soundEffectTheme" => "soundEffectTheme",
        "showRecordingIndicator" => "showRecordingIndicator",
        "recordingIndicatorStyle" => "recordingIndicatorStyle",
        other => other,
    };
    match k {
        "language" | "tone" | "autoPaste" | "launchAtLogin" | "enableSoundEffects"
        | "soundEffectVolume" | "soundEffectTheme" | "showRecordingIndicator"
        | "recordingIndicatorStyle" => Ok(format!("general.{k}")),
        other if other.starts_with("general.") => Ok(other.to_string()),
        other => bail!("unknown general key '{other}'"),
    }
}

fn cmd_general(cmd: ShowSet) -> Result<()> {
    match cmd {
        ShowSet::Show => {
            let reply = daemon_call("settings_get", Map::new())?;
            print_pretty(serde_json::json!({
                "config": reply["config"]["general"],
                "options": reply["options"],
            }))
        }
        ShowSet::Set { key, value } => {
            let path = general_key_path(&key)?;
            let mut m = Map::new();
            m.insert("path".into(), json!(path));
            m.insert("value".into(), parse_value(&value));
            daemon_call("settings_set", m).and_then(print_pretty)
        }
    }
}

fn cmd_audio(cmd: AudioCmd) -> Result<()> {
    match cmd {
        AudioCmd::Show => {
            let settings = daemon_call("settings_get", Map::new())?;
            let devices = daemon_call("devices_list", Map::new())?;
            print_pretty(json!({
                "config": settings["config"]["audio"],
                "backend": devices["backend"],
                "current": devices["current"],
                "devices": devices["devices"],
            }))
        }
        AudioCmd::Select { device } => {
            let mut m = Map::new();
            m.insert("device".into(), json!(device));
            daemon_call("audio_select", m).and_then(print_pretty)
        }
        AudioCmd::Set { key, value } => {
            let path = if key.contains('.') { key } else { format!("audio.{key}") };
            let mut m = Map::new();
            m.insert("path".into(), json!(path));
            m.insert("value".into(), parse_value(&value));
            daemon_call("settings_set", m).and_then(print_pretty)
        }
    }
}

fn cmd_shortcuts(cmd: ShortcutCmd) -> Result<()> {
    match cmd {
        ShortcutCmd::Show => {
            let reply = daemon_call("settings_get", Map::new())?;
            print_pretty(reply["config"]["shortcuts"].clone())
        }
        ShortcutCmd::Set { key, chord } => {
            if !matches!(key.as_str(), "toggle" | "hold" | "cancel") {
                bail!("shortcut key must be toggle|hold|cancel");
            }
            let mut m = Map::new();
            m.insert("path".into(), json!(format!("shortcuts.{key}")));
            m.insert("value".into(), json!(chord));
            daemon_call("settings_set", m).and_then(print_pretty)?;
            println!("saved — run `aqelio hyprland install` + hyprctl reload to update key bindings");
            Ok(())
        }
        ShortcutCmd::Apply => crate::cmd_hyprland(HyprCmd::Install),
    }
}

fn cmd_vocab(cmd: VocabCmd) -> Result<()> {
    match cmd {
        VocabCmd::Show => {
            let reply = daemon_call("vocab_list", Map::new())?;
            let terms = reply["terms"].as_array().cloned().unwrap_or_default();
            if terms.is_empty() {
                println!("(no vocabulary terms — add with `aqelio vocab add WORD`)");
            }
            for t in terms {
                let reps = t["replacements"].as_array().cloned().unwrap_or_default();
                let reps: Vec<&str> = reps.iter().filter_map(Value::as_str).collect();
                println!(
                    "{}{}",
                    t["word"].as_str().unwrap_or("?"),
                    if reps.is_empty() { String::new() } else { format!("   ← {}", reps.join(", ")) }
                );
            }
            Ok(())
        }
        VocabCmd::Add { word, replacement } => {
            let mut m = Map::new();
            m.insert("word".into(), json!(word));
            if let Some(r) = replacement {
                m.insert("replacement".into(), json!(r));
            }
            daemon_call("vocab_add", m).and_then(print_pretty)
        }
        VocabCmd::Remove { word } => {
            let mut m = Map::new();
            m.insert("word".into(), json!(word));
            daemon_call("vocab_remove", m).and_then(print_pretty)
        }
        VocabCmd::Pronounce { word, pronunciations } => {
            let mut m = Map::new();
            m.insert("word".into(), json!(word));
            m.insert("pronunciations".into(), json!(pronunciations));
            daemon_call("vocab_pronounce", m).and_then(print_pretty)
        }
        VocabCmd::Replace { from, to } => {
            let mut m = Map::new();
            m.insert("from".into(), json!(from));
            m.insert("to".into(), json!(to));
            daemon_call("vocab_replace", m).and_then(print_pretty)
        }
        VocabCmd::Preview { text } => {
            let mut m = Map::new();
            m.insert("text".into(), json!(text));
            let reply = daemon_call("vocab_preview", m)?;
            println!("{}", reply["output"].as_str().unwrap_or(""));
            Ok(())
        }
        VocabCmd::Export { path } => {
            let reply = daemon_call("vocab_list", Map::new())?;
            let mut out = String::from("word,replacements\n");
            for t in reply["terms"].as_array().cloned().unwrap_or_default() {
                let word = t["word"].as_str().unwrap_or("");
                let reps_arr = t["replacements"].as_array().cloned().unwrap_or_default();
                let reps: Vec<&str> = reps_arr.iter().filter_map(Value::as_str).collect();
                out.push_str(&format!("{},\"{}\"\n", word, reps.join("|")));
            }
            if path == "-" {
                print!("{out}");
            } else {
                std::fs::write(&path, out)?;
                println!("wrote {path}");
            }
            Ok(())
        }
        VocabCmd::Import { path } => {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("read {path}"))?;
            let mut n = 0;
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with("word,") {
                    continue;
                }
                let mut parts = line.splitn(2, ',');
                let word = parts.next().unwrap_or("").trim().trim_matches('"');
                if word.is_empty() {
                    continue;
                }
                let reps = parts
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .split('|')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>();
                let mut m = Map::new();
                m.insert("word".into(), json!(word));
                if let Some(first) = reps.first() {
                    m.insert("replacement".into(), json!(first));
                }
                daemon_call("vocab_add", m)?;
                for r in reps.iter().skip(1) {
                    let mut m = Map::new();
                    m.insert("word".into(), json!(word));
                    m.insert("replacement".into(), json!(r));
                    daemon_call("vocab_add", m)?;
                }
                n += 1;
            }
            println!("imported {n} terms");
            Ok(())
        }
    }
}

fn cmd_history(cmd: HistoryCmd) -> Result<()> {
    match cmd {
        HistoryCmd::List { limit, query } => {
            let mut m = Map::new();
            m.insert("limit".into(), json!(limit));
            if let Some(q) = query {
                m.insert("query".into(), json!(q));
            }
            let reply = daemon_call("history_list", m)?;
            let items = reply["items"].as_array().cloned().unwrap_or_default();
            println!("{} total, showing {}:", reply["total"].as_i64().unwrap_or(0), items.len());
            for e in items {
                let ts = e["ts"].as_i64().unwrap_or(0);
                let when = format_epoch(ts as u64);
                if e["failed"].as_bool().unwrap_or(false) {
                    println!("{ts}  {when}  FAILED: {}", e["error"].as_str().unwrap_or(""));
                } else {
                    let text = e["text"].as_str().unwrap_or("");
                    let preview: String = text.chars().take(80).collect();
                    println!("{ts}  {when}  {preview}");
                }
            }
            Ok(())
        }
        HistoryCmd::Delete { ts, confirm } => {
            if !confirm {
                bail!("refusing to delete history entry {ts} without --confirm");
            }
            let mut m = Map::new();
            m.insert("ts".into(), json!(ts));
            m.insert("confirm".into(), json!(true));
            daemon_call("history_delete", m).and_then(print_pretty)
        }
        HistoryCmd::Clear { confirm } => {
            if !confirm {
                bail!("refusing to clear ALL history without --confirm");
            }
            let mut m = Map::new();
            m.insert("confirm".into(), json!(true));
            daemon_call("history_clear", m).and_then(print_pretty)
        }
        HistoryCmd::Retry { ts } => {
            let mut m = Map::new();
            m.insert("ts".into(), json!(ts));
            daemon_call("history_retry", m).and_then(print_pretty)
        }
    }
}

fn cmd_models(cmd: ModelsCmd) -> Result<()> {
    match cmd {
        ModelsCmd::List => {
            if daemon_up() {
                let reply = daemon_call("models_list", Map::new())?;
                for m in reply["models"].as_array().cloned().unwrap_or_default() {
                    let state = if m["installed"].as_bool().unwrap_or(false) { "installed" } else { "missing" };
                    let size = m["sizeBytes"].as_u64().unwrap_or(0);
                    println!("{}  ({}, {:.1} MiB)\n  {}", m["id"].as_str().unwrap_or("?"), state, size as f64 / 1_048_576.0, m["dir"].as_str().unwrap_or(""));
                }
                if reply["downloading"].as_bool().unwrap_or(false) {
                    println!("(a download is in progress)");
                }
                return Ok(());
            }
            local::models_list_local()
        }
        ModelsCmd::Download => {
            if daemon_up() {
                daemon_call("models_download", Map::new()).and_then(print_pretty)?;
                println!("download running in daemon — watch `aqelio status`");
                return Ok(());
            }
            let dir = aqelio_core::models::ensure_sensevoice_model()?;
            println!("SenseVoice ready at {}", dir.display());
            Ok(())
        }
        ModelsCmd::Remove { confirm } => {
            if !confirm {
                bail!("refusing to remove models without --confirm");
            }
            let mut m = Map::new();
            m.insert("confirm".into(), json!(true));
            daemon_call("models_remove", m).and_then(print_pretty)
        }
    }
}

fn cmd_inject_test(text: Option<String>) -> Result<()> {
    let mut m = Map::new();
    if let Some(t) = text {
        m.insert("text".into(), json!(t));
    }
    let reply = daemon_call("inject_test", m)?;
    if reply["ok"].as_bool().unwrap_or(false) {
        println!(
            "注入链路 OK: {} (窗口: {}, vk: {}, {}ms)",
            reply["via"].as_str().unwrap_or("?"),
            reply["focusedWindow"].as_str().unwrap_or("(unknown)"),
            reply["virtualKeyboard"],
            reply["ms"].as_u64().unwrap_or(0)
        );
        println!(
            "若你当前焦点窗口里出现了「{}」,注入完全正常。",
            reply["text"].as_str().unwrap_or("")
        );
    } else {
        println!(
            "注入失败: {} (窗口: {}, vk: {})",
            reply["error"].as_str().unwrap_or("?"),
            reply["focusedWindow"].as_str().unwrap_or("(unknown)"),
            reply["virtualKeyboard"]
        );
    }
    Ok(())
}

fn cmd_devices() -> Result<()> {
    if daemon_up() {
        let reply = daemon_call("devices_list", Map::new())?;
        println!("backend: {}  (current: {})", reply["backend"].as_str().unwrap_or("?"), reply["current"].as_str().unwrap_or("(none)"));
        for d in reply["devices"].as_array().cloned().unwrap_or_default() {
            let def = if d["isDefault"].as_bool().unwrap_or(false) { " (system default)" } else { "" };
            println!("- {}{def}", d["name"].as_str().unwrap_or("?"));
        }
        return Ok(());
    }
    local::devices_local()
}

fn cmd_transcribe(args: TranscribeArgs) -> Result<()> {
    if daemon_up() {
        let mut m = Map::new();
        m.insert("path".into(), json!(args.file.display().to_string()));
        m.insert("insert".into(), json!(args.insert));
        let reply = daemon_call("transcribe_file", m)?;
        let _ = reply;
        // wait for completion
        loop {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let st = daemon_call("status", Map::new())?;
            if !matches!(st["phase"].as_str(), Some("transcribing" | "delivering")) {
                let last = &st["last"];
                if let Some(text) = last["text"].as_str() {
                    if last["failed"].as_bool().unwrap_or(false) {
                        bail!("transcription failed: {}", last["error"].as_str().unwrap_or(""));
                    }
                    println!("{text}");
                }
                if let Some(e) = st["lastError"].as_str().filter(|s| !s.is_empty()) {
                    eprintln!("[aqelio] {e}");
                }
                return Ok(());
            }
        }
    }
    local::transcribe_local(&args.file, args.insert)
}

/// Run a sibling aqelio binary (same dir as this executable, else PATH).
fn exec_sibling(name: &str, args: &[&str]) -> Result<()> {
    let candidate = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .filter(|p| p.is_file());
    let bin = candidate.unwrap_or_else(|| PathBuf::from(name));
    let status = std::process::Command::new(&bin)
        .args(args)
        .status()
        .with_context(|| format!("failed to run {name} — is it built? (cargo build -p {name})"))?;
    std::process::exit(status.code().unwrap_or(1));
}

fn cmd_serve() -> Result<()> {
    exec_sibling("aqeliod", &[])
}

fn format_epoch(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // civil-from-days (Howard Hinnant), no chrono dep
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y0 = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y0 + 1 } else { y0 };
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

// ---------------- waybar tray ----------------

fn cmd_tray(watch: bool, interval_ms: u64) -> Result<()> {
    loop {
        let obj = tray_json()?;
        // waybar custom/json: one compact object per line, flushed immediately
        println!("{}", serde_json::to_string(&obj)?);
        std::io::Write::flush(&mut std::io::stdout()).ok();
        if !watch {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
    }
}

fn tray_json() -> Result<Value> {
    if !daemon_up() {
        return Ok(json!({
            "text": "🎙", "class": "down", "alt": "down",
            "tooltip": "aqelio: daemon not running\nstart: systemctl --user start aqelio"
        }));
    }
    let st = daemon_call("status", Map::new())?;
    let phase = st["phase"].as_str().unwrap_or("idle");
    let secs = st["seconds"].as_f64().unwrap_or(0.0);
    let last = st["last"].as_object();
    let mut tooltip = String::from("aqelio");
    if let Some(dev) = st["device"].as_object() {
        tooltip.push_str(&format!("\nmic: {}", dev["name"].as_str().unwrap_or("?")));
    }
    if let Some(m) = st["model"].as_str() {
        tooltip.push_str(&format!("\nmodel: {m}"));
    }
    if let Some(l) = last {
        let t: String = l["text"].as_str().unwrap_or("").chars().take(120).collect();
        if !t.is_empty() {
            tooltip.push_str(&format!("\nlast: {t}"));
        }
    }
    let (text, class) = match phase {
        "recording" => ("⏺", "recording"),
        "transcribing" => ("◌", "transcribing"),
        "delivering" => ("◌", "delivering"),
        _ => ("🎙", "idle"),
    };
    let label = if phase == "recording" {
        format!("{text} {:.0}", secs)
    } else {
        text.to_string()
    };
    Ok(json!({
        "text": label,
        "class": class,
        "alt": class,
        "tooltip": tooltip,
    }))
}

// ---------------- doctor ----------------

fn cmd_doctor() -> Result<()> {
    let mut ok = true;
    let mut line = |name: &str, good: bool, detail: &str| {
        let tag = if good { "OK  " } else { "FAIL" };
        if !good {
            ok = false;
        }
        println!("[{tag}] {name}: {detail}");
    };

    line("wayland", std::env::var_os("WAYLAND_DISPLAY").is_some(), &format!("WAYLAND_DISPLAY={:?}", std::env::var("WAYLAND_DISPLAY").unwrap_or_default()));
    let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some();
    line("hyprland", hyprland, &format!("HYPRLAND_INSTANCE_SIGNATURE={}", if hyprland { "set" } else { "unset" }));

    for (tool, pkg) in [("wl-copy", "wl-clipboard")] {
        let found = which(tool);
        line(tool, found.is_some(), &found.unwrap_or_else(|| format!("not in PATH — install {pkg}")));
    }

    let sock = socket_path();
    let alive = daemon_up();
    line("daemon", alive, &format!("socket {} {}", sock.display(), if alive { "alive" } else { "not running (aqelio serve / systemctl --user start aqelio)" }));
    if alive {
        if let Ok(st) = daemon_call("status", Map::new()) {
            let connected = st["bridge"]["connected"].as_i64().unwrap_or(0);
            line("hypr bridge", connected > 0, &format!("{connected} shortcut bridge(s) connected"));
            let mic_ok = st["device"].is_object();
            line("microphone", mic_ok, st["device"]["name"].as_str().unwrap_or("none"));
        }
    }
    let model_dir = aqelio_core::models::models_base_dir().join(aqelio_core::models::SENSEVOICE_MODEL_DIR);
    line("model", model_dir.join("model.int8.onnx").is_file(), &model_dir.display().to_string());

    let lua = dirs::config_dir().map(|d| d.join("hypr").join("aqelio.lua"));
    line("hypr integration", lua.as_ref().is_some_and(|p| p.is_file()), &format!("{} (aqelio hyprland install)", lua.map(|p| p.display().to_string()).unwrap_or_default()));

    if ok {
        println!("\naqelio looks healthy.");
        Ok(())
    } else {
        bail!("doctor found problems (see above)");
    }
}

fn which(tool: &str) -> Option<String> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(tool))
            .find(|p| p.is_file())
            .map(|p| p.display().to_string())
    })
}

// ---------------- hyprland integration ----------------

fn cmd_hyprland(cmd: HyprCmd) -> Result<()> {
    match cmd {
        HyprCmd::Install | HyprCmd::Uninstall => {
            let chords = if daemon_up() {
                let reply = daemon_call("settings_get", Map::new())?;
                let s = &reply["config"]["shortcuts"];
                (
                    s["toggle"].as_str().unwrap_or("CTRL+ALT+space").to_string(),
                    s["hold"].as_str().unwrap_or("").to_string(),
                    s["cancel"].as_str().unwrap_or("Escape").to_string(),
                )
            } else {
                let settings = aqelio_core::config::Settings::load_or_default(&aqelio_core::config::Settings::default_path())?;
                (settings.shortcuts.toggle, settings.shortcuts.hold, settings.shortcuts.cancel)
            };
            local::hypr_write(&chords.0, &chords.1, &chords.2, matches!(cmd, HyprCmd::Install))?;
            println!("run `hyprctl reload` (or re-login) to (un)load the bridge");
            Ok(())
        }
        HyprCmd::Status => {
            let lua = dirs::config_dir().context("no XDG config dir")?.join("hypr/aqelio.lua");
            println!("generated lua: {} ({}).", lua.display(), if lua.is_file() { "installed" } else { "not installed" });
            if daemon_up() {
                let st = daemon_call("status", Map::new())?;
                println!("bridges connected: {}", st["bridge"]["connected"].as_i64().unwrap_or(0));
            }
            Ok(())
        }
    }
}

// ---------------- service ----------------

fn systemctl_user(args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .arg("aqelio.service")
        .status()
        .context("run systemctl --user")?;
    if !status.success() {
        bail!("systemctl exited with {status}");
    }
    Ok(())
}

fn cmd_service(cmd: ServiceCmd) -> Result<()> {
    match cmd {
        ServiceCmd::Enable => {
            local::ensure_unit_file()?;
            systemctl_user(&["enable", "--now"])?;
            println!("aqelio.service enabled and started");
        }
        ServiceCmd::Disable => {
            systemctl_user(&["disable", "--now"])?;
            println!("aqelio.service disabled");
        }
        ServiceCmd::Start => systemctl_user(&["start"])?,
        ServiceCmd::Stop => systemctl_user(&["stop"])?,
        ServiceCmd::Restart => systemctl_user(&["restart"])?,
        ServiceCmd::Status => {
            let status = std::process::Command::new("systemctl")
                .args(["--user", "status", "aqelio.service"])
                .status()
                .context("run systemctl --user status")?;
            std::process::exit(status.code().unwrap_or(1));
        }
    }
    Ok(())
}

/// Restore default SIGPIPE handling so piping to `head` doesn't panic.
fn ignore_sigpipe() {
    // SIGPIPE = 13, SIG_DFL = 0
    unsafe extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    unsafe {
        signal(13, 0);
    }
}

/// Render JSON as TOML-ish for `settings show` (uses the toml crate).
fn json_to_toml_string(v: &Value) -> String {
    match serde_json::from_value::<toml::Value>(v.clone()) {
        Ok(toml::Value::Table(t)) => toml::to_string_pretty(&t).unwrap_or_default(),
        Ok(other) => other.to_string(),
        Err(_) => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}
