//! Fade playback streams without changing the sink volume or microphone.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use aqelio_core::config::PlaybackBehavior;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};
use std::thread::JoinHandle;

pub struct Playback {
    tx: Sender<PlaybackBehavior>,
    stopping: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Playback {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let worker = std::thread::spawn(move || {
            let journal = aqelio_core::paths::runtime_dir().join("playback-restore.json");
            let mut managed: BTreeMap<u32, Adjustment> = match std::fs::read(&journal) {
                Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                    tracing::warn!(%error, "invalid playback recovery journal");
                    BTreeMap::new()
                }),
                Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
                Err(error) => {
                    tracing::warn!(%error, "could not read playback recovery journal");
                    return;
                }
            };
            let mut mode = PlaybackBehavior::KeepPlaying;
            let mut released = BTreeMap::new();
            let mut interval = Duration::from_millis(1);
            loop {
                let update = if mode == PlaybackBehavior::KeepPlaying && managed.is_empty() {
                    rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    rx.recv_timeout(interval)
                };
                if stop.load(Ordering::Relaxed) || matches!(update, Err(RecvTimeoutError::Disconnected)) {
                    if !managed.is_empty() {
                        if let Err(error) = reconcile(&journal, &mut managed, &mut released, PlaybackBehavior::KeepPlaying, true) {
                            tracing::warn!(%error, "could not restore playback volumes at shutdown");
                        }
                    }
                    return;
                }
                if let Ok(new_mode) = update {
                    if mode != new_mode && new_mode == PlaybackBehavior::KeepPlaying {
                        released.clear();
                    }
                    mode = new_mode;
                }
                interval = match reconcile(&journal, &mut managed, &mut released, mode, false) {
                    Ok(true) => Duration::from_millis(35),
                    Ok(false) => Duration::from_millis(250),
                    Err(error) => {
                        tracing::debug!(%error, "could not update other playback streams");
                        Duration::from_secs(1)
                    }
                };
            }
        });
        Self { tx, stopping, worker: Mutex::new(Some(worker)) }
    }

    pub fn set(&self, mode: PlaybackBehavior) {
        let _ = self.tx.send(mode);
    }

    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.set(PlaybackBehavior::KeepPlaying);
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Adjustment {
    identity: String,
    original: Vec<u32>,
    applied: Vec<u32>,
    pending: Option<Vec<u32>>,
}

struct Stream {
    id: u32,
    identity: String,
    volume: Vec<u32>,
    playing: bool,
}

fn stream(value: &Value) -> Option<Stream> {
    let props = value.get("properties")?;
    let pid = props.get("application.process.id").and_then(Value::as_str);
    if pid == Some(std::process::id().to_string().as_str()) {
        return None; // Leave Aqelio's own start/stop cue alone.
    }
    let id = value.get("index")?.as_u64()?.try_into().ok()?;
    let identity = format!(
        "{}:{}:{}",
        props["object.serial"],
        props["application.process.id"],
        props["application.process.binary"]
    );
    let volume = value
        .get("channel_map")?
        .as_str()?
        .split(',')
        .map(|channel| {
            value["volume"][channel.trim()]["value"]
                .as_u64()?
                .try_into()
                .ok()
        })
        .collect::<Option<Vec<u32>>>()?;
    Some(Stream {
        id,
        identity,
        volume,
        playing: value["corked"].as_bool() == Some(false) && value["mute"].as_bool() != Some(true),
    })
}

fn pactl(args: &[&str]) -> Result<Vec<u8>> {
    let result = Command::new("timeout")
        .args(["--kill-after=0.1s", "0.7s", "pactl"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("run pactl")?;
    if !result.status.success() {
        bail!(
            "pactl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    Ok(result.stdout)
}

fn set_volume(id: u32, volume: &[u32]) -> Result<()> {
    let id = id.to_string();
    let levels: Vec<String> = volume.iter().map(u32::to_string).collect();
    let mut args = vec!["set-sink-input-volume", &id];
    args.extend(levels.iter().map(String::as_str));
    pactl(&args)?;
    Ok(())
}

fn snapshot(path: &Path, managed: &BTreeMap<u32, Adjustment>) -> Result<()> {
    if managed.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    } else {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(managed)?)?;
        std::fs::rename(tmp, path)?;
    }
    Ok(())
}

fn fade_step(current: &[u32], original: &[u32], percent: u32) -> Vec<u32> {
    current
        .iter()
        .zip(original)
        .map(|(&current, &original)| {
            let target = (u64::from(original) * u64::from(percent) / 100) as u32;
            let step = (original / 4).max(1);
            if current > target {
                current.saturating_sub(step).max(target)
            } else {
                current.saturating_add(step).min(target)
            }
        })
        .collect()
}

fn reconcile(
    journal: &Path,
    managed: &mut BTreeMap<u32, Adjustment>,
    released: &mut BTreeMap<u32, String>,
    mode: PlaybackBehavior,
    immediate_restore: bool,
) -> Result<bool> {
    let streams: Vec<Value> =
        serde_json::from_slice(&pactl(&["--format=json", "list", "sink-inputs"])?)?;
    let streams: Vec<Stream> = streams.iter().filter_map(stream).collect();
    let previous = managed.clone();
    managed.retain(|id, entry| {
        streams
            .iter()
            .any(|s| s.id == *id && s.identity == entry.identity)
    });
    released.retain(|id, identity| {
        streams
            .iter()
            .any(|s| s.id == *id && &s.identity == identity)
    });
    let percent = match mode {
        PlaybackBehavior::KeepPlaying => 100,
        PlaybackBehavior::Duck => 65, // PulseAudio's cubic scale: about -11 dB.
        PlaybackBehavior::Mute => 0,
    };
    let mut pending = Vec::new();
    for s in streams {
        if let Some(entry) = managed.get_mut(&s.id) {
            if entry.applied != s.volume && entry.pending.as_ref() != Some(&s.volume) {
                // A mixer or the application changed it. Give up ownership for this recording.
                managed.remove(&s.id);
                if percent != 100 {
                    released.insert(s.id, s.identity);
                }
                continue;
            }
            entry.applied = s.volume.clone();
            entry.pending = None;
        } else if percent != 100 && s.playing && !released.contains_key(&s.id) {
            managed.insert(
                s.id,
                Adjustment {
                    identity: s.identity,
                    original: s.volume.clone(),
                    applied: s.volume.clone(),
                    pending: None,
                },
            );
        }
        if let Some(entry) = managed.get_mut(&s.id) {
            let next = if immediate_restore {
                entry.original.clone()
            } else {
                fade_step(&entry.applied, &entry.original, percent)
            };
            if next != entry.applied {
                pending.push(s.id);
                entry.pending = Some(next);
            } else if percent == 100 {
                managed.remove(&s.id);
            }
        }
    }
    // Journal the possible new levels before changing any stream. The next
    // daemon can then restore a write interrupted by a crash or restart.
    if *managed != previous {
        if let Err(error) = snapshot(journal, managed) {
            *managed = previous;
            return Err(error);
        }
    }
    let mut changed = false;
    for id in &pending {
        let entry = managed.get_mut(id).unwrap();
        let target = entry.pending.as_ref().unwrap();
        match set_volume(*id, target) {
            Ok(()) => {
                changed = true;
                if immediate_restore {
                    managed.remove(id);
                }
            }
            Err(error) => tracing::debug!(%error, "could not adjust playback stream"),
        }
    }
    if immediate_restore && changed {
        snapshot(journal, managed)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::fade_step;

    #[test]
    fn fade_preserves_channel_balance_and_restores_exact_levels() {
        let original = [65536, 42000];
        let quieter = fade_step(&fade_step(&original, &original, 65), &original, 65);
        assert_eq!(quieter, [42598, 27300]);
        let restored = fade_step(&fade_step(&quieter, &original, 100), &original, 100);
        assert_eq!(restored, original);
    }
}
