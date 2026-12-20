//! Settings model + TOML persistence, Superwhisper-style.
//!
//! The daemon owns `~/.config/aqelio/config.toml`; every client (CLI, panel,
//! tray, settings window) mutates it **through the daemon** (`settings_set`)
//! so changes are validated and applied live. Writes are atomic and bump a
//! `revision` counter so clients can detect races.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::postprocess::DictationOptions;

/// All known dictation languages (SenseVoice support set + auto).
pub const LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Auto (detect)"),
    ("zh", "中文 (Chinese)"),
    ("en", "English"),
    ("ja", "日本語 (Japanese)"),
    ("ko", "한국어 (Korean)"),
    ("yue", "粵語 (Cantonese)"),
];

pub const TONES: &[(&str, &str)] = &[
    ("casual", "Casual"),
    ("semi-casual", "Semi-casual"),
    ("balanced", "Balanced"),
    ("semi-formal", "Semi-formal"),
    ("formal", "Formal"),
];

pub const INDICATOR_STYLES: &[(&str, &str)] = &[
    ("edgeGlow", "Edge glow (focused window border)"),
    ("pill", "Pill (floating capsule)"),
    ("none", "None"),
];

pub const SOUND_THEMES: &[(&str, &str)] = &[
    ("simple", "Simple"),
    ("classic", "Classic"),
    ("mechanical", "Mechanical"),
    ("off", "Off"),
];

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PlaybackBehavior {
    #[default]
    KeepPlaying,
    Duck,
    Mute,
}

pub const INJECT_METHODS: &[(&str, &str)] = &[
    ("clipboard", "Clipboard + paste chord"),
    ("fcitx5", "fcitx5 direct commit (falls back to clipboard)"),
];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct General {
    pub language: String,
    /// Style for the optional LLM cleanup pass (see [cleanup]).
    pub tone: String,
    /// false → copy to clipboard only, no paste chord.
    pub auto_paste: bool,
    pub show_recording_indicator: bool,
    /// edgeGlow | pill | none
    pub recording_indicator_style: String,
    pub enable_sound_effects: bool,
    /// simple | classic | mechanical | off
    pub sound_effect_theme: String,
    /// 0.0 ..= 1.0
    pub sound_effect_volume: f32,
    pub launch_at_login: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            language: "zh".into(),
            tone: "balanced".into(),
            auto_paste: true,
            show_recording_indicator: true,
            recording_indicator_style: "edgeGlow".into(),
            enable_sound_effects: true,
            sound_effect_theme: "simple".into(),
            sound_effect_volume: 0.5,
            launch_at_login: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Audio {
    /// cpal device name substring; empty = system default.
    pub input_device: String,
    /// Keep the mic stream warm so the first syllable is not clipped.
    pub keep_microphone_ready: bool,
    pub default_playback_behavior: PlaybackBehavior,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            input_device: String::new(),
            keep_microphone_ready: true,
            default_playback_behavior: PlaybackBehavior::KeepPlaying,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Shortcuts {
    /// Hyprland chord strings, e.g. "CTRL+ALT+space", "ALT_R", "SUP_R".
    /// Press-to-start / press-to-stop.
    pub toggle: String,
    /// Optional hold-to-talk chord; "" disables.
    pub hold: String,
    /// Pressed while recording → discard.
    pub cancel: String,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            toggle: "CTRL+ALT+space".into(),
            hold: String::new(),
            cancel: "Escape".into(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Inject {
    /// clipboard | fcitx5
    pub method: String,
    /// Chord used when no per-app override matches (Superwhisper's "default").
    pub default_paste_key: String,
    pub restore_clipboard: bool,
    pub clipboard_restore_ms: u64,
    /// Per-app paste chord overrides: app-id/WM_CLASS → chord
    /// ("terminal" is a heuristic key for any terminal). Mirrors
    /// Superwhisper's paste-keys.json.
    pub paste_keys: BTreeMap<String, String>,
}

impl Default for Inject {
    fn default() -> Self {
        let mut paste_keys = BTreeMap::new();
        paste_keys.insert("terminal".into(), "ctrl+shift+v".into());
        paste_keys.insert("xterm".into(), "shift+insert".into());
        paste_keys.insert("urxvt".into(), "shift+insert".into());
        paste_keys.insert("st-256color".into(), "shift+insert".into());
        paste_keys.insert("emacs".into(), "shift+insert".into());
        paste_keys.insert("gvim".into(), "shift+insert".into());
        paste_keys.insert("neovide".into(), "shift+insert".into());
        Self {
            method: "clipboard".into(),
            default_paste_key: "ctrl+v".into(),
            restore_clipboard: true,
            clipboard_restore_ms: 1000,
            paste_keys,
        }
    }
}

/// One ASR engine profile; `engine.profiles` maps names to these and
/// `engine.profile` picks the active one (the core "custom models" feature).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct EngineProfile {
    /// sherpa (local ONNX) | http (OpenAI-compatible /audio/transcriptions).
    pub engine: String,
    /// sherpa model kind for managed downloads; model id for http.
    pub model: String,
    /// Model directory; empty = managed location for `model`.
    pub model_dir: String,
    /// Language for this engine; "" = follow general.language.
    pub language: String,
    pub use_itn: bool,
    /// 0 = library default.
    pub num_threads: i32,
    /// cpu | cuda | vulkan | openvino (experimental).
    pub provider: String,
    /// http engine: OpenAI-compatible base URL, e.g. https://api.groq.com/openai/v1
    pub base_url: String,
    /// http engine: env var holding the bearer token.
    pub api_key_env: String,
}

impl Default for EngineProfile {
    fn default() -> Self {
        Self {
            engine: "sherpa".into(),
            model: "sensevoice-small-int8".into(),
            model_dir: String::new(),
            language: String::new(),
            use_itn: true,
            num_threads: 0,
            provider: "cpu".into(),
            base_url: String::new(),
            api_key_env: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Engine {
    pub profile: String,
    pub profiles: BTreeMap<String, EngineProfile>,
}

impl Default for Engine {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        profiles.insert("default".into(), EngineProfile::default());
        Self { profile: "default".into(), profiles }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Postprocess {
    pub space_between_cjk: bool,
    pub space_around_punct: bool,
    pub fullwidth_to_halfwidth: bool,
    pub strip_trailing_punct: bool,
}

impl Default for Postprocess {
    fn default() -> Self {
        Self {
            space_between_cjk: true,
            space_around_punct: true,
            fullwidth_to_halfwidth: false,
            strip_trailing_punct: false,
        }
    }
}

impl Postprocess {
    pub fn dictation_options(&self) -> DictationOptions {
        DictationOptions {
            fullwidth_to_halfwidth: self.fullwidth_to_halfwidth,
            space_around_punct: self.space_around_punct,
            space_between_cjk: self.space_between_cjk,
            strip_trailing_punct: self.strip_trailing_punct,
        }
    }
}

/// A vocabulary term: recognized text should become `word`; `replacements`
/// are spellings the ASR tends to output instead (Superwhisper "pronounce").
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Term {
    pub word: String,
    pub replacements: Vec<String>,
}

impl Default for Term {
    fn default() -> Self {
        Self { word: String::new(), replacements: Vec::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Vocab {
    pub terms: Vec<Term>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct History {
    pub enabled: bool,
    /// Keep the wav beside each entry so `history retry` can work.
    pub save_audio: bool,
    /// Delete entries older than N days; 0 = keep forever.
    pub retention_days: u32,
}

impl Default for History {
    fn default() -> Self {
        Self { enabled: true, save_audio: false, retention_days: 30 }
    }
}

/// Optional LLM cleanup pass ("tone") via an OpenAI-compatible endpoint.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Cleanup {
    pub enabled: bool,
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    /// Extra instructions appended to the tone prompt.
    pub system_extra: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AsrApi {
    pub enabled: bool,
    pub bind: std::net::IpAddr,
    pub port: u16,
}

impl Default for AsrApi {
    fn default() -> Self {
        Self { enabled: false, bind: std::net::Ipv4Addr::LOCALHOST.into(), port: 8765 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub general: General,
    pub audio: Audio,
    pub shortcuts: Shortcuts,
    pub inject: Inject,
    pub engine: Engine,
    pub asr_api: AsrApi,
    pub postprocess: Postprocess,
    pub vocab: Vocab,
    pub history: History,
    pub cleanup: Cleanup,
    /// Bumped on every saved change; clients use it to avoid clobbering.
    pub revision: u64,
}

impl Settings {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            let s = Settings::default();
            s.save(path)?;
            return Ok(s);
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read config {}", path.display()))?;
        let s: Settings = toml::from_str(&text)
            .with_context(|| format!("parse config {}", path.display()))?;
        s.validate()?;
        Ok(s)
    }

    /// Atomic write: temp file + rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("create {}", dir.display()))?;
        }
        let text = toml::to_string_pretty(self).context("serialize config")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("rename to {}", path.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.asr_api.port == 0 {
            bail!("asr_api.port must be between 1 and 65535");
        }
        if !LANGUAGES.iter().any(|(v, _)| *v == self.general.language) {
            bail!("general.language must be one of {:?}", LANGUAGES.iter().map(|(v, _)| v).collect::<Vec<_>>());
        }
        if !TONES.iter().any(|(v, _)| *v == self.general.tone) {
            bail!("general.tone invalid");
        }
        if !INDICATOR_STYLES.iter().any(|(v, _)| *v == self.general.recording_indicator_style) {
            bail!("general.recordingIndicatorStyle invalid");
        }
        if !SOUND_THEMES.iter().any(|(v, _)| *v == self.general.sound_effect_theme) {
            bail!("general.soundEffectTheme invalid");
        }
        if !(0.0..=1.0).contains(&self.general.sound_effect_volume) {
            bail!("general.soundEffectVolume must be 0.0..=1.0");
        }
        if !INJECT_METHODS.iter().any(|(v, _)| *v == self.inject.method) {
            bail!("inject.method invalid");
        }
        if !self.engine.profiles.contains_key(&self.engine.profile) {
            bail!("engine.profile '{}' is not defined in engine.profiles", self.engine.profile);
        }
        for (name, p) in &self.engine.profiles {
            match p.engine.as_str() {
                "sherpa" => {}
                "http" => {
                    if p.base_url.trim().is_empty() || p.model.trim().is_empty() {
                        bail!("engine profile '{name}': engine=http requires baseUrl and model");
                    }
                }
                other => bail!("engine profile '{name}': engine '{other}' not available yet (sherpa|http)"),
            }
        }
        Ok(())
    }

    /// The active engine profile.
    pub fn active_profile(&self) -> EngineProfile {
        self.engine
            .profiles
            .get(&self.engine.profile)
            .cloned()
            .unwrap_or_default()
    }

    /// Language for ASR: profile override else general.
    pub fn asr_language(&self) -> String {
        let p = self.active_profile();
        if p.language.is_empty() { self.general.language.clone() } else { p.language.clone() }
    }

    /// Set `dot.path` (e.g. "general.language") to a JSON value, validate,
    /// bump revision. Unknown paths and type mismatches are errors.
    pub fn set_path(&mut self, path: &str, value: serde_json::Value) -> Result<()> {
        let mut doc = serde_json::to_value(&*self).context("settings to json")?;
        let parts: Vec<&str> = path.split('.').collect();
        set_in(&mut doc, &parts, value)
            .map_err(|e| anyhow::anyhow!("config path '{path}': {e}"))?;
        let mut next: Settings = serde_json::from_value(doc)
            .with_context(|| format!("invalid value for '{path}'"))?;
        let rev = self.revision;
        next.revision = rev + 1;
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// Get a dot-path as JSON (for clients).
    pub fn get_path(&self, path: &str) -> Result<serde_json::Value> {
        let doc = serde_json::to_value(self).context("settings to json")?;
        let mut cur = &doc;
        for part in path.split('.') {
            cur = cur.get(part).ok_or_else(|| anyhow::anyhow!("unknown config path '{path}'"))?;
        }
        Ok(cur.clone())
    }

    /// Snapshot for clients (settings_get).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    pub fn default_path() -> PathBuf {
        crate::paths::config_dir().join("config.toml")
    }
}

/// Recursive dot-path setter over a JSON document. Only existing keys may be
/// replaced (the typed Settings struct is the schema); lists replace whole.
fn set_in(doc: &mut serde_json::Value, parts: &[&str], value: serde_json::Value) -> Result<()> {
    let part = *parts.first().context("empty config path")?;
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("'{}' is not a section", parts[..parts.len() - 1].join(".")))?;
    if !obj.contains_key(part) {
        bail!("unknown key '{part}' (known: {})", obj.keys().cloned().collect::<Vec<_>>().join(", "));
    }
    if parts.len() == 1 {
        obj.insert(part.to_string(), value);
    } else {
        set_in(obj.get_mut(part).unwrap(), &parts[1..], value)?;
    }
    Ok(())
}

/// Options lists for the settings window / panel (so clients hold no product
/// knowledge, Superwhisper-style).
pub fn options_json() -> serde_json::Value {
    let list = |vals: &[(&str, &str)]| -> Vec<serde_json::Value> {
        vals.iter()
            .map(|(v, l)| serde_json::json!({ "value": v, "label": l }))
            .collect()
    };
    serde_json::json!({
        "languages": list(LANGUAGES),
        "tones": list(TONES),
        "indicatorStyles": list(INDICATOR_STYLES),
        "soundThemes": list(SOUND_THEMES),
        "playbackBehaviors": list(&[
            ("keepPlaying", "Keep playing"),
            ("duck", "Lower volume"),
            ("mute", "Mute while recording"),
        ]),
        "injectMethods": list(INJECT_METHODS),
        "engines": list(&[
            ("sherpa", "sherpa-onnx local (SenseVoice)"),
            ("http", "OpenAI-compatible /audio/transcriptions (Groq, OpenRouter, vLLM…)"),
        ]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_toml() {
        let s = Settings::default();
        let text = toml::to_string_pretty(&s).unwrap();
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn set_path_updates_and_bumps_revision() {
        let mut s = Settings::default();
        s.set_path("general.language", serde_json::json!("en")).unwrap();
        assert_eq!(s.general.language, "en");
        assert_eq!(s.revision, 1);
        s.set_path("general.autoPaste", serde_json::json!(false)).unwrap();
        assert!(!s.general.auto_paste);
        assert_eq!(s.revision, 2);
    }

    #[test]
    fn set_path_rejects_bad_values() {
        let mut s = Settings::default();
        assert!(s.set_path("general.language", serde_json::json!("klingon")).is_err());
        assert!(s.set_path("general.nope", serde_json::json!(1)).is_err());
        assert!(s.set_path("general.language", serde_json::json!(42)).is_err());
        // revision untouched by failures
        assert_eq!(s.revision, 0);
    }

    #[test]
    fn unknown_top_level_key_rejected() {
        let r: Result<Settings, _> = toml::from_str("[general]\nlangauge = \"zz\"\n");
        assert!(r.is_err());
    }

    #[test]
    fn active_profile_falls_back() {
        let s = Settings::default();
        let p = s.active_profile();
        assert_eq!(p.engine, "sherpa");
        assert_eq!(s.asr_language(), "zh");
    }
}
