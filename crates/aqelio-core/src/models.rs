//! Model storage and first-run auto-download.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

pub const SENSEVOICE_MODEL_DIR: &str = "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";
const SENSEVOICE_HF_BASE: &str = "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/2365baeacb507f821a0c8120fcee3d484dba7a07";
const SENSEVOICE_GITHUB_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17.tar.bz2";
const GITHUB_ARCHIVE_SIZE: u64 = 1_047_870_769;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

struct ModelFile {
    name: &'static str,
    size: u64,
    sha256: &'static str,
}

// Pin both mirrors to the contents of the Hugging Face revision above.
const MODEL_FILES: [ModelFile; 2] = [
    ModelFile {
        name: "tokens.txt",
        size: 315_894,
        sha256: "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
    },
    ModelFile {
        name: "model.int8.onnx",
        size: 239_233_841,
        sha256: "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
    },
];

/// Installed models may be supplied by the user. Verify downloads before publishing them.
pub fn sensevoice_ready(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|file| dir.join(file.name).is_file())
}

/// Honors XDG_DATA_HOME and the AQELIO_MODEL_DIR override.
pub fn models_base_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("AQELIO_MODEL_DIR") {
        return PathBuf::from(dir);
    }
    crate::paths::data_dir().join("models")
}

fn download(url: &str, file: &mut File, size: u64, label: &str) -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(download_body(url, file, size, label))
}

async fn download_body(url: &str, file: &mut File, size: u64, label: &str) -> Result<()> {
    let start = Instant::now();
    let mut response = reqwest::Client::builder()
        .user_agent(concat!("aqelio/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .timeout(DOWNLOAD_TIMEOUT)
        .build()?
        .get(url)
        .send()
        .await
        .with_context(|| format!("request failed: {url}"))?
        .error_for_status()?;
    let mut downloaded = 0;
    let mut last_update = start;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("download {label}"))?
    {
        downloaded += chunk.len() as u64;
        if downloaded > size {
            bail!("download exceeded expected size for {label}");
        }
        file.write_all(&chunk)?;
        if last_update.elapsed() >= Duration::from_millis(250) {
            eprint!("\r[models] {label}: {}%", downloaded * 100 / size);
            last_update = Instant::now();
        }
    }
    eprintln!("\r[models] {label}: {downloaded}/{size} bytes");
    if downloaded != size {
        bail!("incorrect size for {label}: {downloaded}/{size}");
    }
    Ok(())
}

fn verify(dir: &Path) -> Result<()> {
    for model in MODEL_FILES {
        let mut file = File::open(dir.join(model.name))?;
        let mut digest = Sha256::new();
        if file.metadata()?.len() != model.size {
            bail!("incorrect size for {}", model.name);
        }
        let mut buffer = [0; 65536];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        let hash: String = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if hash != model.sha256 {
            bail!("integrity check failed for {}", model.name);
        }
    }
    Ok(())
}

fn download_from_hf(dir: &Path) -> Result<()> {
    for model in MODEL_FILES {
        let mut file = File::create(dir.join(model.name))?;
        download(
            &format!("{SENSEVOICE_HF_BASE}/{}", model.name),
            &mut file,
            model.size,
            model.name,
        )?;
    }
    verify(dir)
}

fn download_from_github(dir: &Path) -> Result<()> {
    use std::io::Seek;

    let mut archive = tempfile::tempfile_in(dir)?;
    download(
        SENSEVOICE_GITHUB_URL,
        &mut archive,
        GITHUB_ARCHIVE_SIZE,
        "SenseVoice archive",
    )?;
    archive.rewind()?;
    let mut tar = tar::Archive::new(bzip2::read::BzDecoder::new(archive));
    let mut found = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let Some(model) = MODEL_FILES
            .iter()
            .find(|model| path.ends_with(Path::new(SENSEVOICE_MODEL_DIR).join(model.name)))
        else {
            continue;
        };
        if !entry.header().entry_type().is_file() || entry.size() != model.size {
            bail!("invalid {} in the SenseVoice archive", model.name);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(model.name))?;
        std::io::copy(&mut entry, &mut file)?;
        found += 1;
        if found == MODEL_FILES.len() {
            break;
        }
    }
    verify(dir)
}

fn lock_models(base: &Path) -> Result<File> {
    fs::create_dir_all(base)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.join(".sensevoice.lock"))?;
    lock.lock().context("lock SenseVoice model directory")?;
    Ok(lock)
}

/// Return the managed SenseVoice model dir, downloading it on first use.
pub fn ensure_sensevoice_model() -> Result<PathBuf> {
    let base = models_base_dir();
    let _lock = lock_models(&base)?;
    let model_dir = base.join(SENSEVOICE_MODEL_DIR);
    if sensevoice_ready(&model_dir) {
        return Ok(model_dir);
    }

    let mut staging = tempfile::tempdir_in(&base)?;
    eprintln!("[models] downloading SenseVoice from Hugging Face…");
    if let Err(error) = download_from_hf(staging.path()) {
        eprintln!("[models] Hugging Face failed: {error:#}. Trying GitHub releases…");
        staging = tempfile::tempdir_in(&base)?;
        download_from_github(staging.path()).context("model download failed from both sources")?;
    }

    fs::create_dir_all(&model_dir)?;
    for model in MODEL_FILES {
        fs::rename(staging.path().join(model.name), model_dir.join(model.name))?;
    }
    eprintln!("[models] ready at {}", model_dir.display());
    Ok(model_dir)
}

pub fn remove_sensevoice_model() -> Result<PathBuf> {
    let base = models_base_dir();
    let _lock = lock_models(&base)?;
    let dir = base.join(SENSEVOICE_MODEL_DIR);
    fs::remove_dir_all(&dir).with_context(|| format!("remove model at {}", dir.display()))?;
    Ok(dir)
}
