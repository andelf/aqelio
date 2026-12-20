//! The settings window: header (live status), tab bar, one tab per section.
//! All daemon traffic goes through the worker in `client`; this module only
//! renders and turns edits into `settings_set`-style jobs.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};
use serde_json::{json, Value};

use aqelio_core::paths;

use crate::client::{self, request_json, Job, StatusSlot};
use crate::{theme::Palette, util};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Formatting,
    Audio,
    Shortcuts,
    Vocabulary,
    History,
    Engine,
    About,
}

const TABS: [(Tab, &str); 8] = [
    (Tab::General, "Dictation"),
    (Tab::Formatting, "Formatting"),
    (Tab::Audio, "Audio"),
    (Tab::Shortcuts, "Shortcuts"),
    (Tab::Vocabulary, "Vocabulary"),
    (Tab::History, "History"),
    (Tab::Engine, "Engine"),
    (Tab::About, "About"),
];

const PROVIDERS: [(&str, &str); 4] = [
    ("cpu", "cpu"),
    ("cuda", "cuda"),
    ("vulkan", "vulkan"),
    ("openvino", "openvino (experimental)"),
];

const GREEN: Color32 = Color32::from_rgb(70, 190, 100);
const RED: Color32 = Color32::from_rgb(225, 80, 80);
const AMBER: Color32 = Color32::from_rgb(235, 190, 60);

/// (request, reply-tag) pairs collected inside UI closures, sent afterwards.
type Action = (Value, String);

fn push(actions: &mut Vec<Action>, cmd: &str, args: &[(&str, Value)], tag: &str) {
    actions.push((request_json(cmd, args), tag.to_string()));
}

fn options_items(opts: &Value, key: &str) -> Vec<(String, String)> {
    opts.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|o| {
                    Some((o.get("value")?.as_str()?.to_string(), o.get("label")?.as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// TextEdit + validation hint + Save button, returning the value to store.
/// Save (not on-change) because free text like chords/dir paths must not be
/// sent mid-typing.
fn text_row(
    ui: &mut Ui,
    draft: &mut Option<String>,
    cfg: &Value,
    path: &str,
    label: &str,
    is_chord: bool,
) -> Option<String> {
    let mut local = draft.clone().unwrap_or_else(|| client::get_str(cfg, path, ""));
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(label);
        if ui.add(egui::TextEdit::singleline(&mut local).desired_width(200.0)).changed() {
            *draft = Some(local.clone());
        }
        if is_chord {
            match util::parse_chord(&local) {
                Ok(_) => {
                    if local.trim().is_empty() || local.trim().eq_ignore_ascii_case("none") {
                        ui.weak("Not set");
                    } else {
                        ui.strong("OK");
                    }
                }
                Err(e) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
            }
        }
        if ui.button("Save").clicked() {
            action = Some(local.clone());
        }
    });
    if action.is_some() {
        *draft = None;
    }
    action
}

pub struct PanelApp {
    jobs_tx: Sender<Job>,
    replies_rx: Receiver<(String, Value)>,
    status: Arc<Mutex<StatusSlot>>,

    /// Full `Settings` JSON from `settings_get` (camelCase), Null until loaded.
    config: Value,
    /// `options_json()` from the daemon — clients hold no product knowledge.
    options: Value,

    tab: Tab,
    error: Option<String>,

    devices: Value,
    models: Value,
    models_downloading: bool,

    vocab: Vec<util::TermRow>,
    vocab_word: String,
    vocab_replacement: String,
    vocab_preview_in: String,
    vocab_preview_out: String,

    history: Vec<Value>,
    history_total: usize,
    history_more: bool,
    history_offset: usize,
    history_query: String,
    history_pending_delete: Option<u64>,
    history_clear_field: String,
    history_seen: usize,

    omarchy_shortcuts: Vec<(&'static str, &'static str)>,
    sc_toggle: Option<String>,
    sc_hold: Option<String>,
    sc_cancel: Option<String>,
    eng_model_dir: Option<String>,
    eng_lang: Option<String>,
    api_bind: Option<String>,
    api_port: Option<String>,

    last_check: Instant,
    theme: Palette,
    theme_checked: Instant,
}

impl PanelApp {
    pub fn new(ctx: &egui::Context) -> Self {
        let (jobs_tx, replies_rx, status) = client::spawn_worker(ctx);
        let theme = Palette::read();
        theme.apply(ctx);
        let app = Self {
            jobs_tx,
            replies_rx,
            status,
            config: Value::Null,
            options: Value::Null,
            tab: Tab::General,
            error: None,
            devices: Value::Null,
            models: Value::Null,
            models_downloading: false,
            vocab: Vec::new(),
            vocab_word: String::new(),
            vocab_replacement: String::new(),
            vocab_preview_in: String::new(),
            vocab_preview_out: String::new(),
            history: Vec::new(),
            history_total: 0,
            history_more: false,
            history_offset: 0,
            history_query: String::new(),
            history_pending_delete: None,
            history_clear_field: String::new(),
            history_seen: usize::MAX,
            omarchy_shortcuts: Vec::new(),
            sc_toggle: None,
            sc_hold: None,
            sc_cancel: None,
            eng_model_dir: None,
            eng_lang: None,
            api_bind: None,
            api_port: None,
            last_check: Instant::now(),
            theme,
            theme_checked: Instant::now(),
        };
        app.request_settings();
        app
    }

    // ---------------- plumbing ----------------

    fn send(&self, req: Value, tag: &str) {
        let _ = self.jobs_tx.send(Job::Call { req, tag: tag.to_string() });
    }

    fn poll_now(&self) {
        let _ = self.jobs_tx.send(Job::Poll);
    }

    fn request_settings(&self) {
        self.send(request_json("settings_get", &[]), "config");
    }

    /// Write a setting: optimistic local update so widgets track immediately,
    /// then `settings_set` to the daemon (the only writer of the config).
    fn set(&mut self, path: &str, value: Value) {
        client::set_path(&mut self.config, path, value.clone());
        self.send(request_json("settings_set", &[("path", json!(path)), ("value", value)]), "set");
    }

    fn refresh_history(&self, more: bool) {
        let offset = if more { self.history.len() } else { self.history_offset };
        let tag = if more { "history_more" } else { "history" };
        self.send(
            request_json(
                "history_list",
                &[("offset", json!(offset)), ("limit", json!(50)), ("query", json!(self.history_query))],
            ),
            tag,
        );
    }

    fn on_tab_change(&mut self, tab: Tab) {
        self.poll_now();
        match tab {
            Tab::General | Tab::Formatting => self.request_settings(),
            Tab::Audio => self.send(request_json("devices_list", &[]), "devices"),
            Tab::Vocabulary => self.send(request_json("vocab_list", &[]), "vocab"),
            Tab::History => {
                self.history_offset = 0;
                self.history_pending_delete = None;
                self.refresh_history(false);
            }
            Tab::Engine => self.send(request_json("models_list", &[]), "models"),
            Tab::Shortcuts => self.omarchy_shortcuts = util::omarchy_dictation_shortcuts(),
            Tab::About => {}
        }
    }

    fn drain_replies(&mut self) {
        while let Ok((tag, reply)) = self.replies_rx.try_recv() {
            let err = client::error_of(&reply);
            let ok = reply.get("ok").and_then(Value::as_bool).unwrap_or(false);
            match tag.as_str() {
                "config" => match err {
                    Some(e) => self.error = Some(format!("settings_get: {e}")),
                    None => {
                        self.config = reply.get("config").cloned().unwrap_or(Value::Null);
                        self.options = reply.get("options").cloned().unwrap_or(Value::Null);
                    }
                },
                "set" => match err {
                    Some(e) => {
                        self.error = Some(format!("settings_set: {e}"));
                        self.request_settings(); // resync after a rejected edit
                    }
                    None => {
                        if let (Some(c), Some(r)) = (self.config.as_object_mut(), reply.get("revision")) {
                            c.insert("revision".to_string(), r.clone());
                        }
                    }
                },
                "devices" => {
                    if ok {
                        self.devices = reply;
                    } else if let Some(e) = err {
                        self.error = Some(e);
                    }
                }
                "models" => {
                    if ok {
                        self.models = reply;
                    } else if let Some(e) = err {
                        self.error = Some(e);
                    }
                }
                "vocab" => {
                    if ok {
                        self.vocab = reply
                            .get("terms")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(util::TermRow::from_json).collect())
                            .unwrap_or_default();
                    } else if let Some(e) = err {
                        self.error = Some(e);
                    }
                }
                "preview" => {
                    if ok {
                        self.vocab_preview_out =
                            reply.get("output").and_then(Value::as_str).unwrap_or_default().to_string();
                    } else if let Some(e) = err {
                        self.error = Some(e);
                    }
                }
                "history" | "history_more" => {
                    if ok {
                        let items = reply.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                        if tag == "history" {
                            self.history = items;
                            self.history_offset = 0;
                        } else {
                            self.history.extend(items);
                        }
                        self.history_total =
                            reply.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
                        self.history_more = reply.get("more").and_then(Value::as_bool).unwrap_or(false);
                        self.history_seen = self.history_total;
                    } else if let Some(e) = err {
                        self.error = Some(e);
                    }
                }
                "audio_select" => {
                    if ok {
                        self.poll_now();
                        self.send(request_json("devices_list", &[]), "devices");
                    } else if let Some(e) = err {
                        self.error = Some(e);
                    }
                }
                "vocab_edit" => {
                    if let Some(e) = err {
                        self.error = Some(e);
                    }
                    self.send(request_json("vocab_list", &[]), "vocab");
                }
                "history_edit" => {
                    self.history_pending_delete = None;
                    self.history_clear_field.clear();
                    if let Some(e) = err {
                        self.error = Some(e);
                    } else {
                        self.history_offset = 0;
                        self.refresh_history(false);
                    }
                }
                "models_download" => {
                    if let Some(e) = err {
                        self.error = Some(e);
                    } else {
                        self.send(request_json("models_list", &[]), "models");
                    }
                }
                _ => {}
            }
        }
    }

    /// ~1.5 s periodic checks: config revision drift, list freshness per tab.
    fn maybe_refresh(&mut self, status: &Value, connected: bool) {
        if self.last_check.elapsed() < Duration::from_millis(1500) {
            return;
        }
        self.last_check = Instant::now();
        if !connected {
            return;
        }
        if self.config.is_null() {
            self.request_settings();
        } else if let (Some(sr), Some(cr)) = (
            status.pointer("/config/revision").and_then(Value::as_u64),
            self.config.get("revision").and_then(Value::as_u64),
        ) {
            if sr != cr {
                self.request_settings();
            }
        }
        match self.tab {
            Tab::History => {
                let n = status.pointer("/history/count").and_then(Value::as_u64).unwrap_or(0) as usize;
                if n != self.history_seen {
                    self.history_seen = n;
                    if !self.history.is_empty() {
                        self.history_offset = 0;
                        self.refresh_history(false);
                    }
                }
            }
            Tab::Engine => {
                let dl = status.get("downloadingModel").and_then(Value::as_bool).unwrap_or(false);
                if self.models.is_null() || dl != self.models_downloading {
                    self.models_downloading = dl;
                    self.send(request_json("models_list", &[]), "models");
                }
            }
            _ => {}
        }
    }

    // ---------------- widgets ----------------

    fn row(ui: &mut Ui, label: &str, control: impl FnOnce(&mut Ui)) {
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 40.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(label);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
            },
        );
    }

    fn section(ui: &mut Ui, title: &str, contents: impl FnOnce(&mut Ui)) {
        let visuals = ui.visuals();
        egui::Frame::new()
            .fill(visuals.window_fill)
            .stroke(visuals.window_stroke)
            .corner_radius(12)
            .inner_margin(egui::Margin::same(19))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(title).strong());
                contents(ui);
            });
    }

    fn combo_ui(&mut self, ui: &mut Ui, path: &str, label: &str, items: &[(String, String)]) {
        let cur = client::get_str(&self.config, path, "");
        let sel = items
            .iter()
            .find(|(v, _)| *v == cur)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| if cur.is_empty() { "—".to_string() } else { cur.clone() });
        let mut next = cur.clone();
        Self::row(ui, label, |ui| {
            egui::ComboBox::from_id_salt(path).width(180.0).selected_text(sel).show_ui(ui, |ui| {
                for (v, l) in items {
                    ui.selectable_value(&mut next, v.clone(), l);
                }
            });
        });
        if next != cur {
            self.set(path, json!(next));
        }
    }

    fn check_ui(&mut self, ui: &mut Ui, path: &str, label: &str) {
        let mut v = client::get_bool(&self.config, path, false);
        let mut changed = false;
        Self::row(ui, label, |ui| {
            let toggle = egui::Button::selectable(v, if v { "On" } else { "Off" })
                .min_size(egui::vec2(56.0, 32.0));
            if ui.add(toggle).on_hover_text(label).clicked() {
                v = !v;
                changed = true;
            }
        });
        if changed {
            self.set(path, json!(v));
        }
    }

    fn spinner_line(ui: &mut Ui, what: &str) {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            ui.label(what);
        });
    }

    // ---------------- header ----------------

    fn show_errors(&mut self, ui: &mut Ui, poll_error: Option<&str>) {
        if let Some(error) = poll_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(error) = &self.error {
            let dismissed = ui.horizontal_wrapped(|ui| {
                ui.colored_label(ui.visuals().warn_fg_color, error);
                ui.button("Dismiss").clicked()
            }).inner;
            if dismissed {
                self.error = None;
            }
        }
    }

    // ---------------- tabs ----------------

    fn tab_general(&mut self, ui: &mut Ui) {
        if self.config.is_null() {
            Self::spinner_line(ui, "Loading settings…");
            return;
        }
        let options = self.options.clone();
        Self::section(ui, "Speech and delivery", |ui| {
            self.combo_ui(ui, "general.language", "Language", &options_items(&options, "languages"));
            self.check_ui(ui, "general.autoPaste", "Insert automatically");
            self.combo_ui(ui, "inject.method", "Input method", &options_items(&options, "injectMethods"));
            self.combo_ui(ui, "general.tone", "Cleanup tone", &options_items(&options, "tones"));
        });
        Self::section(ui, "Recording feedback", |ui| {
            self.check_ui(ui, "general.showRecordingIndicator", "Show recording indicator");
            self.combo_ui(ui, "general.recordingIndicatorStyle", "Indicator style", &options_items(&options, "indicatorStyles"));
            self.check_ui(ui, "general.enableSoundEffects", "Sound effects");
            self.combo_ui(ui, "general.soundEffectTheme", "Sound theme", &options_items(&options, "soundThemes"));
            let mut volume = client::get_f64(&self.config, "general.soundEffectVolume", 0.5) as f32;
            Self::row(ui, "Sound volume", |ui| {
                if ui.add(egui::Slider::new(&mut volume, 0.0..=1.0)).changed() {
                    self.set("general.soundEffectVolume", json!(volume));
                }
            });
        });
        Self::section(ui, "Startup", |ui| {
            self.check_ui(ui, "general.launchAtLogin", "Launch at login");
        });
    }

    fn tab_formatting(&mut self, ui: &mut Ui) {
        if self.config.is_null() {
            Self::spinner_line(ui, "Loading settings…");
            return;
        }
        Self::section(ui, "Spaces", |ui| {
            self.check_ui(ui, "postprocess.spaceBetweenCjk", "Space between CJK and Latin text or numbers");
            self.check_ui(ui, "postprocess.spaceAroundPunct", "Add spaces around punctuation");
        });
        Self::section(ui, "Characters and punctuation", |ui| {
            self.check_ui(ui, "postprocess.fullwidthToHalfwidth", "Convert full-width characters to half-width");
            self.check_ui(ui, "postprocess.stripTrailingPunct", "Remove trailing punctuation");
        });
    }

    fn tab_audio(&mut self, ui: &mut Ui) {
        let dev = self.devices.clone();
        if dev.is_null() {
            Self::spinner_line(ui, "querying devices…");
        } else {
            let backend = dev.get("backend").and_then(Value::as_str).unwrap_or("—");
            let current = dev.get("current").and_then(Value::as_str);
            ui.label(format!("backend: {backend}"));
            ui.label(format!("current input: {}", current.unwrap_or("(none — open failed)")));
            if let Some(list) = dev.get("devices").and_then(Value::as_array) {
                if list.is_empty() {
                    ui.label("(no input devices reported)");
                }
                for d in list {
                    let name = d.get("name").and_then(Value::as_str).unwrap_or("?");
                    let is_cur = current == Some(name);
                    let is_def = d.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
                    let label =
                        if is_def { format!("{name} (system default)") } else { name.to_string() };
                    let mut select = false;
                    ui.horizontal(|ui| {
                        if ui.add(egui::RadioButton::new(is_cur, label)).clicked() && !is_cur {
                            select = true;
                        }
                    });
                    if select {
                        self.send(request_json("audio_select", &[("device", json!(name))]), "audio_select");
                    }
                }
            }
        }
        ui.add_space(8.0);
        self.check_ui(ui, "audio.keepMicrophoneReady", "Keep microphone ready (avoid clipped first syllable)");
        let options = self.options.clone();
        self.combo_ui(ui, "audio.defaultPlaybackBehavior", "Other audio while recording", &options_items(&options, "playbackBehaviors"));
        if ui.button("Refresh device list").clicked() {
            self.send(request_json("devices_list", &[]), "devices");
        }
    }

    fn tab_shortcuts(&mut self, ui: &mut Ui, status: &Value) {
        if self.config.is_null() {
            Self::spinner_line(ui, "loading settings…");
            return;
        }
        if !self.omarchy_shortcuts.is_empty() {
            Self::section(ui, "Omarchy shortcuts", |ui| {
                for &(action, chord) in &self.omarchy_shortcuts {
                    Self::row(ui, action, |ui| { ui.strong(chord); });
                }
            });
        }
        let cfg = self.config.clone();
        let (mut a, mut b, mut c) = (None, None, None);
        Self::section(ui, "Aqelio shortcuts", |ui| {
            a = text_row(ui, &mut self.sc_toggle, &cfg, "shortcuts.toggle", "Toggle recording", true);
            b = text_row(ui, &mut self.sc_hold, &cfg, "shortcuts.hold", "Aqelio hold-to-talk", true);
            c = text_row(ui, &mut self.sc_cancel, &cfg, "shortcuts.cancel", "Cancel recording", true);
        });
        if let Some(v) = a {
            self.set("shortcuts.toggle", json!(v));
        }
        if let Some(v) = b {
            self.set("shortcuts.hold", json!(v));
        }
        if let Some(v) = c {
            self.set("shortcuts.cancel", json!(v));
        }
        ui.label(
            RichText::new(
                "Chords are Hyprland key strings (e.g. CTRL+ALT+space, ALT_R, Escape). \
                 They take effect after: aqelio hyprland install && hyprctl reload",
            )
            .small()
            .weak(),
        );
        if ui.button("Save all drafts").clicked() {
            let drafts: Vec<(&str, String)> = [
                ("shortcuts.toggle", &self.sc_toggle),
                ("shortcuts.hold", &self.sc_hold),
                ("shortcuts.cancel", &self.sc_cancel),
            ]
            .into_iter()
            .filter_map(|(p, d)| d.clone().map(|v| (p, v)))
            .collect();
            for (p, v) in drafts {
                self.set(p, json!(v));
            }
        }
        let n = status.pointer("/bridge/connected").and_then(Value::as_u64).unwrap_or(0);
        if n > 0 {
            ui.label(RichText::new(format!("Hyprland bridge: connected ({n} shortcut source(s))")).color(GREEN));
        } else {
            ui.label(
                RichText::new("Aqelio shortcut bridge is disconnected")
                    .color(AMBER),
            );
        }
    }

    fn tab_vocab(&mut self, ui: &mut Ui) {
        ui.label(
            RichText::new(
                "The ASR's output (left, the recorded \"pronunciations\") is rewritten to the word (right).",
            )
            .small()
            .weak(),
        );
        if self.vocab.is_empty() {
            ui.label("(no terms yet)");
        }
        let mut actions: Vec<Action> = Vec::new();
        for row in self.vocab.iter_mut() {
            let word = row.word.clone();
            let repl = row.replacements_label();
            ui.horizontal(|ui| {
                ui.strong(&word);
                ui.label(format!("← {repl}"));
                ui.add(
                    egui::TextEdit::singleline(&mut row.pron_edit)
                        .desired_width(150.0)
                        .hint_text("spellings, comma-separated"),
                );
                if ui.button("Set").clicked() {
                    let prons: Vec<Value> =
                        util::split_prons(&row.pron_edit).into_iter().map(Value::from).collect();
                    push(
                        &mut actions,
                        "vocab_pronounce",
                        &[("word", json!(word.clone())), ("pronunciations", Value::Array(prons))],
                        "vocab_edit",
                    );
                }
                if ui.button("Delete").clicked() {
                    push(&mut actions, "vocab_remove", &[("word", json!(word.clone()))], "vocab_edit");
                }
            });
        }
        ui.add_space(6.0);
        let mut add_clicked = false;
        ui.horizontal(|ui| {
            ui.label("Add term:");
            ui.add(egui::TextEdit::singleline(&mut self.vocab_word).desired_width(140.0).hint_text("word"));
            ui.add(
                egui::TextEdit::singleline(&mut self.vocab_replacement)
                    .desired_width(140.0)
                    .hint_text("replacement (optional)"),
            );
            if ui.button("Add").clicked() {
                let w = self.vocab_word.trim().to_string();
                if !w.is_empty() {
                    let r = self.vocab_replacement.trim().to_string();
                    if r.is_empty() {
                        push(&mut actions, "vocab_add", &[("word", json!(w))], "vocab_edit");
                    } else {
                        push(&mut actions, "vocab_add", &[("word", json!(w)), ("replacement", json!(r))], "vocab_edit");
                    }
                    add_clicked = true;
                }
            }
        });
        if add_clicked {
            self.vocab_word.clear();
            self.vocab_replacement.clear();
        }

        ui.add_space(8.0);
        ui.label(RichText::new("Preview (vocabulary + postprocess on a sample):").strong());
        ui.add(
            egui::TextEdit::multiline(&mut self.vocab_preview_in)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text("type text here…"),
        );
        if ui.button("Preview").clicked() {
            let text = self.vocab_preview_in.clone();
            self.send(request_json("vocab_preview", &[("text", json!(text))]), "preview");
        }
        if !self.vocab_preview_out.is_empty() {
            ui.label(format!("→ {}", self.vocab_preview_out));
        }
        for (req, tag) in actions {
            self.send(req, &tag);
        }
    }

    fn tab_history(&mut self, ui: &mut Ui) {
        let mut actions: Vec<Action> = Vec::new();
        let mut do_search = false;
        let mut do_more = false;
        ui.horizontal(|ui| {
            let resp = ui
                .add(egui::TextEdit::singleline(&mut self.history_query).desired_width(240.0).hint_text("search text…"));
            let enter = ui.ctx().input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Search").clicked() || (resp.lost_focus() && enter) {
                do_search = true;
            }
            ui.label(format!("{} entries", self.history_total));
            if self.history_more && ui.button("Load more (50)").clicked() {
                do_more = true;
            }
        });
        if do_search {
            self.history_offset = 0;
            self.refresh_history(false);
        }
        if do_more {
            self.refresh_history(true);
        }
        let rows = self.history.clone();
        if rows.is_empty() {
            ui.label("(no history)");
        }
        let pending = &mut self.history_pending_delete;
        egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
            for e in &rows {
                let ts = e.get("ts").and_then(Value::as_u64).unwrap_or(0);
                let txt = e.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                let a = e.get("audio_seconds").and_then(Value::as_f64).unwrap_or(0.0);
                let t = e.get("transcribe_ms").and_then(Value::as_u64).unwrap_or(0);
                let d = e.get("delivery").and_then(Value::as_str).unwrap_or("—").to_string();
                let failed = e.get("failed").and_then(Value::as_bool).unwrap_or(false);
                let last_err = e.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
                ui.horizontal(|ui| {
                    ui.monospace(util::format_epoch_ms(ts));
                    ui.label(util::truncate(&txt, 80));
                    ui.label(RichText::new(format!("{a:.1}s · {t}ms · via {d}")).small().weak());
                    if failed {
                        match &last_err {
                            Some(le) => ui.label(RichText::new(format!("FAILED: {}", util::truncate(le, 40))).color(RED)),
                            None => ui.label(RichText::new("FAILED").color(RED).strong()),
                        };
                    }
                    // delete: first click arms, second confirms (inline state)
                    let armed = *pending == Some(ts);
                    if armed {
                        ui.label(RichText::new("Sure?").color(RED).small());
                        if ui.small("Yes, delete").clicked() {
                            *pending = None;
                            push(&mut actions, "history_delete", &[("ts", json!(ts)), ("confirm", json!(true))], "history_edit");
                        }
                        if ui.small("Cancel").clicked() {
                            *pending = None;
                        }
                    } else if ui.small("Delete").clicked() {
                        *pending = Some(ts);
                    }
                    if ui.small("Retry").clicked() {
                        push(&mut actions, "history_retry", &[("ts", json!(ts))], "history_edit");
                    }
                });
                ui.add(egui::Separator::default());
            }
        });
        ui.add_space(6.0);
        let mut do_clear = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Clear ALL history (type \"clear\" to enable):").color(RED));
            ui.add(egui::TextEdit::singleline(&mut self.history_clear_field).desired_width(80.0));
            let armed = self.history_clear_field == "clear";
            if ui.add_enabled(armed, egui::Button::new("Clear all")).clicked() {
                do_clear = true;
            }
        });
        if do_clear {
            push(&mut actions, "history_clear", &[("confirm", json!(true))], "history_edit");
        }
        for (req, tag) in actions {
            self.send(req, &tag);
        }
    }

    fn tab_engine(&mut self, ui: &mut Ui, status: &Value) {
        if self.config.is_null() {
            Self::spinner_line(ui, "loading settings…");
            return;
        }
        let prof = client::get_str(&self.config, "engine.profile", "default");
        let profiles: Vec<(String, String)> = client::get_path(&self.config, "engine.profiles")
            .and_then(Value::as_object)
            .map(|m| m.keys().map(|k| (k.clone(), k.clone())).collect())
            .unwrap_or_default();
        let mut new_prof = prof.clone();
        ui.horizontal(|ui| {
            ui.label("Active profile");
            egui::ComboBox::from_id_salt("engine_profile").selected_text(&prof).show_ui(ui, |ui| {
                for (v, l) in &profiles {
                    ui.selectable_value(&mut new_prof, v.clone(), l);
                }
            });
        });
        if new_prof != prof {
            self.set("engine.profile", json!(new_prof));
        }
        let base = format!("engine.profiles.{prof}");
        let cfg = self.config.clone();
        let kind = client::get_str(&cfg, &format!("{base}.engine"), "?");
        ui.label(format!("Engine: {kind}"));

        let mut model_items: Vec<(String, String)> = self
            .models
            .get("models")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|m| Some((m.get("id")?.as_str()?.to_string(), m.get("label")?.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        if model_items.is_empty() {
            // keep the current value displayable before models_list arrives
            let cur = client::get_str(&cfg, &format!("{base}.model"), "");
            if !cur.is_empty() {
                model_items.push((cur.clone(), cur));
            }
        }
        self.combo_ui(ui, &format!("{base}.model"), "Model", &model_items);

        let a = text_row(ui, &mut self.eng_model_dir, &cfg, &format!("{base}.modelDir"), "Model directory (empty = managed location)", false);
        if let Some(v) = a {
            self.set(&format!("{base}.modelDir"), json!(v));
        }
        let b = text_row(ui, &mut self.eng_lang, &cfg, &format!("{base}.language"), "Language override (empty = follow General)", false);
        if let Some(v) = b {
            self.set(&format!("{base}.language"), json!(v));
        }

        self.check_ui(ui, &format!("{base}.useItn"), "useItn (spoken → written numbers)");
        let old_n = client::get_i64(&cfg, &format!("{base}.numThreads"), 0);
        let mut n = old_n;
        ui.horizontal(|ui| {
            ui.label("Threads (0 = library default)");
            ui.add(egui::DragValue::new(&mut n).range(0..=32));
        });
        if n != old_n {
            self.set(&format!("{base}.numThreads"), json!(n));
        }
        let providers: Vec<(String, String)> =
            PROVIDERS.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
        self.combo_ui(ui, &format!("{base}.provider"), "Provider", &providers);

        ui.label(
            RichText::new(
                "Engine profiles live in config.toml — the panel edits the active profile here; \
                 new profiles must be added there. All writes go through the daemon (settings_set).",
            )
            .small()
            .weak(),
        );

        ui.add_space(8.0);
        ui.heading("Managed models");
        let downloading = status.get("downloadingModel").and_then(Value::as_bool).unwrap_or(false)
            || self.models.get("downloading").and_then(Value::as_bool).unwrap_or(false);
        if downloading {
            Self::spinner_line(ui, "download in progress…");
        } else if ui.button("Download models").clicked() {
            self.send(request_json("models_download", &[]), "models_download");
        }
        let models = self.models.clone();
        if models.is_null() {
            Self::spinner_line(ui, "loading model list…");
        } else if let Some(a) = models.get("models").and_then(Value::as_array) {
            for m in a {
                let id = m.get("id").and_then(Value::as_str).unwrap_or("?");
                let label = m.get("label").and_then(Value::as_str).unwrap_or("");
                let installed = m.get("installed").and_then(Value::as_bool).unwrap_or(false);
                let size = m.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0);
                let state = if installed {
                    format!("installed ({:.0} MB)", size as f64 / 1e6)
                } else {
                    "not installed".to_string()
                };
                let col = if installed { GREEN } else { AMBER };
                ui.horizontal(|ui| {
                    ui.label(format!("{label} [{id}]"));
                    ui.label(RichText::new(state).color(col));
                });
            }
        }
        ui.label(RichText::new("Removing models is CLI-only: aqelio models remove <id> --confirm").color(RED));

        ui.separator();
        ui.heading("ASR API");
        self.check_ui(ui, "asr_api.enabled", "Enable OpenAI-compatible transcription API");
        if let Some(bind) = text_row(ui, &mut self.api_bind, &cfg, "asr_api.bind", "Listen IP", false) {
            self.set("asr_api.bind", json!(bind));
        }
        ui.horizontal(|ui| {
            ui.label("Port");
            let mut value = self.api_port.clone().unwrap_or_else(|| client::get_i64(&cfg, "asr_api.port", 8765).to_string());
            if ui.add(egui::TextEdit::singleline(&mut value).desired_width(80.0)).changed() {
                self.api_port = Some(value.clone());
            }
            let port = value.parse::<u16>().ok().filter(|port| *port > 0);
            if ui.add_enabled(port.is_some(), egui::Button::new("Save")).clicked() {
                self.set("asr_api.port", json!(port.unwrap()));
                self.api_port = None;
            }
        });
        if let Some(error) = status["asrApi"]["error"].as_str() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if let Some(address) = status["asrApi"]["address"].as_str() {
            ui.monospace(format!("http://{address}/v1"));
        }
        ui.weak("Listening outside localhost requires AQELIO_ASR_API_KEY in the daemon environment.");
    }

    fn tab_about(&mut self, ui: &mut Ui, status: &Value) {
        ui.label(format!("aqelio-panel v{}", env!("CARGO_PKG_VERSION")));
        match status.pointer("/daemon/version").and_then(Value::as_str) {
            Some(v) => {
                let pid = status.pointer("/daemon/pid").and_then(Value::as_u64).unwrap_or(0);
                ui.label(format!("aqeliod v{v} (pid {pid})"));
            }
            None => {
                ui.label("aqeliod: offline");
            }
        }
        ui.add_space(6.0);
        ui.label(format!("config dir:     {}", paths::config_dir().display()));
        ui.label(format!("data dir:       {}", paths::data_dir().display()));
        ui.label(format!("control socket: {}", paths::control_socket().display()));
        ui.add_space(6.0);
        let design = format!("file://{}/../../DESIGN.md", env!("CARGO_MANIFEST_DIR"));
        ui.hyperlink_to("aqelio DESIGN.md", design);
        ui.label(
            RichText::new(
                "This window is a thin client of the aqeliod NDJSON control socket; \
                 settings are owned and validated by the daemon.",
            )
            .small()
            .weak(),
        );
    }
}

impl eframe::App for PanelApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_replies();
        let (status, connected, poll_error) = {
            let s = self.status.lock().unwrap();
            (s.value.clone(), s.connected, s.error.clone())
        };
        self.maybe_refresh(&status, connected);

        if self.theme_checked.elapsed() >= Duration::from_secs(2) {
            self.theme_checked = Instant::now();
            let theme = Palette::read();
            if theme != self.theme {
                theme.apply(ui.ctx());
                self.theme = theme;
            }
        }

        let sidebar = egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .inner_margin(egui::Margin::same(22));
        let mut new_tab = self.tab;
        egui::Panel::left("aqelio_tabs").exact_size(200.0).resizable(false).frame(sidebar).show(ui, |ui| {
            ui.label(RichText::new("Aqelio").size(26.0).strong());
            ui.add_space(17.0);
            for (tab, name) in TABS {
                let entry = egui::Button::selectable(new_tab == tab, name)
                    .min_size(egui::vec2(ui.available_width(), 37.0));
                if ui.add(entry).clicked() {
                    new_tab = tab;
                }
            }
        });
        if new_tab != self.tab {
            self.tab = new_tab;
            self.on_tab_change(new_tab);
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin::same(30)))
            .show(ui, |ui| {
                let name = TABS.iter().find(|(tab, _)| *tab == self.tab).unwrap().1;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).size(30.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let phase = status["phase"].as_str().unwrap_or("");
                        let label = match (connected, phase) {
                            (false, _) => "Offline",
                            (true, "recording") => "Recording",
                            (true, "transcribing") => "Recognizing speech",
                            (true, "delivering") => "Inserting text",
                            _ => "Ready",
                        };
                        ui.weak(label);
                    });
                });
                ui.separator();
                self.show_errors(ui, poll_error.as_deref().filter(|_| !connected));
                if !connected && status.is_null() {
                    ui.label("Start the Aqelio service to change settings.");
                    if ui.button("Retry connection").clicked() {
                        self.poll_now();
                    }
                    return;
                }
                egui::ScrollArea::vertical().id_salt(name).auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_max_width(860.0);
                    match self.tab {
                        Tab::General => self.tab_general(ui),
                        Tab::Formatting => self.tab_formatting(ui),
                        Tab::Audio => self.tab_audio(ui),
                        Tab::Shortcuts => self.tab_shortcuts(ui, &status),
                        Tab::Vocabulary => self.tab_vocab(ui),
                        Tab::History => self.tab_history(ui),
                        Tab::Engine => self.tab_engine(ui, &status),
                        Tab::About => self.tab_about(ui, &status),
                    }
                });
            });
    }
}
