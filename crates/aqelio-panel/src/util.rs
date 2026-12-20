//! Pure helpers (no GUI, no sockets): epoch formatting, chord parsing,
//! vocabulary row model. Unit-tested at the bottom.

use serde_json::Value;

/// Days since 1970-00-00 → (year, month, day). Howard Hinnant's
/// `civil_from_days` algorithm.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // day of era, [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // year of era, [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year, [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March-based month
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // day, [1, 31]
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// epoch milliseconds → `"YYYY-MM-DD HH:MM:SS"` (UTC). No chrono needed.
pub fn format_epoch_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

/// Split a Hyprland-style chord ("CTRL+ALT+space") into key tokens.
/// Empty string is valid (binding disabled); empty tokens are an error.
pub fn parse_chord(chord: &str) -> Result<Vec<String>, String> {
    if chord.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for tok in chord.split('+') {
        let tok = tok.trim();
        if tok.is_empty() {
            return Err(format!("'{chord}': empty key token"));
        }
        out.push(tok.to_string());
    }
    Ok(out)
}

/// Show Omarchy's built-in shortcuts when they are loaded and routed to Aqelio.
pub fn omarchy_dictation_shortcuts() -> Vec<(&'static str, &'static str)> {
    let Some(config) = dirs::config_dir() else { return Vec::new() };
    let selected = std::fs::read_to_string(config.join("omarchy/defaults/dictation"));
    if !selected.is_ok_and(|backend| backend.trim() == "aqelio") {
        return Vec::new();
    }
    let Ok(output) = std::process::Command::new("hyprctl").args(["-j", "binds"]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(binds) = serde_json::from_slice::<Vec<Value>>(&output.stdout) else { return Vec::new() };
    let mut shortcuts = Vec::new();
    if binds.iter().any(|binding| {
        binding["description"] == "Toggle dictation"
            && binding["modmask"] == 8
            && binding["key"].as_str().is_some_and(|key| key.eq_ignore_ascii_case("space"))
    }) {
        shortcuts.push(("Toggle recording", "Alt+Space"));
    }
    let right_alt = |description: &str, release: bool| binds.iter().any(|binding| {
        binding["description"] == description && binding["release"] == release
            && matches!(binding["key"].as_str(), Some("Alt_R" | "ISO_Level3_Shift"))
    });
    if right_alt("Start dictation (push-to-talk)", false) && right_alt("Stop dictation (push-to-talk)", true) {
        shortcuts.push(("Hold to talk", "Right Alt"));
    }
    shortcuts
}

/// One row of the vocabulary table. `pron_edit` is the live TextEdit buffer
/// for the replacement ("pronunciation") list.
#[derive(Debug, Clone)]
pub struct TermRow {
    pub word: String,
    pub replacements: Vec<String>,
    pub pron_edit: String,
}

impl TermRow {
    pub fn from_json(v: &Value) -> Option<Self> {
        let word = v.get("word")?.as_str()?.to_string();
        let replacements: Vec<String> = v
            .get("replacements")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let pron_edit = replacements.join(", ");
        Some(Self { word, replacements, pron_edit })
    }

    pub fn replacements_label(&self) -> String {
        if self.replacements.is_empty() {
            "—".to_string()
        } else {
            self.replacements.join(", ")
        }
    }
}

/// Parse the pronunciation edit field (comma/semicolon separated) into a
/// list, dropping blanks.
pub fn split_prons(edit: &str) -> Vec<String> {
    edit.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Shorten to `max` chars with an ellipsis (char-safe for CJK text).
pub fn truncate(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_epoch_zero() {
        assert_eq!(format_epoch_ms(0), "1970-01-01 00:00:00");
    }

    #[test]
    fn epoch_known_values() {
        assert_eq!(format_epoch_ms(1_700_000_000_000), "2023-11-14 22:13:20");
        assert_eq!(format_epoch_ms(2_000_000_000_000), "2033-05-18 03:33:20");
        // leap day
        assert_eq!(format_epoch_ms(951_782_400_000), "2000-02-29 00:00:00");
    }

    #[test]
    fn chord_parsing() {
        assert_eq!(parse_chord("CTRL+ALT+space").unwrap(), ["CTRL", "ALT", "space"]);
        assert_eq!(parse_chord("").unwrap(), Vec::<String>::new());
        assert!(parse_chord("ctrl+").is_err());
        assert!(parse_chord("a++b").is_err());
    }

    #[test]
    fn term_row_model() {
        let v = serde_json::json!({"word": "K8s", "replacements": ["k8s", "key eight ess"]});
        let r = TermRow::from_json(&v).unwrap();
        assert_eq!(r.word, "K8s");
        assert_eq!(r.replacements_label(), "k8s, key eight ess");
        assert_eq!(r.pron_edit, "k8s, key eight ess");

        let v2 = serde_json::json!({"word": "solo"});
        let r2 = TermRow::from_json(&v2).unwrap();
        assert!(r2.replacements.is_empty());
        assert_eq!(r2.replacements_label(), "—");
    }

    #[test]
    fn prons_and_truncate() {
        assert_eq!(split_prons(" a, b ,, c ; d "), ["a", "b", "c", "d"]);
        assert_eq!(truncate("hello 世界", 5), "hello…");
        assert_eq!(truncate("abc", 10), "abc");
    }
}
