//! The daemon application core: settings, phase state machine, hotkey
//! gestures, capture/ASR/injection pipeline, history and the command
//! dispatcher for the NDJSON control protocol.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};

use aqelio_capture::Recorder;
use aqelio_core::config::{options_json, Settings};
use aqelio_core::hotkey::HotkeyPolicy;
use aqelio_inject::{deliver, PasteTarget};
use aqelio_core::paths;
use aqelio_core::postprocess::apply_dictation_transforms;
use aqelio_homophone::{embedded_common_rules, embedded_lexicon, Lexicon, ReplaceRuleSet};

use crate::asr::{AsrHandle, AsrSpec};
use crate::history::{now_ms, Entry, Store};
use crate::playback::Playback;
use crate::sounds::{self, Cue};

const MAX_RECORDING_DURATION: Duration = Duration::from_secs(60);
const RECORDING_WARNING_LEAD: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Recording,
    Transcribing,
    Delivering,
}

impl Phase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Recording => "recording",
            Phase::Transcribing => "transcribing",
            Phase::Delivering => "delivering",
        }
    }
}

#[derive(Default)]
struct Hotkeys {
    // Bridge ID and the recording generation it owns.
    hold: Option<(u64, Instant)>,
}

struct PipelineJob {
    recording: aqelio_capture::Recording,
    insert_override: Option<bool>,
    replace_ts: Option<u64>,
    target: PasteTarget,
}

struct ActiveRecording {
    started: Instant,
    // Dropping the sender wakes the timer when the recording ends early.
    _deadline: Sender<()>,
}

struct Session {
    recording: Option<ActiveRecording>,
    processing: (Phase, Instant),
    pending: VecDeque<PipelineJob>,
}

impl Session {
    fn status(&self) -> (Phase, Instant) {
        self.recording
            .as_ref()
            .map_or(self.processing, |recording| (Phase::Recording, recording.started))
    }

    fn set_processing(&mut self, phase: Phase) {
        self.processing = (phase, Instant::now());
    }
}

pub struct App {
    pub settings: Mutex<Settings>,
    pub settings_path: PathBuf,
    session: Mutex<Session>,
    pub last: Mutex<Option<Entry>>,
    pub last_error: Mutex<Option<String>>,
    pub started: Instant,
    hotkeys: Mutex<Hotkeys>,
    playback: Playback,
    /// None = no microphone could be opened; retried on use / on audio_select.
    pub recorder: Mutex<Option<Recorder>>,
    pub asr: AsrHandle,
    asr_api: crate::asr_api::ApiServer,
    pub history: Mutex<Store>,
    /// connected Hyprland lua bridges (shortcut-bridge clients)
    pub bridges: AtomicI32,
    pub model_downloading: AtomicBool,
    lexicon: Arc<Lexicon>,
    vocab_rules: Mutex<Arc<ReplaceRuleSet>>,
}

impl App {
    pub fn new(settings_path: PathBuf) -> Result<Arc<App>> {
        let settings = Settings::load_or_default(&settings_path)?;
        let audio = settings.audio.clone();
        let recorder = if audio.keep_microphone_ready {
            match Recorder::open(device_opt(&audio.input_device)) {
                Ok(r) => {
                    eprintln!("[aqeliod] capture: '{}' @ {} Hz", r.device_name(), r.sample_rate());
                    Some(r)
                }
                Err(e) => {
                    eprintln!("[aqeliod] warning: no microphone opened: {e:#}");
                    None
                }
            }
        } else {
            None
        };
        let app = Arc::new(App {
            lexicon: Arc::new(embedded_lexicon()),
            vocab_rules: Mutex::new(Arc::new(embedded_common_rules())),
            settings: Mutex::new(settings),
            settings_path,
            session: Mutex::new(Session {
                recording: None,
                processing: (Phase::Idle, Instant::now()),
                pending: VecDeque::new(),
            }),
            last: Mutex::new(None),
            last_error: Mutex::new(None),
            started: Instant::now(),
            hotkeys: Mutex::new(Hotkeys::default()),
            playback: Playback::spawn(),
            recorder: Mutex::new(recorder),
            asr: AsrHandle::spawn(),
            asr_api: crate::asr_api::ApiServer::default(),
            history: Mutex::new(Store::open(paths::history_file())),
            bridges: AtomicI32::new(0),
            model_downloading: AtomicBool::new(false),
        });
        app.rebuild_vocab_rules();
        if app.settings.lock().unwrap().history.retention_days > 0 {
            if let Ok(n) = app.history.lock().unwrap().prune(app.settings.lock().unwrap().history.retention_days) {
                if n > 0 {
                    eprintln!("[aqeliod] history: pruned {n} expired entries");
                }
            }
        }
        Ok(app)
    }

    fn phase(&self) -> Phase {
        self.session.lock().unwrap().status().0
    }

    pub fn refresh_asr_api(self: &Arc<Self>) {
        let settings = self.settings.lock().unwrap();
        self.asr_api.configure(&settings.asr_api, Arc::downgrade(self));
    }

    // ---------------- session control ----------------

    pub fn start_recording(self: &Arc<Self>, via: &str) -> Result<Value> {
        self.begin_recording(via)?;
        Ok(json!({"phase": "recording", "via": via}))
    }

    fn begin_recording(self: &Arc<Self>, via: &str) -> Result<Instant> {
        let (g, audio) = {
            let settings = self.settings.lock().unwrap();
            (settings.general.clone(), settings.audio.clone())
        };
        let mut session = self.session.lock().unwrap();
        if session.recording.is_some() {
            bail!("already recording");
        }
        {
            let mut recorder = self.recorder.lock().unwrap();
            if recorder.as_ref().is_none_or(|rec| rec.fault().is_some()) {
                recorder.take();
                *recorder = Some(Recorder::open(device_opt(&audio.input_device)).context("open microphone")?);
            }
            recorder.as_ref().unwrap().begin();
        }
        let started = Instant::now();
        let (deadline, wait) = mpsc::channel();
        session.recording = Some(ActiveRecording { started, _deadline: deadline });
        let app = Arc::downgrade(self);
        std::thread::spawn(move || {
            let remaining = MAX_RECORDING_DURATION.saturating_sub(started.elapsed());
            if matches!(wait.recv_timeout(remaining), Err(RecvTimeoutError::Timeout)) {
                if let Some(app) = app.upgrade() {
                    if let Err(error) = app.finish_recording("time limit", Some(started), false) {
                        tracing::debug!("recording limit: {error:#}");
                    }
                }
            }
        });
        *self.last_error.lock().unwrap() = None;
        self.playback.set(audio.default_playback_behavior);
        if g.enable_sound_effects {
            sounds::play(Cue::Start, &g.sound_effect_theme, g.sound_effect_volume);
        }
        tracing::info!("recording started ({via})");
        Ok(started)
    }

    pub fn stop_recording(self: &Arc<Self>, via: &str) -> Result<Value> {
        self.finish_recording(via, None, false)
    }

    fn finish_recording(self: &Arc<Self>, via: &str, owner: Option<Instant>, discard: bool) -> Result<Value> {
        let (keep_warm, general) = {
            let settings = self.settings.lock().unwrap();
            (settings.audio.keep_microphone_ready, settings.general.clone())
        };
        let mut session = self.session.lock().unwrap();
        let timed_out;
        let recording = {
            let Some(since) = session.recording.as_ref().map(|recording| recording.started) else {
                bail!("not recording (phase {})", session.status().0.as_str());
            };
            if owner.is_some_and(|started| started != since) {
                bail!("the hold no longer owns the recording");
            }
            self.playback.set(aqelio_core::config::PlaybackBehavior::KeepPlaying);
            let elapsed = since.elapsed();
            let short_hold = owner.is_some() && elapsed < Duration::from_millis(HotkeyPolicy::default().tap_ms);
            timed_out = !discard && elapsed >= MAX_RECORDING_DURATION;
            session.recording = None;
            let mut recorder = self.recorder.lock().unwrap();
            let rec = recorder.as_ref().expect("recorder present while recording");
            if discard || short_hold {
                rec.cancel();
                if !keep_warm || rec.fault().is_some() {
                    recorder.take();
                }
                tracing::info!("recording cancelled ({via})");
                return Ok(json!({"phase": session.status().0.as_str(), "cancelled": true}));
            }
            let mut recording = rec.end();
            if timed_out {
                let max_samples = recording.sample_rate as usize * MAX_RECORDING_DURATION.as_secs() as usize;
                recording.samples.truncate(max_samples);
                if general.enable_sound_effects {
                    sounds::play(Cue::TimeLimit, &general.sound_effect_theme, general.sound_effect_volume);
                }
            }
            let fault = rec.fault();
            if !keep_warm || fault.is_some() {
                recorder.take();
            }
            if let Some(error) = fault {
                *self.last_error.lock().unwrap() = Some(format!("capture stopped: {error}"));
                return Err(error).context("capture stopped before recording finished");
            }
            recording
        };
        let samples = recording.samples.len();
        let target = PasteTarget::capture();
        self.enqueue(&mut session, PipelineJob { recording, insert_override: None, replace_ts: None, target });
        drop(session);
        if !timed_out && general.enable_sound_effects {
            sounds::play(Cue::Stop, &general.sound_effect_theme, general.sound_effect_volume);
        }
        let via = if timed_out { "time limit" } else { via };
        tracing::info!("recording stopped ({via}), {samples} samples captured");
        Ok(json!({"phase": "transcribing"}))
    }

    pub fn cancel_recording(self: &Arc<Self>, via: &str) -> Result<Value> {
        self.finish_recording(via, None, true)
    }

    /// Transcribe a file (no capture); when `insert`, deliver after.
    pub fn transcribe_file(self: &Arc<Self>, path: PathBuf, insert: bool) -> Result<Value> {
        let target = if insert { PasteTarget::capture() } else { PasteTarget::default() };
        let rec = aqelio_core::wav::load_wav(&path)
            .map(|(samples, rate)| aqelio_capture::Recording { samples, sample_rate: rate })?;
        self.enqueue_file(PipelineJob { recording: rec, insert_override: Some(insert), replace_ts: None, target })?;
        Ok(json!({"phase": "transcribing", "file": path.display().to_string()}))
    }

    fn enqueue_file(self: &Arc<Self>, job: PipelineJob) -> Result<()> {
        let mut session = self.session.lock().unwrap();
        let (phase, _) = session.status();
        if phase != Phase::Idle {
            bail!("busy ({})", phase.as_str());
        }
        *self.last_error.lock().unwrap() = None;
        self.enqueue(&mut session, job);
        Ok(())
    }

    fn enqueue(self: &Arc<Self>, session: &mut Session, job: PipelineJob) {
        session.pending.push_back(job);
        if session.processing.0 == Phase::Idle {
            session.set_processing(Phase::Transcribing);
            let app = self.clone();
            std::thread::spawn(move || loop {
                let job = {
                    let mut session = app.session.lock().unwrap();
                    let Some(job) = session.pending.pop_front() else {
                        session.set_processing(Phase::Idle);
                        break;
                    };
                    session.set_processing(Phase::Transcribing);
                    job
                };
                app.run_pipeline(job);
            });
        }
    }

    /// Replace the live recorder after an audio setting changes.
    pub fn rebind_recorder(&self) -> Result<String> {
        let audio = self.settings.lock().unwrap().audio.clone();
        let session = self.session.lock().unwrap();
        let (phase, _) = session.status();
        if phase != Phase::Idle {
            bail!("cannot switch microphone while {}", phase.as_str());
        }
        let mut guard = self.recorder.lock().unwrap();
        guard.take();
        let recorder = Recorder::open(device_opt(&audio.input_device))?;
        let name = recorder.device_name().to_string();
        if audio.keep_microphone_ready {
            *guard = Some(recorder);
        }
        Ok(name)
    }

    // ---------------- hotkeys ----------------

    pub fn shortcut_event(self: &Arc<Self>, id: &str, edge: &str, source: u64) {
        let mut keys = self.hotkeys.lock().unwrap();
        let result = match (id, edge) {
            ("toggle", "down") if self.phase() == Phase::Recording => self.stop_recording("hotkey").map(|_| ()),
            ("toggle", "down") => self.begin_recording("hotkey").map(|_| ()),
            ("cancel", "down") if self.phase() == Phase::Recording => {
                keys.hold = None;
                self.cancel_recording("hotkey").map(|_| ())
            }
            ("hold", "down") if self.phase() != Phase::Recording => self.begin_recording("hold").map(|started| {
                keys.hold = Some((source, started));
            }),
            ("hold", "interrupt") if keys.hold.is_some_and(|(owner, started)| {
                owner == source && started.elapsed() < Duration::from_millis(HotkeyPolicy::default().tap_ms)
            }) => {
                let (_, started) = keys.hold.take().unwrap();
                self.finish_recording("hold", Some(started), true).map(|_| ())
            }
            ("hold", "up" | "disconnect") if keys.hold.is_some_and(|(owner, _)| owner == source) => {
                let (_, started) = keys.hold.take().unwrap();
                self.finish_recording("hold", Some(started), edge == "disconnect").map(|_| ())
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::debug!("shortcut {id} {edge}: {e:#}");
        }
    }

    // ---------------- pipeline ----------------

    /// `insert_override`: None = normal dictation (follows general.autoPaste);
    /// Some(true) = transcribe-file and insert; Some(false) = retry (no
    /// delivery; `replace_ts`, when given, removes the superseded entry first).
    fn run_pipeline(self: &Arc<Self>, job: PipelineJob) {
        let PipelineJob { recording: rec, insert_override, replace_ts, target } = job;
        let settings = self.settings.lock().unwrap().clone();
        let t0 = Instant::now();
        // (text, engine, model-label)
        let outcome: Result<(String, String, String)> = (|| {
            let profile = settings.active_profile();
            let samples = rec.to_16k();
            if samples.is_empty() {
                bail!("no audio captured");
            }
            let lang = settings.asr_language();
            if profile.engine == "http" {
                let text = crate::httpengine::transcribe(&profile, &samples, &lang)?;
                Ok((text, "http".into(), profile.model.clone()))
            } else {
                let spec = AsrSpec::from_profile(&profile, &lang)?;
                let raw = self.asr.transcribe(spec.clone(), Arc::new(samples))?;
                Ok((raw, spec.engine.clone(), spec.label))
            }
        })();

        let (text, engine_name, model_label) = match outcome {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("{e:#}");
                tracing::error!("transcription failed: {msg}");
                *self.last_error.lock().unwrap() = Some(msg.clone());
                let g = &settings.general;
                if g.enable_sound_effects {
                    sounds::play(Cue::Error, &g.sound_effect_theme, g.sound_effect_volume);
                }
                if settings.history.enabled {
                    let entry = Entry {
                        ts: now_ms(),
                        text: String::new(),
                        audio_seconds: rec.duration_secs(),
                        transcribe_ms: t0.elapsed().as_millis() as u64,
                        profile: settings.engine.profile.clone(),
                        language: settings.asr_language(),
                        engine: settings.active_profile().engine,
                        model: String::new(),
                        delivery: String::new(),
                        failed: true,
                        error: msg.clone(),
                        audio: None,
                    };
                    let _ = self.history.lock().unwrap().append(entry);
                }
                return;
            }
        };

        let transcribe_ms = t0.elapsed().as_millis() as u64;
        let text = self.postprocess(&settings, &text);
        // optional LLM cleanup (tone). On failure keep the raw text and note
        // it — never lose a dictation because a remote model was unreachable.
        let text = if settings.cleanup.enabled {
            match crate::llm::cleanup_text(&settings.cleanup, &settings.general.tone, &text) {
                Ok(cleaned) => cleaned,
                Err(e) => {
                    tracing::warn!("cleanup failed, keeping raw text: {e:#}");
                    *self.last_error.lock().unwrap() =
                        Some(format!("cleanup skipped: {e:#}"));
                    text
                }
            }
        } else {
            text
        };

        // optional: keep the recording for history retry
        let mut audio_path: Option<String> = None;
        if settings.history.save_audio && insert_override.is_none() {
            let path = paths::recordings_dir().join(format!("{}.wav", now_ms()));
            let samples = rec.to_16k();
            match aqelio_core::wav::save_wav(&path, &samples, 16_000) {
                Ok(()) => audio_path = Some(path.display().to_string()),
                Err(e) => tracing::warn!("save audio: {e:#}"),
            }
        }

        let entry = Entry {
            ts: now_ms(),
            text: text.clone(),
            audio_seconds: rec.duration_secs(),
            transcribe_ms,
            profile: settings.engine.profile.clone(),
            language: settings.asr_language(),
            engine: engine_name,
            model: model_label,
            delivery: String::new(),
            failed: false,
            error: String::new(),
            audio: audio_path,
        };
        *self.last.lock().unwrap() = Some(entry.clone());

        // `history retry` (Some(false)) only fills the history entry; no
        // delivery. A normal dictation (None) follows general.autoPaste.
        let deliver_it = !matches!(insert_override, Some(false)) && !text.trim().is_empty();

        let finalize = move |app: &Arc<App>, mut entry: Entry, delivery: String| {
            if let Some(e) = app.last.lock().unwrap().as_mut() {
                e.delivery = delivery.clone();
            }
            if app.settings.lock().unwrap().history.enabled {
                if let Some(old_ts) = replace_ts {
                    // retry: carry the kept recording over, drop the old row
                    let old_audio = app
                        .history
                        .lock()
                        .unwrap()
                        .get(old_ts)
                        .and_then(|e| e.audio.clone());
                    if entry.audio.is_none() {
                        entry.audio = old_audio;
                    }
                    let mut h = app.history.lock().unwrap();
                    h.remove_meta(old_ts);
                }
                entry.delivery = delivery;
                let _ = app.history.lock().unwrap().append(entry);
            }
        };

        if deliver_it {
            let auto_paste = match insert_override {
                Some(insert) => insert,
                None => settings.general.auto_paste,
            };
            self.session.lock().unwrap().set_processing(Phase::Delivering);
            let delivery = match deliver(&settings, &text, auto_paste, &target) {
                Ok(how) => {
                    tracing::info!("delivered via {how}");
                    how
                }
                Err(e) => {
                    let msg = format!("inject failed: {e:#}");
                    tracing::error!("{msg}");
                    *self.last_error.lock().unwrap() = Some(msg);
                    "failed".into()
                }
            };
            finalize(self, entry, delivery);
        } else {
            let delivery = if replace_ts.is_some() {
                "retry".into()
            } else if text.trim().is_empty() {
                "empty".into()
            } else if matches!(insert_override, Some(false)) {
                "none".into()
            } else {
                String::new()
            };
            finalize(self, entry, delivery);
        }
    }

    pub fn postprocess(&self, settings: &Settings, raw: &str) -> String {
        let mut text = raw.trim().to_string();
        // vocabulary: plain replacements + homophone rules
        text = {
            let rules = self.vocab_rules.lock().unwrap().clone();
            apply_vocab(&self.lexicon, &rules, &settings.vocab, &text)
        };
        apply_dictation_transforms(&text, settings.postprocess.dictation_options())
    }

    pub fn rebuild_vocab_rules(&self) {
        let terms = self.settings.lock().unwrap().vocab.terms.clone();
        let mut pairs: Vec<(String, String)> = embedded_common_rules()
            .iter()
            .map(|(p, w)| (p.to_string(), w.to_string()))
            .collect();
        // extra rules from terms: pronunciation(replacement) → word, and
        // pronunciation(word) → word (normalizes any same-sound spelling)
        for t in &terms {
            for source in std::iter::once(&t.word).chain(t.replacements.iter()) {
                if source.is_empty() {
                    continue;
                }
                let pron = aqelio_homophone::pronounce_phrase(&self.lexicon, source);
                if !pron.is_empty() && pron != **source && pron != t.word {
                    pairs.push((pron, t.word.clone()));
                }
            }
        }
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(p, w)| (p.as_str(), w.as_str())).collect();
        let custom = ReplaceRuleSet::from_pairs(&refs);
        *self.vocab_rules.lock().unwrap() = Arc::new(custom);
    }

    // ---------------- command dispatch ----------------

    pub fn handle(self: &Arc<Self>, req: &Value) -> Value {
        let result = self.dispatch(req);
        match result {
            Ok(mut fields) => {
                let obj = fields.as_object_mut().expect("handlers return objects");
                obj.insert("ok".into(), json!(true));
                Value::Object(obj.clone())
            }
            Err(e) => aqelio_core::protocol::err_reply(format!("{e:#}")),
        }
    }

    fn dispatch(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let cmd = req.get("command").and_then(Value::as_str).unwrap_or("");
        let result: Result<Value> = match cmd {
            "ping" => Ok(json!({"pong": true})),
            "status" => Ok(self.status_json()),
            "glow_state" => Ok(self.glow_state()),
            "start" => self.start_recording("cli"),
            "stop" => self.stop_recording("cli"),
            "cancel" => self.cancel_recording("cli"),
            "toggle" | "record" => {
                if self.phase() == Phase::Recording {
                    self.stop_recording("cli")
                } else {
                    self.start_recording("cli")
                }
            }
            "shortcut_event" => {
                let id = req.str_arg("id");
                let edge = req.str_arg("edge");
                if id.is_empty() || edge.is_empty() {
                    bail!("shortcut_event needs id and edge");
                }
                self.shortcut_event(&id, &edge, 0);
                Ok(json!({"seen": true}))
            }
            "submit" => {
                // Return during a hold: stop and submit (same as stop for now).
                self.stop_recording("submit")
            }
            "settings_get" => {
                let s = self.settings.lock().unwrap();
                Ok(json!({"config": s.to_json(), "options": options_json()}))
            }
            "settings_set" => self.cmd_settings_set(req),
            "audio_select" => {
                let device = req.str_arg("device");
                {
                    let mut s = self.settings.lock().unwrap();
                    s.audio.input_device = device.clone();
                    s.revision += 1;
                    s.save(&self.settings_path)?;
                }
                let name = self.rebind_recorder()?;
                Ok(json!({"device": name}))
            }
            "devices_list" => {
                let devices = aqelio_capture::list_input_devices()?;
                let current = self
                    .recorder
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|r| r.device_name().to_string());
                Ok(json!({
                    "backend": aqelio_capture::backend_name(),
                    "current": current,
                    "devices": devices.iter().map(|d| json!({"name": d.name, "isDefault": d.is_default})).collect::<Vec<_>>(),
                }))
            }
            "models_list" => Ok(self.models_json()),
            "models_download" => self.cmd_models_download(),
            "models_remove" => self.cmd_models_remove(req),
            "history_list" => {
                let offset = req.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let limit = req.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 500) as usize;
                let before = req.get("before").and_then(Value::as_u64);
                let query = req.str_arg("query");
                let store = self.history.lock().unwrap();
                let (items, total, more) = store.list(offset, limit, before, if query.is_empty() { None } else { Some(&query) });
                Ok(json!({
                    "items": items.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
                    "total": total, "offset": offset, "limit": limit, "more": more,
                    "cursor": items.last().map(|e| e.ts),
                }))
            }
            "history_delete" => {
                require_confirm(req)?;
                let ts = req.get("ts").and_then(Value::as_u64).context_json("history_delete needs ts")?;
                match self.history.lock().unwrap().remove(ts)? {
                    Some(_) => Ok(json!({"deleted": ts})),
                    None => bail!("no history entry {ts}"),
                }
            }
            "history_clear" => {
                require_confirm(req)?;
                let n = self.history.lock().unwrap().clear()?;
                Ok(json!({"cleared": n}))
            }
            "history_retry" => self.cmd_history_retry(req),
            "transcribe_file" => {
                let path = req.str_arg("path");
                if path.is_empty() {
                    bail!("transcribe_file needs path");
                }
                let insert = req.get("insert").and_then(Value::as_bool).unwrap_or(false);
                self.transcribe_file(PathBuf::from(path), insert)
            }
            "inject_test" => self.cmd_inject_test(req),
            "vocab_list" => {
                let s = self.settings.lock().unwrap();
                Ok(json!({"terms": s.vocab.terms}))
            }
            "vocab_add" => self.cmd_vocab_add(req),
            "vocab_remove" => self.cmd_vocab_remove(req),
            "vocab_pronounce" => self.cmd_vocab_pronounce(req),
            "vocab_replace" => self.cmd_vocab_replace(req),
            "vocab_preview" => {
                let text = req.str_arg("text");
                let s = self.settings.lock().unwrap().clone();
                Ok(json!({"input": text, "output": self.postprocess(&s, &text)}))
            }
            other => bail!("unknown command '{other}'"),
        };
        result
    }

    // ---------------- settings / vocab commands ----------------

    fn cmd_settings_set(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let path = req.str_arg("path");
        if path.is_empty() {
            bail!("settings_set needs path");
        }
        let value = req.get("value").cloned().unwrap_or(Value::Null);
        let (revision, restart_audio) = {
            let mut s = self.settings.lock().unwrap();
            s.set_path(&path, value)?;
            let touch_audio = matches!(path.as_str(), "audio.inputDevice" | "audio.keepMicrophoneReady");
            s.save(&self.settings_path)?;
            (s.revision, touch_audio)
        };
        self.rebuild_vocab_rules();
        let mut extra = json!({"revision": revision});
        if path.starts_with("asr_api.") {
            self.refresh_asr_api();
            extra["asrApi"] = self.asr_api.status();
        }
        if restart_audio {
            match self.rebind_recorder() {
                Ok(name) => extra["device"] = json!(name),
                Err(e) => extra["deviceError"] = json!(format!("{e:#}")),
            }
        }
        if path == "general.launchAtLogin" {
            let enable = self.settings.lock().unwrap().general.launch_at_login;
            extra["service"] = match self.apply_launch_at_login(enable) {
                Ok(msg) => json!(msg),
                Err(e) => json!(format!("service error: {e:#}")),
            };
        }
        Ok(extra)
    }

    /// general.launchAtLogin ↔ the systemd user service (writing our unit if
    /// absent, then enable/disable --now).
    fn apply_launch_at_login(&self, enable: bool) -> Result<String> {
        let unit = systemd_unit_path()?;
        if enable && !unit.is_file() {
            let exe = std::env::current_exe().context("locate aqeliod")?;
            std::fs::create_dir_all(unit.parent().unwrap()).ok();
            std::fs::write(
                &unit,
                format!(
                    "[Unit]\nDescription=aqelio dictation daemon\nAfter=graphical-session.target pipewire.service\nPartOf=graphical-session.target\n\n[Service]\nType=simple\nExecStart={}\nRestart=on-failure\nRestartSec=2\nKillMode=control-group\nTimeoutStopSec=15\nUMask=0077\n\n[Install]\nWantedBy=graphical-session.target\n",
                    exe.display()
                ),
            )?;
            run(&["systemctl", "--user", "daemon-reload"])?;
        }
        // Disabling stops THIS process (we are that service) — run it
        // detached with a short grace so the reply flushes first.
        let args: &'static [&'static str] = if enable {
            &["systemctl", "--user", "enable", "--now", "aqelio.service"]
        } else {
            &["systemctl", "--user", "disable", "--now", "aqelio.service"]
        };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            if let Err(e) = run(args) {
                eprintln!("[aqeliod] launchAtLogin: {e:#}");
            }
        });
        Ok(format!(
            "aqelio.service {} (async)",
            if enable { "enabled" } else { "disabled" }
        ))
    }

    fn cmd_vocab_add(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let word = req.str_arg("word");
        if word.trim().is_empty() {
            bail!("vocab_add needs word");
        }
        let replacement = req.str_arg("replacement");
        {
            let mut s = self.settings.lock().unwrap();
            if let Some(t) = s.vocab.terms.iter_mut().find(|t| t.word == word) {
                if !replacement.is_empty() && !t.replacements.contains(&replacement) {
                    t.replacements.push(replacement.clone());
                }
            } else {
                s.vocab.terms.push(aqelio_core::config::Term {
                    word: word.clone(),
                    replacements: if replacement.is_empty() { Vec::new() } else { vec![replacement.clone()] },
                });
            }
            s.vocab.terms.sort_by(|a, b| a.word.cmp(&b.word));
            s.revision += 1;
            s.save(&self.settings_path)?;
        }
        self.rebuild_vocab_rules();
        Ok(self.vocab_json())
    }

    fn cmd_vocab_remove(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let word = req.str_arg("word");
        {
            let mut s = self.settings.lock().unwrap();
            let before = s.vocab.terms.len();
            s.vocab.terms.retain(|t| t.word != word);
            if s.vocab.terms.len() == before {
                bail!("no term '{word}'");
            }
            s.revision += 1;
            s.save(&self.settings_path)?;
        }
        self.rebuild_vocab_rules();
        Ok(self.vocab_json())
    }

    fn cmd_vocab_pronounce(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let word = req.str_arg("word");
        let pron: Vec<String> = req
            .get("pronunciations")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if word.trim().is_empty() {
            bail!("vocab_pronounce needs word");
        }
        {
            let mut s = self.settings.lock().unwrap();
            if let Some(t) = s.vocab.terms.iter_mut().find(|t| t.word == word) {
                t.replacements = pron.clone();
            } else {
                s.vocab.terms.push(aqelio_core::config::Term { word: word.clone(), replacements: pron.clone() });
            }
            s.revision += 1;
            s.save(&self.settings_path)?;
        }
        self.rebuild_vocab_rules();
        Ok(self.vocab_json())
    }

    fn cmd_vocab_replace(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let from = req.str_arg("from");
        let to = req.str_arg("to");
        if from.is_empty() || to.is_empty() {
            bail!("vocab_replace needs from and to");
        }
        let mut req2 = Map::new();
        req2.insert("word".into(), json!(to));
        req2.insert("replacement".into(), json!(from));
        self.cmd_vocab_add(&Value::Object(req2))
    }

    fn vocab_json(&self) -> Value {
        let s = self.settings.lock().unwrap();
        json!({"terms": s.vocab.terms})
    }

    // ---------------- models ----------------

    fn models_json(&self) -> Value {
        let dir = paths::models_dir().join(aqelio_core::models::SENSEVOICE_MODEL_DIR);
        let installed = dir.join("model.int8.onnx").is_file() || dir.join("model.onnx").is_file();
        let size = std::fs::metadata(dir.join("model.int8.onnx")).map(|m| m.len()).unwrap_or(0);
        json!({
            "models": [{
                "id": "sensevoice-small-int8",
                "label": "SenseVoice-Small int8 (zh/en/ja/ko/yue)",
                "dir": dir.display().to_string(),
                "installed": installed,
                "sizeBytes": size,
            }],
            "downloading": self.model_downloading.load(Ordering::Relaxed),
        })
    }

    fn cmd_models_download(self: &Arc<Self>) -> Result<Value> {
        if self.model_downloading.swap(true, Ordering::SeqCst) {
            bail!("a download is already running");
        }
        let app = self.clone();
        std::thread::spawn(move || {
            match aqelio_core::models::ensure_sensevoice_model() {
                Ok(dir) => {
                    eprintln!("[aqeliod] model ready at {}", dir.display());
                    *app.last_error.lock().unwrap() = None;
                }
                Err(e) => {
                    let msg = format!("model download failed: {e:#}");
                    eprintln!("[aqeliod] {msg}");
                    *app.last_error.lock().unwrap() = Some(msg);
                }
            }
            app.model_downloading.store(false, Ordering::SeqCst);
        });
        Ok(json!({"started": true}))
    }

    fn cmd_models_remove(self: &Arc<Self>, req: &Value) -> Result<Value> {
        require_confirm(req)?;
        let dir = paths::models_dir().join(aqelio_core::models::SENSEVOICE_MODEL_DIR);
        if !dir.exists() {
            bail!("nothing to remove at {}", dir.display());
        }
        if self.phase() != Phase::Idle {
            bail!("cannot remove models while {}", self.phase().as_str());
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(json!({"removed": dir.display().to_string()}))
    }

    /// Diagnostic (CLI: `aqelio inject-test [text]`): run the real delivery
    /// path against the currently focused window with a marker string and
    /// report every decision it made. Wayland pasting is fire-and-forget —
    /// this proves the path (focus detection, chord pick, keyboard wiring);
    /// the marker appearing on screen is the human-confirmed delivery proof.
    fn cmd_inject_test(&self, req: &Value) -> Result<Value> {
        let text = match req.get("text").and_then(Value::as_str) {
            Some(t) if !t.trim().is_empty() => t.to_string(),
            _ => format!(
                "【aqelio 注入自检 {}】",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            ),
        };
        let settings = self.settings.lock().unwrap().clone();
        let target = PasteTarget::capture();
        let class = target.class();
        let chord = target.chord(&settings.inject);
        let vk = aqelio_inject::virtual_keyboard_available();
        let t0 = Instant::now();
        let outcome = deliver(&settings, &text, true, &target);
        let ms = t0.elapsed().as_millis() as u64;
        match outcome {
            Ok(via) => {
                tracing::info!("inject-test: ok via {via} (window={class:?}, vk={vk}, {ms}ms)");
                Ok(json!({"ok": true, "via": via, "focusedWindow": class, "chord": chord, "virtualKeyboard": vk, "ms": ms, "text": text}))
            }
            Err(e) => {
                tracing::warn!("inject-test: FAILED ({e:#}) window={class:?} vk={vk}");
                Ok(json!({"ok": false, "error": format!("{e:#}"), "focusedWindow": class, "chord": chord, "virtualKeyboard": vk, "ms": ms}))
            }
        }
    }

    fn cmd_history_retry(self: &Arc<Self>, req: &Value) -> Result<Value> {
        let ts = req.get("ts").and_then(Value::as_u64).context_json("history_retry needs ts")?;
        let entry = self
            .history
            .lock()
            .unwrap()
            .get(ts)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no history entry {ts}"))?;
        let audio = entry
            .audio
            .clone()
            .filter(|p| std::path::Path::new(p).is_file())
            .ok_or_else(|| anyhow::anyhow!("entry {ts} has no kept audio (turn on history.saveAudio to allow retries)"))?;
        let (samples, sample_rate) = aqelio_core::wav::load_wav(std::path::Path::new(&audio))?;
        self.enqueue_file(PipelineJob {
            recording: aqelio_capture::Recording { samples, sample_rate },
            insert_override: Some(false),
            replace_ts: Some(ts),
            target: PasteTarget::default(),
        })?;
        Ok(json!({"retrying": ts}))
    }

    // ---------------- status shapes ----------------

    pub fn status_json(&self) -> Value {
        let (phase, since) = self.session.lock().unwrap().status();
        let settings = self.settings.lock().unwrap();
        let rec = self.recorder.lock().unwrap();
        let last = self.last.lock().unwrap().clone();
        let error = self.last_error.lock().unwrap().clone();
        let history_count = self.history.lock().unwrap().len();
        json!({
            "ready": true,
            "phase": phase.as_str(),
            "seconds": if phase == Phase::Idle { 0f64 } else { since.elapsed().as_secs_f64() },
            "rms": rec.as_ref().map(|r| r.rms()).unwrap_or(0.0),
            "recording": phase == Phase::Recording,
            "device": rec.as_ref().map(|r| json!({"name": r.device_name(), "rate": r.sample_rate()})).unwrap_or(Value::Null),
            "model": self.asr.current_label(),
            "last": last,
            // NB: not "error" — the protocol reserves that key for failed replies
            "lastError": error,
            "history": {"count": history_count},
            "bridge": {"connected": self.bridges.load(Ordering::Relaxed)},
            "asrApi": self.asr_api.status(),
            "downloadingModel": self.model_downloading.load(Ordering::Relaxed),
            "daemon": {
                "version": env!("CARGO_PKG_VERSION"),
                "pid": std::process::id(),
                "cli": "aqelio",
                "serviceUnit": "aqelio.service",
                "uptimeSeconds": self.started.elapsed().as_secs(),
            },
            "config": {
                "revision": settings.revision,
                "language": settings.general.language,
                "tone": settings.general.tone,
                "profile": settings.engine.profile,
                "indicatorStyle": settings.general.recording_indicator_style,
                "soundEffects": settings.general.enable_sound_effects,
                "autoPaste": settings.general.auto_paste,
            },
        })
    }

    fn glow_state(&self) -> Value {
        let (phase, since) = self.session.lock().unwrap().status();
        let elapsed = if phase == Phase::Idle { Duration::ZERO } else { since.elapsed() };
        let recording_limit_warning_age = if phase == Phase::Recording {
            elapsed.checked_sub(MAX_RECORDING_DURATION - RECORDING_WARNING_LEAD)
        } else {
            None
        };
        let settings = self.settings.lock().unwrap();
        let rms = self.recorder.lock().unwrap().as_ref().map(|r| r.rms()).unwrap_or(0.0);
        json!({
            "phase": phase.as_str(),
            "seconds": elapsed.as_secs_f64(),
            "rms": rms,
            "show": settings.general.show_recording_indicator,
            "style": settings.general.recording_indicator_style,
            "recordingLimitWarningAge": recording_limit_warning_age.map(|age| age.as_secs_f32()),
        })
    }
}

// ---------------- helpers ----------------

trait ReqExt {
    fn str_arg(&self, key: &str) -> String;
}
impl ReqExt for Value {
    fn str_arg(&self, key: &str) -> String {
        self.get(key).and_then(Value::as_str).unwrap_or("").to_string()
    }
}

trait ContextJson<T> {
    fn context_json(self, msg: &str) -> Result<T>;
}
impl<T> ContextJson<T> for Option<T> {
    fn context_json(self, msg: &str) -> Result<T> {
        self.ok_or_else(|| anyhow::anyhow!(msg.to_string()))
    }
}

fn require_confirm(req: &Value) -> Result<()> {
    if req.get("confirm").and_then(Value::as_bool) != Some(true) {
        bail!("refusing without confirm=true (destructive)");
    }
    Ok(())
}

fn device_opt(s: &str) -> Option<&str> {
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

fn systemd_unit_path() -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("neither XDG_CONFIG_HOME nor HOME is set")?;
    Ok(config.join("systemd").join("user").join("aqelio.service"))
}

fn run(args: &[&str]) -> Result<std::process::Output> {
    let (prog, rest) = args.split_first().context("empty command")?;
    let out = Command::new(prog)
        .args(rest)
        .output()
        .with_context(|| format!("spawn {prog}"))?;
    if !out.status.success() {
        bail!(
            "{prog} {:?} failed: {}",
            rest,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out)
}



fn apply_vocab(lexicon: &Lexicon, rules: &ReplaceRuleSet, vocab: &aqelio_core::config::Vocab, text: &str) -> String {
    let mut out = text.to_string();
    // 1. literal replacement of known misrecognitions
    for t in &vocab.terms {
        for r in &t.replacements {
            if !r.is_empty() && r != &t.word && out.contains(r.as_str()) {
                out = out.replace(r.as_str(), &t.word);
            }
        }
    }
    // 2. pinyin homophone rules (Chinese readings)
    out = aqelio_homophone::replace_text(lexicon, rules, &Default::default(), &out);
    out
}
