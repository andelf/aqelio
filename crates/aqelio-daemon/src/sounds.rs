//! Recording start/stop/error cue tones, synthesized (no bundled assets,
//! no relation to any third-party sound files).
//! Played best-effort on a private thread; never blocks a session.

use std::f32::consts::PI;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub enum Cue {
    Start,
    Stop,
    TimeLimit,
    Error,
}

fn tones(cue: &Cue, theme: &str) -> Vec<(f32, f32)> {
    match (cue, theme) {
        (Cue::Start, "classic") => vec![(523.25, 0.08), (659.25, 0.08)],
        (Cue::Stop, "classic") => vec![(659.25, 0.08), (523.25, 0.08)],
        (Cue::Start, "mechanical") => vec![(220.0, 0.05), (330.0, 0.05), (440.0, 0.06)],
        (Cue::Stop, "mechanical") => vec![(440.0, 0.05), (330.0, 0.05), (220.0, 0.06)],
        (Cue::Error, _) => vec![(196.0, 0.12), (185.0, 0.16)],
        (Cue::TimeLimit, _) => vec![(0.0, 0.04), (640.0, 0.10), (0.0, 0.06), (640.0, 0.10)],
        (Cue::Start, _) => vec![(660.0, 0.09)],
        (Cue::Stop, _) => vec![(440.0, 0.09)],
    }
}

/// Fire-and-forget cue playback honoring general.soundEffect*.
pub fn play(cue: Cue, theme: &str, volume: f32) {
    if theme == "off" || volume <= 0.0 {
        return;
    }
    let seq = tones(&cue, theme);
    let volume = volume.clamp(0.0, 1.0) * if matches!(cue, Cue::TimeLimit) { 0.65 } else { 1.0 };
    std::thread::spawn(move || {
        if let Err(e) = play_blocking(&seq, volume) {
            tracing::debug!("sound skipped: {e}");
        }
    });
}

fn play_blocking(seq: &[(f32, f32)], volume: f32) -> anyhow::Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| anyhow::anyhow!("no output device"))?;
    let config = device.default_output_config()?;
    let rate = config.sample_rate() as f32;
    let channels = usize::from(config.channels().max(1));

    // Mono frame buffer with per-tone attack/release fades.
    let mut buf: Vec<f32> = Vec::new();
    for (freq, dur) in seq {
        let n = (rate * dur) as usize;
        for i in 0..n {
            let t = i as f32 / rate;
            let attack = (t / 0.008).min(1.0);
            let release = ((n - i) as f32 / rate / 0.02).min(1.0);
            buf.push((2.0 * PI * freq * t).sin() * attack.min(release) * volume);
        }
        buf.extend(std::iter::repeat(0.0).take((rate * 0.01) as usize));
    }

    let total_frames = buf.len();
    let cur = Arc::new(AtomicUsize::new(0));
    let err = |e| eprintln!("[aqeliod] sound error: {e}");
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config.into(),
            move |data: &mut [f32], _| {
                for frame in data.chunks_mut(channels) {
                    let i = cur.fetch_add(1, Ordering::Relaxed);
                    let v = buf.get(i).copied().unwrap_or(0.0);
                    for s in frame {
                        *s = v;
                    }
                }
            },
            err,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_output_stream(
            config.into(),
            move |data: &mut [i16], _| {
                for frame in data.chunks_mut(channels) {
                    let i = cur.fetch_add(1, Ordering::Relaxed);
                    let v = buf.get(i).copied().unwrap_or(0.0);
                    let v = (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    for s in frame {
                        *s = v;
                    }
                }
            },
            err,
            None,
        )?,
        other => anyhow::bail!("unsupported output format {other:?}"),
    };
    let dur_ms = (total_frames as f32 / rate * 1000.0) as u64 + 150;
    stream.play()?;
    std::thread::sleep(std::time::Duration::from_millis(dur_ms));
    stream.pause().ok();
    Ok(())
}
