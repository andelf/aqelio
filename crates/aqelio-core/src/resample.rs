/// Resample mono audio, low-pass filtering before reducing the sample rate.
pub fn resample(samples: &[f32], source_rate: u32, target_rate: u32) -> Vec<f32> {
    if samples.is_empty() || source_rate == target_rate || source_rate == 0 || target_rate == 0 {
        return samples.to_vec();
    }

    let ratio = source_rate as f64 / target_rate as f64;
    let out_len = (samples.len() as f64 / ratio) as usize;
    if out_len == 0 {
        return Vec::new();
    }
    if source_rate > target_rate {
        return downsample(samples, ratio, out_len);
    }
    (0..out_len)
        .map(|i| {
            let src = i as f64 * ratio;
            let idx = src as usize;
            let frac = src - idx as f64;
            let a = samples[idx];
            let b = samples.get(idx + 1).copied().unwrap_or(a);
            a + (b - a) * frac as f32
        })
        .collect()
}

fn downsample(samples: &[f32], ratio: f64, out_len: usize) -> Vec<f32> {
    use std::f64::consts::PI;

    // Precompute fractional-delay low-pass filters for the output sample phases.
    const PHASES: usize = 64;
    let radius = (16.0 * ratio).ceil().clamp(24.0, 384.0) as usize;
    let cutoff = 0.9 / ratio;
    let kernels = (0..=PHASES)
        .map(|phase| {
            let fraction = phase as f64 / PHASES as f64;
            let mut taps: Vec<f32> = (0..=2 * radius)
                .map(|tap| {
                    let distance = tap as f64 - radius as f64 - fraction;
                    let argument = PI * cutoff * distance;
                    let sinc = if argument == 0.0 { 1.0 } else { argument.sin() / argument };
                    let window = if distance.abs() < radius as f64 {
                        0.5 + 0.5 * (PI * distance / radius as f64).cos()
                    } else {
                        0.0
                    };
                    (sinc * window) as f32
                })
                .collect();
            let gain: f32 = taps.iter().sum();
            taps.iter_mut().for_each(|tap| *tap /= gain);
            taps
        })
        .collect::<Vec<_>>();

    (0..out_len)
        .map(|i| {
            let source = i as f64 * ratio;
            let center = source as usize;
            let phase = ((source - center as f64) * PHASES as f64).round() as usize;
            let taps = &kernels[phase];
            if center >= radius && center + radius < samples.len() {
                samples[center - radius..=center + radius]
                    .iter().zip(taps).map(|(sample, tap)| sample * tap).sum()
            } else {
                taps.iter().enumerate().map(|(i, tap)| {
                    let index = (center + i).saturating_sub(radius).min(samples.len() - 1);
                    samples[index] * tap
                }).sum()
            }
        })
        .collect()
}

/// Average interleaved multi-channel PCM down to mono.
pub fn to_mono(interleaved: &[f32], channels: u16) -> Vec<f32> {
    if channels <= 1 {
        return samples_clone(interleaved);
    }
    let ch = channels as usize;
    interleaved
        .chunks(ch)
        .map(|c| c.iter().sum::<f32>() / ch as f32)
        .collect()
}

fn samples_clone(s: &[f32]) -> Vec<f32> {
    s.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_when_same_rate() {
        let s = vec![1.0, 2.0, 3.0];
        assert_eq!(resample(&s, 16000, 16000), s);
    }

    #[test]
    fn halves_length() {
        let s: Vec<f32> = (0..32).map(|i| i as f32).collect();
        let r = resample(&s, 32000, 16000);
        assert_eq!(r.len(), 16);
    }

    #[test]
    fn downsampling_rejects_frequencies_above_output_nyquist() {
        let tone = |frequency: f32| (0..4800)
            .map(|i| (std::f32::consts::TAU * frequency * i as f32 / 48_000.0).sin())
            .collect::<Vec<_>>();
        let rms = |samples: &[f32]| {
            let interior = &samples[100..samples.len() - 100];
            (interior.iter().map(|s| s * s).sum::<f32>() / interior.len() as f32).sqrt()
        };
        assert!(rms(&resample(&tone(12_000.0), 48_000, 16_000)) < 0.01);
        assert!(rms(&resample(&tone(1_000.0), 48_000, 16_000)) > 0.69);
    }

    #[test]
    fn mono_downmix() {
        let interleaved = vec![1.0, 3.0, 5.0, 7.0];
        assert_eq!(to_mono(&interleaved, 2), vec![2.0, 6.0]);
    }
}
