//! ASR engines for aqelio.
//!
//! M0: SenseVoice (zh/en/ja/ko/yue) via the official k2-fsa `sherpa-onnx`
//! Rust bindings. Later milestones add llama.cpp-GGUF (whisper etc.) and
//! OpenAI-compatible HTTP backends behind a common trait — see DESIGN.md §5.2.

use std::path::Path;

use anyhow::Result;
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig};

/// Offline SenseVoice recognizer.
pub struct SenseVoice {
    inner: OfflineRecognizer,
}

impl SenseVoice {
    /// `model_dir` must contain `model.int8.onnx` + `tokens.txt`
    /// (see `aqelio_core::models::ensure_sensevoice_model`).
    pub fn new(model_dir: &Path, language: &str) -> Result<Self> {
        Self::with_options(model_dir, language, true, 0)
    }

    /// Full form: ITN switch and thread count (0 = onnxruntime default).
    pub fn with_options(
        model_dir: &Path,
        language: &str,
        use_itn: bool,
        num_threads: i32,
    ) -> Result<Self> {
        for name in ["model.int8.onnx", "tokens.txt"] {
            anyhow::ensure!(model_dir.join(name).is_file(), "missing {name} in {}", model_dir.display());
        }
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
            model: Some(
                model_dir
                    .join("model.int8.onnx")
                    .to_string_lossy()
                    .into_owned(),
            ),
            language: Some(language.to_string()),
            use_itn,
        };
        config.model_config.tokens = Some(
            model_dir
                .join("tokens.txt")
                .to_string_lossy()
                .into_owned(),
        );
        if num_threads > 0 {
            config.model_config.num_threads = num_threads;
        }
        let inner = OfflineRecognizer::create(&config).ok_or_else(|| {
            anyhow::anyhow!(
                "failed to create SenseVoice recognizer — check model files under {}",
                model_dir.display()
            )
        })?;
        Ok(Self { inner })
    }

    /// Transcribe 16 kHz mono samples. Returns cleaned text (SenseVoice tags
    /// like `<|zh|><|NEUTRAL|><|Speech|><|withitn|>` stripped).
    pub fn transcribe(&mut self, samples_16k: &[f32]) -> Result<String> {
        if samples_16k.is_empty() {
            return Ok(String::new());
        }
        let stream = self.inner.create_stream();
        stream.accept_waveform(16_000, samples_16k);
        self.inner.decode(&stream);
        let text = stream.get_result().map(|r| r.text).unwrap_or_default();
        Ok(normalize_tags(&text))
    }
}

/// Remove every `<|...|>` tag SenseVoice may prepend (language, emotion,
/// event, ITN marker). Unbalanced `<|` is left as-is.
pub fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<|") {
        out.push_str(&rest[..start]);
        match rest[start..].find("|>") {
            Some(end) => rest = &rest[start + end + 2..],
            None => {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Strip tags and collapse any whitespace gaps they left behind.
pub fn normalize_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in strip_tags(text).chars() {
        if c.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_all_tags() {
        let raw = "<|zh|><|NEUTRAL|><|Speech|><|withitn|>今天天气不错";
        assert_eq!(strip_tags(raw), "今天天气不错");
    }

    #[test]
    fn keeps_unbalanced_marker_text() {
        assert_eq!(strip_tags("hello <|oops"), "hello <|oops");
    }

    #[test]
    fn tag_gap_becomes_single_space() {
        let raw = "你好 <|en|> world";
        assert_eq!(normalize_tags(raw), "你好 world");
    }

    #[test]
    fn strips_tags_from_middle() {
        let raw = "<|yue|>你好<|HAPPY|>世界";
        assert_eq!(strip_tags(raw), "你好世界");
    }
}
