//! Timeline presets inside the channel-specific project or cache directory.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub use haltd_protocol::{PresetSignal, TimelinePreset, TimelinePresetFile};

const PRESETS_FILE: &str = "timeline-presets.json";

fn now_iso_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // Civil-from-days (Howard Hinnant) for UTC ISO-8601.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub(crate) fn presets_path(directory: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = directory {
        return Ok(dir.join(PRESETS_FILE));
    }
    symbols::paths::cache_root()
        .map(|root| root.join(PRESETS_FILE))
        .ok_or_else(|| "no workspace or cache directory available for presets".to_owned())
}

pub(crate) fn load(directory: Option<&Path>) -> Result<TimelinePresetFile, String> {
    let path = presets_path(directory)?;
    if !path.exists() {
        return Ok(TimelinePresetFile::default());
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(TimelinePresetFile::default());
    }
    serde_json::from_str(&raw)
        .map_err(|error| format!("invalid presets file {}: {error}", path.display()))
}

pub(crate) fn store(directory: Option<&Path>, data: &TimelinePresetFile) -> Result<(), String> {
    let path = presets_path(directory)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(data).map_err(|error| error.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{json}\n"))
        .map_err(|error| format!("cannot write {}: {error}", tmp.display()))?;
    if let Err(rename_err) = std::fs::rename(&tmp, &path) {
        std::fs::write(&path, format!("{json}\n"))
            .map_err(|error| format!("cannot write {}: {error} ({rename_err})", path.display()))?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

pub(crate) fn save_preset(
    directory: Option<&Path>,
    mut preset: TimelinePreset,
    overwrite_name: Option<&str>,
) -> Result<TimelinePresetFile, String> {
    let name = preset.name.trim().to_owned();
    if name.is_empty() {
        return Err("preset name cannot be empty".to_owned());
    }
    preset.name = name.clone();
    let mut file = load(directory)?;
    let target_name = overwrite_name.unwrap_or(&name);
    if let Some(pos) = file.presets.iter().position(|p| p.name == target_name) {
        if target_name != name {
            file.presets.retain(|p| p.name != name);
        }
        if let Some(slot) = file.presets.iter_mut().find(|p| p.name == target_name) {
            *slot = preset;
        } else if pos < file.presets.len() {
            file.presets[pos] = preset;
        } else {
            file.presets.push(preset);
        }
    } else if let Some(existing) = file.presets.iter_mut().find(|p| p.name == name) {
        *existing = preset;
    } else {
        file.presets.push(preset);
    }
    file.active_preset = Some(name);
    store(directory, &file)?;
    Ok(file)
}

pub(crate) fn delete_preset(
    directory: Option<&Path>,
    name: &str,
) -> Result<TimelinePresetFile, String> {
    let mut file = load(directory)?;
    let before = file.presets.len();
    file.presets.retain(|p| p.name != name);
    if file.presets.len() == before {
        return Err(format!("no preset named {name:?}"));
    }
    if file.active_preset.as_deref() == Some(name) {
        file.active_preset = None;
    }
    store(directory, &file)?;
    Ok(file)
}

pub(crate) fn rename_preset(
    directory: Option<&Path>,
    from: &str,
    to: &str,
) -> Result<TimelinePresetFile, String> {
    let new_name = to.trim();
    if new_name.is_empty() {
        return Err("new preset name cannot be empty".to_owned());
    }
    let mut file = load(directory)?;
    if from != new_name && file.presets.iter().any(|p| p.name == new_name) {
        return Err(format!("a preset named {new_name:?} already exists"));
    }
    let preset = file
        .presets
        .iter_mut()
        .find(|p| p.name == from)
        .ok_or_else(|| format!("no preset named {from:?}"))?;
    preset.name = new_name.to_owned();
    if file.active_preset.as_deref() == Some(from) {
        file.active_preset = Some(new_name.to_owned());
    }
    store(directory, &file)?;
    Ok(file)
}

pub(crate) fn set_active(
    directory: Option<&Path>,
    name: Option<&str>,
) -> Result<TimelinePresetFile, String> {
    let mut file = load(directory)?;
    file.active_preset = name.map(str::to_owned);
    store(directory, &file)?;
    Ok(file)
}

fn target_preset_index(file: &TimelinePresetFile) -> Option<usize> {
    if let Some(active) = &file.active_preset {
        if let Some(idx) = file.presets.iter().position(|p| &p.name == active) {
            return Some(idx);
        }
    }
    (!file.presets.is_empty()).then_some(0)
}

pub(crate) fn append_signals(
    directory: Option<&Path>,
    exprs: &[String],
    mode: &str,
) -> Result<(TimelinePresetFile, String, Vec<String>, Vec<String>), String> {
    let mut file = load(directory)?;
    let now = now_iso_utc();
    let idx = match target_preset_index(&file) {
        Some(idx) => idx,
        None => {
            let name = file
                .active_preset
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default")
                .to_owned();
            file.presets.push(TimelinePreset {
                name: name.clone(),
                updated_at: now.clone(),
                ..TimelinePreset::default()
            });
            file.active_preset = Some(name);
            0
        }
    };

    let target = &mut file.presets[idx];
    let preset_name = target.name.clone();
    file.active_preset = Some(preset_name.clone());
    let mut existing: BTreeSet<String> = target
        .signals
        .iter()
        .filter(|s| s.kind == "expr")
        .map(|s| s.expr.clone())
        .collect();
    let mut added = Vec::new();
    let mut skipped = Vec::new();

    for raw in exprs {
        let expr = raw.trim();
        if expr.is_empty() {
            continue;
        }
        if !existing.insert(expr.to_owned()) {
            skipped.push(expr.to_owned());
            continue;
        }
        added.push(expr.to_owned());
        target.signals.push(PresetSignal {
            kind: "expr".to_owned(),
            expr: expr.to_owned(),
            mode: mode.to_owned(),
            group: None,
            color: None,
            hidden: false,
        });
    }
    if !added.is_empty() {
        target.updated_at = now;
        store(directory, &file)?;
    } else if !presets_path(directory)?.exists() {
        store(directory, &file)?;
    }

    Ok((file, preset_name, added, skipped))
}

pub(crate) fn remove_signal(
    directory: Option<&Path>,
    expr: &str,
) -> Result<(TimelinePresetFile, bool, Option<String>), String> {
    let mut file = load(directory)?;
    let Some(idx) = target_preset_index(&file) else {
        let active = file.active_preset.clone();
        return Ok((file, false, active));
    };
    let target = &mut file.presets[idx];
    let preset_name = target.name.clone();
    let before = target.signals.len();
    target
        .signals
        .retain(|s| !(s.kind == "expr" && s.expr == expr));
    let removed = target.signals.len() != before;
    if removed {
        target.updated_at = now_iso_utc();
        store(directory, &file)?;
    }
    Ok((file, removed, Some(preset_name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_crud_persists_in_workspace_haltd_dir() {
        let dir = std::env::temp_dir().join(format!("haltd-presets-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p1 = TimelinePreset {
            name: "Recomp".to_owned(),
            rate_hz: Some(1000),
            division: Some(0.2),
            signals: vec![PresetSignal {
                kind: "expr".to_owned(),
                expr: "g_val".to_owned(),
                mode: "hss".to_owned(),
                group: Some("Track 1".to_owned()),
                color: Some("#4dabf7".to_owned()),
                hidden: false,
            }],
            ..TimelinePreset::default()
        };
        let saved = save_preset(Some(&dir), p1, None).unwrap();
        assert_eq!(saved.presets.len(), 1);
        assert_eq!(saved.active_preset.as_deref(), Some("Recomp"));

        let renamed = rename_preset(Some(&dir), "Recomp", "CommFreq").unwrap();
        assert_eq!(renamed.presets[0].name, "CommFreq");
        assert_eq!(renamed.active_preset.as_deref(), Some("CommFreq"));

        let deleted = delete_preset(Some(&dir), "CommFreq").unwrap();
        assert!(deleted.presets.is_empty());
        assert_eq!(deleted.active_preset, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_and_remove_signals_create_default_and_deduplicate() {
        let dir =
            std::env::temp_dir().join(format!("haltd-presets-append-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (file, preset_name, added, skipped) = append_signals(
            Some(&dir),
            &["g_a".into(), "g_b".into(), "g_a".into()],
            "hss",
        )
        .unwrap();
        assert_eq!(preset_name, "default");
        assert_eq!(added, vec!["g_a", "g_b"]);
        assert_eq!(skipped, vec!["g_a"]);
        assert_eq!(file.active_preset.as_deref(), Some("default"));
        assert_eq!(file.presets[0].signals.len(), 2);
        assert!(file.presets[0].updated_at.ends_with('Z'));

        let (file2, removed, name2) = remove_signal(Some(&dir), "g_a").unwrap();
        assert!(removed);
        assert_eq!(name2.as_deref(), Some("default"));
        assert_eq!(file2.presets[0].signals.len(), 1);
        assert_eq!(file2.presets[0].signals[0].expr, "g_b");

        let (_file3, removed_missing, _) = remove_signal(Some(&dir), "nonexistent").unwrap();
        assert!(!removed_missing);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
