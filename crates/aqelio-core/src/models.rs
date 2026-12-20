//! Model storage and first-run auto-download.
//! Ported from picc `src/bin/dictation.rs` (MIT OR Apache-2.0), retargeted to
//! `~/.local/share/aqelio/models`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

pub const SENSEVOICE_MODEL_DIR: &str = "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";
pub const SENSEVOICE_HF_BASE: &str =
    "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/main";
pub const SENSEVOICE_GITHUB_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17.tar.bz2";

/// `~/.local/share/aqelio/models` (honors `XDG_DATA_HOME`, override with `AQELIO_MODEL_DIR`).
pub fn models_base_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("AQELIO_MODEL_DIR") {
        return PathBuf::from(dir);
    }
    let base = dirs::data_dir().unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").expect("HOME unset")).join(".local/share")
    });
    base.join("aqelio").join("models")
}

fn download_with_progress(url: &str, dest: &Path, label: &str) -> Result<()> {
    let resp = reqwest::blocking::Client::builder()
        .user_agent(concat!("aqelio/", env!("CARGO_PKG_VERSION")))
        .build()?
        .get(url)
        .send()
        .with_context(|| format!("request failed: {url}"))?;
    if !resp.status().is_success() {
        bail!("HTTP {} for {url}", resp.status());
    }
    let total = resp.content_length().unwrap_or(0);
    let total_mb = total as f64 / 1_048_576.0;
    let mut downloaded: u64 = 0;
    // Download to .part and rename so an interrupted run never leaves a file
    // that looks complete to `ensure_*`.
    let part = dest.with_extension("part");
    let mut file = std::fs::File::create(&part)?;
    let mut reader = resp;
    let mut buf = [0u8; 65536];
    let start = std::time::Instant::now();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        if total > 0 {
            let pct = (downloaded as f64 / total as f64 * 100.0) as u32;
            let mb = downloaded as f64 / 1_048_576.0;
            let elapsed = start.elapsed().as_secs_f64();
            let speed = if elapsed > 0.0 { mb / elapsed } else { 0.0 };
            let bar_len = 30;
            let filled = (bar_len as f64 * downloaded as f64 / total as f64) as usize;
            let bar: String = "█".repeat(filled) + &"░".repeat(bar_len - filled);
            eprintln!(
                "\r[models] {label}: {bar} {mb:.1}/{total_mb:.1} MB ({pct}%) {speed:.1} MB/s "
            );
        }
    }
    eprintln!();
    file.flush()?;
    drop(file);
    std::fs::rename(&part, dest)?;
    if total > 0 && downloaded != total {
        bail!("truncated download for {label}: {downloaded}/{total}");
    }
    Ok(())
}

fn try_download_from_hf(model_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(model_dir)?;
    for name in ["model.int8.onnx", "tokens.txt"] {
        let url = format!("{SENSEVOICE_HF_BASE}/{name}");
        let dest = model_dir.join(name);
        eprintln!("[models] downloading {name} from HuggingFace...");
        download_with_progress(&url, &dest, name)?;
    }
    Ok(())
}

fn try_download_from_github(base_dir: &Path) -> Result<()> {
    let archive = base_dir.join("sensevoice.tar.bz2");
    eprintln!("[models] downloading from GitHub releases...");
    download_with_progress(SENSEVOICE_GITHUB_URL, &archive, "tar.bz2")?;
    eprint!("[models] extracting...");
    let status = std::process::Command::new("tar")
        .args(["xjf", &archive.to_string_lossy(), "-C", &base_dir.to_string_lossy()])
        .status()?;
    if !status.success() {
        bail!("tar extraction failed");
    }
    let _ = std::fs::remove_file(&archive);
    eprintln!(" done");
    Ok(())
}

/// Return the SenseVoice model dir, downloading it on first use.
pub fn ensure_sensevoice_model() -> Result<PathBuf> {
    let base = models_base_dir();
    let model_dir = base.join(SENSEVOICE_MODEL_DIR);
    if model_dir.join("model.int8.onnx").exists() && model_dir.join("tokens.txt").exists() {
        return Ok(model_dir);
    }

    eprintln!("[models] SenseVoice model not found at {}", model_dir.display());
    eprintln!("[models] first run — downloading (~230 MB)...");
    std::fs::create_dir_all(&base)?;

    match try_download_from_hf(&model_dir) {
        Ok(()) => {
            eprintln!("[models] ready (from HuggingFace)");
            return Ok(model_dir);
        }
        Err(e) => {
            eprintln!("[models] HuggingFace download failed: {e:#}");
            eprintln!("[models] falling back to GitHub releases...");
            let _ = std::fs::remove_dir_all(&model_dir);
        }
    }

    try_download_from_github(&base).context("model download failed from both sources")?;
    eprintln!("[models] ready (from GitHub)");
    Ok(model_dir)
}
