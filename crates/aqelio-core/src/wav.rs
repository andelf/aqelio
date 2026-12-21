//! Minimal wav I/O shared by the CLI and the daemon.

use std::io::BufWriter;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{bail, Context, Result};

/// Read a wav file into f32 mono samples at its native rate.
pub fn load_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("open wav {}", path.display()))?;
    let spec = reader.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = 2f32.powi(spec.bits_per_sample as i32 - 1);
            match spec.bits_per_sample {
                8 | 16 | 24 | 32 => reader
                    .samples::<i32>()
                    .map(|s| Ok(s.context("read int sample")? as f32 / scale))
                    .collect::<Result<Vec<_>>>()?,
                b => bail!("unsupported integer wav with {b} bits"),
            }
        }
        hound::SampleFormat::Float => match spec.bits_per_sample {
            32 => reader
                .samples::<f32>()
                .map(|s| s.context("read f32 sample"))
                .collect::<Result<Vec<_>>>()?,
            b => bail!("only 32-bit float wav supported (got {b}-bit)"),
        },
    };
    let mono = crate::resample::to_mono(&raw, spec.channels);
    Ok((mono, spec.sample_rate))
}

/// Write mono f32 samples as 16-bit PCM wav.
pub fn save_wav(path: &Path, samples: &[f32], sample_rate: u32) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600)
        .open(path).with_context(|| format!("create wav {}", path.display()))?;
    let mut writer = hound::WavWriter::new(BufWriter::new(file), spec)?;
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        writer.write_sample((clamped * i16::MAX as f32) as i16)?;
    }
    writer.finalize().context("finalize wav")?;
    Ok(())
}
