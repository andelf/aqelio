//! JSONL dictation history (`~/.local/share/aqelio/history.jsonl`).

use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    /// epoch milliseconds, unique per entry
    pub ts: u64,
    pub text: String,
    #[serde(default)]
    pub audio_seconds: f32,
    #[serde(default)]
    pub transcribe_ms: u64,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub delivery: String,
    #[serde(default)]
    pub failed: bool,
    #[serde(default)]
    pub error: String,
    /// kept recording (history.saveAudio)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
}

impl Entry {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

pub struct Store {
    path: PathBuf,
    entries: Vec<Entry>,
}

impl Store {
    pub fn open(path: PathBuf) -> Self {
        let mut entries = Vec::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Entry>(line) {
                    Ok(e) => entries.push(e),
                    Err(bad) => eprintln!("[aqeliod] history: skipping bad line: {bad}"),
                }
            }
        }
        entries.sort_by(|a, b| b.ts.cmp(&a.ts));
        Self { path, entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn append(&mut self, entry: Entry) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .mode(0o600)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{}", serde_json::to_string(&entry)?)?;
        self.entries.insert(0, entry);
        Ok(())
    }

    /// Paged list: newest first; optional case-insensitive `query` and
    /// `before` cursor (epoch ms). Returns (items, total_matching, more).
    pub fn list(&self, offset: usize, limit: usize, before: Option<u64>, query: Option<&str>) -> (Vec<&Entry>, usize, bool) {
        let q = query.map(|s| s.to_lowercase());
        let matched: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| before.map_or(true, |b| e.ts < b))
            .filter(|e| q.as_ref().map_or(true, |q| e.text.to_lowercase().contains(q)))
            .collect();
        let total = matched.len();
        let page: Vec<&Entry> = matched.into_iter().skip(offset).take(limit).collect();
        let more = offset + page.len() < total;
        (page, total, more)
    }

    pub fn get(&self, ts: u64) -> Option<&Entry> {
        self.entries.iter().find(|e| e.ts == ts)
    }

    pub fn remove(&mut self, ts: u64) -> Result<Option<Entry>> {
        let Some(idx) = self.entries.iter().position(|e| e.ts == ts) else {
            return Ok(None);
        };
        let entry = self.entries.remove(idx);
        self.rewrite()?;
        if let Some(audio) = &entry.audio {
            std::fs::remove_file(audio).ok();
        }
        Ok(Some(entry))
    }

    /// Drop an entry but keep its audio file on disk (retry replaces the row
    /// and adopts the same recording).
    pub fn remove_meta(&mut self, ts: u64) {
        let before = self.entries.len();
        self.entries.retain(|e| e.ts != ts);
        if self.entries.len() != before {
            let _ = self.rewrite();
        }
    }

    pub fn clear(&mut self) -> Result<usize> {
        let n = self.entries.len();
        for e in &self.entries {
            if let Some(audio) = &e.audio {
                std::fs::remove_file(audio).ok();
            }
        }
        self.entries.clear();
        self.rewrite()?;
        Ok(n)
    }

    /// Drop entries older than `retention_days` (0 = forever). Returns count removed.
    pub fn prune(&mut self, retention_days: u32) -> Result<usize> {
        if retention_days == 0 {
            return Ok(0);
        }
        let cutoff = now_ms().saturating_sub(retention_days as u64 * 86_400_000);
        let old_audio: Vec<String> = self
            .entries
            .iter()
            .filter(|e| e.ts < cutoff)
            .filter_map(|e| e.audio.clone())
            .collect();
        let before = self.entries.len();
        self.entries.retain(|e| e.ts >= cutoff);
        let removed = before - self.entries.len();
        if removed > 0 {
            self.rewrite()?;
        }
        for audio in old_audio {
            std::fs::remove_file(audio).ok();
        }
        Ok(removed)
    }

    pub fn rewrite(&self) -> Result<()> {
        use std::io::Write;
        let dir = self.path.parent().filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        for e in self.entries.iter().rev() {
            // oldest first on disk
            writeln!(file, "{}", serde_json::to_string(e)?)?;
        }
        file.flush()?;
        file.persist(&self.path)?;
        Ok(())
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
