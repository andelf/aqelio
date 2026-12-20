/// Linear-interpolation resample (ported from picc `audio.rs::resample_linear`).
pub fn resample_linear(samples: &[f32], source_rate: u32, target_rate: u32) -> Vec<f32> {
    if samples.is_empty() || source_rate == target_rate || target_rate == 0 {
        return samples.to_vec();
    }

    let ratio = source_rate as f64 / target_rate as f64;
    let out_len = (samples.len() as f64 / ratio) as usize;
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
        assert_eq!(resample_linear(&s, 16000, 16000), s);
    }

    #[test]
    fn halves_length() {
        let s: Vec<f32> = (0..32).map(|i| i as f32).collect();
        let r = resample_linear(&s, 32000, 16000);
        assert_eq!(r.len(), 16);
    }

    #[test]
    fn mono_downmix() {
        let interleaved = vec![1.0, 3.0, 5.0, 7.0];
        assert_eq!(to_mono(&interleaved, 2), vec![2.0, 6.0]);
    }
}
