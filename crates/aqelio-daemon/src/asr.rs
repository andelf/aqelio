//! Dedicated ASR worker thread: owns the (non-Send) recognizer, caches the
//! loaded model keyed by profile spec, reloads on change.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

use anyhow::{bail, Context, Result};

use aqelio_asr::SenseVoice;
use aqelio_core::config::EngineProfile;

/// What the worker needs to build a recognizer from a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrSpec {
    pub engine: String,
    pub model_dir: PathBuf,
    pub language: String,
    pub use_itn: bool,
    pub num_threads: i32,
    pub label: String,
}

impl AsrSpec {
    /// Resolve a config EngineProfile into a runnable spec (model dir etc.).
    pub fn from_profile(profile: &EngineProfile, language: &str) -> Result<Self> {
        if profile.engine != "sherpa" {
            bail!("engine '{}' is not available yet (only 'sherpa')", profile.engine);
        }
        if profile.model != "sensevoice-small-int8" {
            bail!(
                "model '{}' is not supported yet; available: sensevoice-small-int8 (or point modelDir at any sherpa SenseVoice dir)",
                profile.model
            );
        }
        let model_dir = if profile.model_dir.is_empty() {
            aqelio_core::models::models_base_dir()
                .join(aqelio_core::models::SENSEVOICE_MODEL_DIR)
        } else {
            PathBuf::from(&profile.model_dir)
        };
        let language = if profile.language.is_empty() { language.to_string() } else { profile.language.clone() };
        Ok(Self {
            engine: profile.engine.clone(),
            model_dir,
            language,
            use_itn: profile.use_itn,
            num_threads: profile.num_threads,
            label: profile_model_label(&profile.model),
        })
    }

    fn ensure_model(&self) -> Result<()> {
        if self.model_dir.join("model.int8.onnx").is_file() {
            return Ok(());
        }
        if !self.model_dir.join("model.onnx").is_file() {
            // Managed SenseVoice: download on first use (progress to journal).
            let managed = aqelio_core::models::models_base_dir()
                .join(aqelio_core::models::SENSEVOICE_MODEL_DIR);
            if self.model_dir == managed {
                eprintln!("[aqeliod] SenseVoice model missing — downloading…");
                aqelio_core::models::ensure_sensevoice_model()?;
                return Ok(());
            }
            bail!(
                "no model.onnx/model.int8.onnx under {} — run `aqelio models download` or set engine.profiles.*.modelDir",
                self.model_dir.display()
            );
        }
        Ok(())
    }

    fn build(&self) -> Result<SenseVoice> {
        self.ensure_model()?;
        SenseVoice::with_options(
            &self.model_dir,
            &self.language,
            self.use_itn,
            self.num_threads,
        )
        .with_context(|| format!("loading {}", self.model_dir.display()))
    }
}

fn profile_model_label(model: &str) -> String {
    match model {
        "sensevoice-small-int8" => "SenseVoice-Small int8".to_string(),
        other => other.to_string(),
    }
}

struct Job {
    spec: AsrSpec,
    samples_16k: Arc<Vec<f32>>,
    reply: Sender<Result<String>>,
}

#[derive(Clone)]
pub struct AsrHandle {
    tx: Sender<Job>,
    current: Arc<std::sync::Mutex<Option<String>>>,
}

impl AsrHandle {
    pub fn spawn() -> AsrHandle {
        let (tx, rx) = mpsc::channel::<Job>();
        let current = Arc::new(std::sync::Mutex::new(None::<String>));
        let current2 = current.clone();
        std::thread::spawn(move || {
            let mut cached: Option<(AsrSpec, SenseVoice)> = None;
            while let Ok(job) = rx.recv() {
                *current2.lock().unwrap() = Some(job.spec.label.clone());
                let need_rebuild = match &cached {
                    Some((spec, _)) => *spec != job.spec,
                    None => true,
                };
                if need_rebuild {
                    match job.spec.build() {
                        Ok(rec) => cached = Some((job.spec.clone(), rec)),
                        Err(e) => {
                            let _ = job.reply.send(Err(e));
                            continue;
                        }
                    }
                }
                let rec = cached.as_mut().expect("cached recognizer present");
                let out = rec.1.transcribe(&job.samples_16k);
                let _ = job.reply.send(out);
            }
        });
        Self { tx, current }
    }

    /// Blocking transcription (call from a worker thread, never the socket
    /// accept path).
    pub fn transcribe(&self, spec: AsrSpec, samples_16k: Arc<Vec<f32>>) -> Result<String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self
            .tx
            .send(Job { spec, samples_16k, reply: reply_tx })
            .context("ASR worker is gone")?;
        reply_rx.recv().context("ASR worker died mid-job")?
    }

    /// Label of the recognizer last used (for `status`).
    pub fn current_label(&self) -> Option<String> {
        self.current.lock().unwrap().clone()
    }
}
