//! Comment-preserving editor for `.haltd/project.yaml` and `.haltd/local.yaml`.
//!
//! Used as the single canonical implementation by `project.patch` JSON-RPC,
//! `haltd project set` CLI, standalone `/info` WebUI, and VS Code extension.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use probe_api::ProbeKind;
use serde::{Deserialize, Serialize};

use crate::project::{
    ensure_haltd_gitignore, family_for_device, LocalOverride, ProjectConfig, SpeedSetting,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectPatch {
    pub device: Option<String>,
    pub family: Option<String>,
    pub elf: Option<String>,
    pub interface: Option<String>,
    pub speed: Option<SpeedSetting>,
    pub flash: Option<String>,
    pub run_to_main: Option<bool>,
    pub stop_on_entry: Option<bool>,
    pub mask_interrupts_on_step: Option<bool>,
    pub vector_catch: Option<bool>,
    pub freeze_on_halt: Option<Vec<String>>,
    pub build_command: Option<String>,
    pub svd: Option<String>,
    pub rtt_auto_decode: Option<bool>,
    pub rtt_auto_timeline: Option<bool>,
    pub overwrite_existing: Option<bool>,
}

impl ProjectPatch {
    pub fn is_empty(&self) -> bool {
        self.device.is_none()
            && self.family.is_none()
            && self.elf.is_none()
            && self.interface.is_none()
            && self.speed.is_none()
            && self.flash.is_none()
            && self.run_to_main.is_none()
            && self.stop_on_entry.is_none()
            && self.mask_interrupts_on_step.is_none()
            && self.vector_catch.is_none()
            && self.freeze_on_halt.is_none()
            && self.build_command.is_none()
            && self.svd.is_none()
            && self.rtt_auto_decode.is_none()
            && self.rtt_auto_timeline.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalPatch {
    pub probe_kind: Option<String>,
    pub probe_selector: Option<String>,
    pub serial: Option<String>,
    pub dll: Option<String>,
    pub elf: Option<String>,
    pub speed: Option<SpeedSetting>,
    pub flash: Option<String>,
    pub run_to_main: Option<bool>,
    pub svd: Option<String>,
    pub overwrite_existing: Option<bool>,
}

impl LocalPatch {
    pub fn is_empty(&self) -> bool {
        self.probe_kind.is_none()
            && self.probe_selector.is_none()
            && self.serial.is_none()
            && self.dll.is_none()
            && self.elf.is_none()
            && self.speed.is_none()
            && self.flash.is_none()
            && self.run_to_main.is_none()
            && self.svd.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YamlPatchOutcome {
    pub text: String,
    pub changed: bool,
    pub updated_fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePatchResult {
    pub ok: bool,
    pub changed: bool,
    pub wrote_file: Option<String>,
    pub project_yaml: Option<String>,
    pub local_yaml: Option<String>,
    pub updated_fields: Vec<String>,
    pub previous_project_content: Option<String>,
    pub previous_local_content: Option<String>,
}

fn strip_yaml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single && (i == 0 || bytes[i - 1] != b'\\') {
            in_double = !in_double;
        } else if b == b'#'
            && !in_single
            && !in_double
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            return &line[..i];
        }
    }
    line
}

fn quote_yaml(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn format_speed(speed: &SpeedSetting) -> String {
    match speed {
        SpeedSetting::KHz(khz) => khz.to_string(),
        SpeedSetting::Mode(mode) => quote_yaml(mode),
    }
}

fn split_top_flow_entries(flow_inner: &str) -> Vec<(String, String)> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0usize;
    let bytes = flow_inner.as_bytes();
    for (i, ch) in flow_inner.char_indices() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '"' && !in_single && (i == 0 || bytes[i - 1] != b'\\') {
            in_double = !in_double;
        } else if !in_single && !in_double && (ch == '[' || ch == '{') {
            depth += 1;
        } else if !in_single && !in_double && (ch == ']' || ch == '}') {
            depth = depth.saturating_sub(1);
        } else if !in_single && !in_double && depth == 0 && ch == ',' {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_owned());
            }
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        items.push(trimmed.to_owned());
    }
    items
        .into_iter()
        .filter_map(|item| {
            let (k, v) = item.split_once(':')?;
            let k = k.trim();
            if k.is_empty() {
                None
            } else {
                Some((k.to_owned(), v.trim().to_owned()))
            }
        })
        .collect()
}

fn split_key_value(trimmed: &str) -> Option<(&str, &str)> {
    let (key, rest) = trimmed.split_once(':')?;
    let key = key.trim_end();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some((key, rest.trim()))
}

fn leading_ws(s: &str) -> &str {
    let len = s.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
    &s[..len]
}

fn find_probe_selector_alias(text: &str) -> Result<&'static str, String> {
    let mut in_probe = false;
    let mut seen_serial = false;
    let mut seen_selector = false;
    for raw in text.lines() {
        let clean = strip_yaml_comment(raw).trim_end();
        if clean.trim().is_empty() {
            continue;
        }
        let indent = leading_ws(clean).len();
        let trimmed = clean.trim();
        if indent == 0 {
            in_probe = false;
            if let Some(("probe", rest)) = split_key_value(trimmed) {
                if rest.is_empty() {
                    in_probe = true;
                } else if rest.starts_with('{') && rest.ends_with('}') {
                    for (k, _) in split_top_flow_entries(&rest[1..rest.len() - 1]) {
                        if k == "serial" {
                            seen_serial = true;
                        } else if k == "selector" {
                            seen_selector = true;
                        }
                    }
                }
            }
        } else if in_probe {
            if let Some((k, _)) = split_key_value(trimmed) {
                if k == "serial" {
                    seen_serial = true;
                } else if k == "selector" {
                    seen_selector = true;
                }
            }
        }
    }
    if seen_serial && seen_selector {
        return Err("Duplicate probe selector in .haltd/local.yaml".to_owned());
    }
    Ok(if seen_serial { "serial" } else { "selector" })
}

/// Refuse complex or unsupported `probe:` YAML shapes instead of silently dropping fields.
fn check_probe_section(text: &str) -> Result<(), String> {
    let mut seen = false;
    let mut in_probe = false;
    let fail = || Err("Cannot safely edit the probe section in .haltd/local.yaml".to_owned());
    for line in text.lines() {
        let clean = strip_yaml_comment(line).trim_end();
        if clean.is_empty() {
            continue;
        }
        if clean.as_bytes()[0].is_ascii_whitespace() {
            if in_probe {
                let Some((_, rest)) = split_key_value(clean.trim()) else {
                    return fail();
                };
                if rest.is_empty() || rest.starts_with('|') || rest.starts_with('>') {
                    return fail();
                }
            }
            continue;
        }
        in_probe = false;
        if clean.starts_with("---")
            || clean.starts_with("...")
            || clean.starts_with('{')
            || clean.starts_with("\"probe\"")
            || clean.starts_with("'probe'")
        {
            return fail();
        }
        let Some((key, rest)) = split_key_value(clean) else {
            continue;
        };
        if key != "probe" {
            continue;
        }
        if seen || !clean.starts_with("probe:") {
            return fail();
        }
        seen = true;
        in_probe = rest.is_empty();
        if !rest.is_empty() && !(rest.starts_with('{') && rest.ends_with('}')) {
            return fail();
        }
    }
    Ok(())
}

type SectionEntry = (String, String);

fn upsert_yaml_block(
    lines: Vec<String>,
    section_name: &str,
    entries: &[SectionEntry],
    overwrite: bool,
) -> (Vec<String>, Vec<String>) {
    if entries.is_empty() {
        return (lines, Vec::new());
    }
    let mut section_idx: Option<usize> = None;
    let mut section_end = lines.len();
    let mut child_indent = "  ".to_owned();
    let mut is_flow_line = false;

    for (i, line) in lines.iter().enumerate() {
        let clean = strip_yaml_comment(line);
        if clean.trim().is_empty() {
            continue;
        }
        let indent = leading_ws(clean);
        let trimmed = clean.trim();
        if indent.is_empty() {
            if section_idx.is_some() {
                section_end = i;
                break;
            }
            if let Some(after) = trimmed.strip_prefix(&format!("{section_name}:")) {
                section_idx = Some(i);
                let after_t = after.trim();
                is_flow_line = after_t.starts_with('{') && after_t.ends_with('}');
            }
        } else if section_idx.is_some() && !trimmed.starts_with('-') {
            child_indent = indent.to_owned();
        }
    }

    let mut modified = Vec::new();
    let Some(sec_idx) = section_idx else {
        let mut insert_at = 0;
        while insert_at < lines.len() {
            let t = lines[insert_at].trim();
            if t.is_empty() || t.starts_with('#') {
                insert_at += 1;
            } else {
                break;
            }
        }
        let mut block = vec![format!("{section_name}:")];
        for (k, v) in entries {
            block.push(format!("{child_indent}{k}: {v}"));
            modified.push(format!("{section_name}.{k}"));
        }
        if insert_at < lines.len() && !lines[insert_at].trim().is_empty() {
            block.push(String::new());
        }
        let mut next = Vec::with_capacity(lines.len() + block.len());
        next.extend_from_slice(&lines[..insert_at]);
        next.extend(block);
        next.extend_from_slice(&lines[insert_at..]);
        return (next, modified);
    };

    if is_flow_line {
        let line = &lines[sec_idx];
        let clean = strip_yaml_comment(line).trim_end();
        let (Some(open), Some(close)) = (clean.find('{'), clean.rfind('}')) else {
            return (lines, Vec::new());
        };
        let mut pairs = split_top_flow_entries(&clean[open + 1..close]);
        for (k, v) in entries {
            if let Some((_, existing_v)) = pairs.iter_mut().find(|(ek, _)| ek == k) {
                if overwrite {
                    *existing_v = v.clone();
                    modified.push(format!("{section_name}.{k}"));
                }
            } else {
                pairs.push((k.clone(), v.clone()));
                modified.push(format!("{section_name}.{k}"));
            }
        }
        if modified.is_empty() {
            return (lines, Vec::new());
        }
        let joined = pairs
            .into_iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = &line[clean.len()..];
        let updated_line = format!("{section_name}: {{ {joined} }}{suffix}");
        let mut next = lines;
        next[sec_idx] = updated_line;
        return (next, modified);
    }

    let mut next = lines;
    let mut child_lines: BTreeMap<String, usize> = BTreeMap::new();
    let mut last_non_empty = sec_idx;
    for (i, line) in next.iter().enumerate().take(section_end).skip(sec_idx + 1) {
        let clean = strip_yaml_comment(line);
        if clean.trim().is_empty() {
            continue;
        }
        last_non_empty = i;
        if let Some((k, _)) = split_key_value(clean.trim()) {
            child_lines.insert(k.to_owned(), i);
        }
    }

    let mut to_append: Vec<&SectionEntry> = Vec::new();
    for entry in entries {
        let (k, v) = entry;
        let Some(&idx) = child_lines.get(k) else {
            to_append.push(entry);
            continue;
        };
        let clean = strip_yaml_comment(&next[idx]).to_owned();
        let cur_val = split_key_value(clean.trim()).map_or("", |(_, val)| val);
        let is_empty = cur_val.is_empty() || cur_val == "null" || cur_val == "~";
        if !overwrite && !is_empty {
            continue;
        }
        let comment = next[idx][clean.len()..].to_owned();
        let line_indent = leading_ws(&next[idx]).to_owned();
        let key_indent_len = line_indent.len();
        let mut remove_count = 0usize;
        while idx + 1 + remove_count < section_end {
            let next_clean = strip_yaml_comment(&next[idx + 1 + remove_count]);
            if next_clean.trim().is_empty() {
                break;
            }
            let next_indent = leading_ws(next_clean).len();
            let is_seq = next_clean.trim_start().starts_with('-');
            if next_indent > key_indent_len || (next_indent == key_indent_len && is_seq) {
                remove_count += 1;
            } else {
                break;
            }
        }
        let comment_part = if comment.is_empty() {
            String::new()
        } else {
            format!(" {}", comment.trim_start())
        };
        let replacement = format!("{line_indent}{k}: {v}{comment_part}");
        if next[idx] != replacement || remove_count > 0 {
            next[idx] = replacement;
            if remove_count > 0 {
                next.drain(idx + 1..idx + 1 + remove_count);
                section_end -= remove_count;
                if last_non_empty > idx {
                    last_non_empty = last_non_empty.saturating_sub(remove_count).max(idx);
                }
                for ci in child_lines.values_mut() {
                    if *ci > idx {
                        *ci -= remove_count;
                    }
                }
            }
            modified.push(format!("{section_name}.{k}"));
        }
    }

    if !to_append.is_empty() {
        let insert_pos = last_non_empty + 1;
        let new_lines: Vec<String> = to_append
            .iter()
            .map(|(k, v)| format!("{child_indent}{k}: {v}"))
            .collect();
        for (k, _) in &to_append {
            modified.push(format!("{section_name}.{k}"));
        }
        next.splice(insert_pos..insert_pos, new_lines);
    }
    (next, modified)
}

fn upsert_top_scalar(
    mut lines: Vec<String>,
    key: &str,
    formatted_value: &str,
    overwrite: bool,
) -> (Vec<String>, bool) {
    for line in &mut lines {
        let clean = strip_yaml_comment(line).to_owned();
        if clean.trim().is_empty() || !leading_ws(&clean).is_empty() {
            continue;
        }
        let Some((k, cur)) = split_key_value(clean.trim()) else {
            continue;
        };
        if k != key {
            continue;
        }
        if !overwrite && !cur.is_empty() && cur != "null" && cur != "~" {
            return (lines, false);
        }
        let comment = &line[clean.len()..];
        let comment_part = if comment.is_empty() {
            String::new()
        } else {
            format!(" {}", comment.trim_start())
        };
        let updated = format!("{key}: {formatted_value}{comment_part}");
        if updated == *line {
            return (lines, false);
        }
        *line = updated;
        return (lines, true);
    }
    if lines.last().is_some_and(|l| !l.trim().is_empty()) {
        lines.push(String::new());
    }
    lines.push(format!("{key}: {formatted_value}"));
    (lines, true)
}

struct SectionSpec<'a> {
    name: &'a str,
    entries: Vec<SectionEntry>,
    emit_blank_before_fresh: bool,
}

fn patch_yaml_document(
    existing_text: Option<&str>,
    header: &[&str],
    sections: &[SectionSpec<'_>],
    fresh_tail: &[String],
    top_svd: Option<&str>,
    overwrite: bool,
    field_prefix: &str,
) -> YamlPatchOutcome {
    let existing = existing_text.unwrap_or("");
    if existing.trim().is_empty() {
        let mut out: Vec<String> = header.iter().map(|s| (*s).to_owned()).collect();
        let mut updated_fields = Vec::new();
        for sec in sections {
            if sec.entries.is_empty() && sec.name != "target" {
                continue;
            }
            if sec.emit_blank_before_fresh {
                out.push(String::new());
            }
            out.push(format!("{}:", sec.name));
            for (k, v) in &sec.entries {
                out.push(format!("  {k}: {v}"));
                updated_fields.push(format!("{field_prefix}{}.{k}", sec.name));
            }
        }
        if !fresh_tail.is_empty() {
            out.extend(fresh_tail.iter().cloned());
        }
        if let Some(svd) = top_svd {
            if !fresh_tail.is_empty() {
                out.push(String::new());
            }
            out.push(format!("svd: {}", quote_yaml(svd)));
            updated_fields.push(format!("{field_prefix}svd"));
        }
        return YamlPatchOutcome {
            text: format!("{}\n", out.join("\n")),
            changed: true,
            updated_fields,
        };
    }

    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let mut updated_fields = Vec::new();
    for sec in sections {
        let (next, mod_fields) = upsert_yaml_block(lines, sec.name, &sec.entries, overwrite);
        lines = next;
        updated_fields.extend(mod_fields.into_iter().map(|f| format!("{field_prefix}{f}")));
    }
    if let Some(svd) = top_svd {
        let (next, changed) = upsert_top_scalar(lines, "svd", &quote_yaml(svd), overwrite);
        lines = next;
        if changed {
            updated_fields.push(format!("{field_prefix}svd"));
        }
    }
    let next_text = format!("{}\n", lines.join("\n"));
    YamlPatchOutcome {
        changed: !updated_fields.is_empty() && next_text != existing,
        text: next_text,
        updated_fields,
    }
}

fn dedup_non_empty(items: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let t = item.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            out.push(t.to_owned());
        }
    }
    out
}

pub fn upsert_project_yaml(existing_text: Option<&str>, patch: &ProjectPatch) -> YamlPatchOutcome {
    let mut target_entries = Vec::new();
    if let Some(ref dev) = patch.device {
        target_entries.push(("device".to_owned(), quote_yaml(dev)));
    }
    let fam = patch.family.clone().or_else(|| {
        patch
            .device
            .as_deref()
            .and_then(family_for_device)
            .map(str::to_owned)
    });
    if let Some(f) = fam {
        target_entries.push(("family".to_owned(), f));
    }
    if let Some(ref elf) = patch.elf {
        target_entries.push(("elf".to_owned(), quote_yaml(elf)));
    }
    if let Some(ref iface) = patch.interface {
        target_entries.push(("interface".to_owned(), iface.clone()));
    }
    if let Some(ref speed) = patch.speed {
        target_entries.push(("speed".to_owned(), format_speed(speed)));
    }
    if let Some(ref flash) = patch.flash {
        target_entries.push(("flash".to_owned(), flash.clone()));
    }
    if let Some(v) = patch.run_to_main {
        target_entries.push(("runToMain".to_owned(), v.to_string()));
    }
    if let Some(v) = patch.stop_on_entry {
        target_entries.push(("stopOnEntry".to_owned(), v.to_string()));
    }

    let build_entries = patch
        .build_command
        .as_ref()
        .map(|cmd| vec![("command".to_owned(), quote_yaml(cmd))])
        .unwrap_or_default();

    let mut debug_entries = Vec::new();
    if let Some(v) = patch.mask_interrupts_on_step {
        debug_entries.push(("maskInterruptsOnStep".to_owned(), v.to_string()));
    }
    if let Some(v) = patch.vector_catch {
        debug_entries.push(("vectorCatch".to_owned(), v.to_string()));
    }
    if let Some(ref freeze) = patch.freeze_on_halt {
        let clean = dedup_non_empty(freeze);
        debug_entries.push(("freezeOnHalt".to_owned(), format!("[{}]", clean.join(", "))));
    }

    let mut rtt_entries = Vec::new();
    if let Some(v) = patch.rtt_auto_decode {
        rtt_entries.push(("autoDecode".to_owned(), v.to_string()));
    }
    if let Some(v) = patch.rtt_auto_timeline {
        rtt_entries.push(("autoTimeline".to_owned(), v.to_string()));
    }

    let fresh = existing_text.is_none_or(|s| s.trim().is_empty());
    let mut sections = vec![
        SectionSpec {
            name: "target",
            entries: target_entries,
            emit_blank_before_fresh: false,
        },
        SectionSpec {
            name: "build",
            entries: build_entries,
            emit_blank_before_fresh: true,
        },
    ];
    if !fresh {
        sections.push(SectionSpec {
            name: "debug",
            entries: debug_entries,
            emit_blank_before_fresh: false,
        });
        sections.push(SectionSpec {
            name: "rtt",
            entries: rtt_entries,
            emit_blank_before_fresh: false,
        });
    }

    let init_mask = patch.mask_interrupts_on_step.unwrap_or(true);
    let init_vector = patch.vector_catch.unwrap_or(true);
    let init_freeze = patch
        .freeze_on_halt
        .as_ref()
        .map(|v| format!("[{}]", dedup_non_empty(v).join(", ")))
        .unwrap_or_else(|| "[]".to_owned());
    let fresh_tail = vec![
        String::new(),
        "debug:".to_owned(),
        format!("  maskInterruptsOnStep: {init_mask}"),
        format!("  vectorCatch: {init_vector}"),
        "  flashBreakpoints: auto".to_owned(),
        format!("  freezeOnHalt: {init_freeze}"),
        String::new(),
        "sampling:".to_owned(),
        "  periodUs: 1000".to_owned(),
        "  watchRateHz: 5".to_owned(),
        String::new(),
        "rtt:".to_owned(),
        format!("  autoDecode: {}", patch.rtt_auto_decode.unwrap_or(true)),
        format!(
            "  autoTimeline: {}",
            patch.rtt_auto_timeline.unwrap_or(true)
        ),
        String::new(),
        "recording:".to_owned(),
        "  autoRolling: true".to_owned(),
        "  retentionSecs: 300".to_owned(),
        "  maxSizeMb: 512".to_owned(),
    ];

    patch_yaml_document(
        existing_text,
        &[
            "# Haltd official project configuration (team-shared)",
            "# Machine-local probe selection belongs in .haltd/local.yaml (gitignored).",
        ],
        &sections,
        &fresh_tail,
        patch.svd.as_deref(),
        patch.overwrite_existing.unwrap_or(true),
        "",
    )
}

pub fn upsert_local_yaml(
    existing_text: Option<&str>,
    patch: &LocalPatch,
) -> Result<YamlPatchOutcome, String> {
    if patch.probe_kind.is_some() {
        if let Some(text) = existing_text {
            check_probe_section(text)?;
        }
    }
    let mut probe_entries = Vec::new();
    if let Some(ref kind) = patch.probe_kind {
        let parsed: ProbeKind = kind
            .parse()
            .map_err(|_| format!("Invalid debug probe kind {kind:?}"))?;
        probe_entries.push(("kind".to_owned(), parsed.as_str().to_owned()));
    }
    if let Some(selector) = patch.probe_selector.as_deref().or(patch.serial.as_deref()) {
        if selector.chars().any(char::is_control) {
            return Err("Invalid debug probe selector (control characters disallowed)".to_owned());
        }
        let alias = find_probe_selector_alias(existing_text.unwrap_or(""))?;
        probe_entries.push((alias.to_owned(), quote_yaml(selector)));
    }
    if let Some(ref dll) = patch.dll {
        probe_entries.push(("dll".to_owned(), quote_yaml(dll)));
    }

    let mut target_entries = Vec::new();
    if let Some(ref elf) = patch.elf {
        target_entries.push(("elf".to_owned(), quote_yaml(elf)));
    }
    if let Some(ref speed) = patch.speed {
        target_entries.push(("speed".to_owned(), format_speed(speed)));
    }
    if let Some(ref flash) = patch.flash {
        target_entries.push(("flash".to_owned(), flash.clone()));
    }
    if let Some(v) = patch.run_to_main {
        target_entries.push(("runToMain".to_owned(), v.to_string()));
    }

    let mut sections = Vec::new();
    if !probe_entries.is_empty() {
        sections.push(SectionSpec {
            name: "probe",
            entries: probe_entries,
            emit_blank_before_fresh: false,
        });
    }
    if !target_entries.is_empty() {
        sections.push(SectionSpec {
            name: "target",
            entries: target_entries,
            emit_blank_before_fresh: !sections.is_empty(),
        });
    }
    if sections.is_empty() && patch.svd.is_none() {
        return Ok(YamlPatchOutcome {
            text: existing_text.unwrap_or("").to_owned(),
            changed: false,
            updated_fields: Vec::new(),
        });
    }

    Ok(patch_yaml_document(
        existing_text,
        &["# Machine-local Haltd overrides (automatically gitignored)"],
        &sections,
        &[],
        patch.svd.as_deref(),
        patch.overwrite_existing.unwrap_or(true),
        "local.",
    ))
}

fn preserve_crlf(original: Option<&str>, text: String) -> String {
    if original.is_some_and(|s| s.contains("\r\n")) {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

/// Apply shared project and/or machine-local patches to `<root>/.haltd/{project,local}.yaml`.
///
/// Automatically routes `speed`/`elf`/`flash`/`runToMain` into `local.yaml` when `local.yaml`
/// already overrides them so machine-local overrides do not silently shadow UI edits.
pub fn patch_workspace(
    root: &Path,
    project: Option<&ProjectPatch>,
    local: Option<&LocalPatch>,
) -> Result<WorkspacePatchResult, String> {
    let haltd_dir = root.join(".haltd");
    fs::create_dir_all(&haltd_dir)
        .map_err(|e| format!("cannot create {}: {e}", haltd_dir.display()))?;
    ensure_haltd_gitignore(root).map_err(|e| format!("cannot update .haltd/.gitignore: {e}"))?;

    let project_path = haltd_dir.join("project.yaml");
    let local_path = haltd_dir.join("local.yaml");
    let prev_project = fs::read_to_string(&project_path).ok();
    let prev_local = fs::read_to_string(&local_path).ok();
    let existing_local_cfg = prev_local
        .as_deref()
        .and_then(|s| serde_yaml::from_str::<LocalOverride>(s).ok())
        .unwrap_or_default();

    let mut project_patch = project.cloned().unwrap_or_default();
    let mut local_patch = local.cloned().unwrap_or_default();

    // Prevent existing local.yaml overrides from silently shadowing edited project fields.
    if project_patch.speed.is_some() && existing_local_cfg.target.speed.is_some() {
        local_patch.speed = project_patch.speed.take();
    }
    if project_patch.elf.is_some() && existing_local_cfg.target.elf.is_some() {
        local_patch.elf = project_patch.elf.take();
    }
    if project_patch.flash.is_some() && existing_local_cfg.target.flash.is_some() {
        local_patch.flash = project_patch.flash.take();
    }
    if project_patch.run_to_main.is_some() && existing_local_cfg.target.run_to_main.is_some() {
        local_patch.run_to_main = project_patch.run_to_main.take();
    }

    // Clear inherited J-Link DLL when switching to a non-J-Link probe.
    if let Some(ref kind) = local_patch.probe_kind {
        if kind != "jlink" && local_patch.dll.is_none() {
            let effective = ProjectConfig::load_workspace(root).unwrap_or_default();
            if effective.effective_probe_config().dll.is_some() {
                local_patch.dll = Some(String::new());
            }
        }
    }

    let mut updated_fields = Vec::new();
    let mut wrote_local = false;
    let mut wrote_project = false;

    if !local_patch.is_empty() {
        let outcome = upsert_local_yaml(prev_local.as_deref(), &local_patch)?;
        // Validate round-trip before writing.
        serde_yaml::from_str::<LocalOverride>(&outcome.text)
            .map_err(|e| format!("generated invalid local.yaml: {e}"))?;
        if outcome.changed || prev_local.is_none() {
            let final_text = preserve_crlf(prev_local.as_deref(), outcome.text);
            fs::write(&local_path, final_text)
                .map_err(|e| format!("cannot write {}: {e}", local_path.display()))?;
            wrote_local = true;
            updated_fields.extend(outcome.updated_fields);
        }
    }

    if !project_patch.is_empty() {
        let outcome = upsert_project_yaml(prev_project.as_deref(), &project_patch);
        serde_yaml::from_str::<ProjectConfig>(&outcome.text)
            .map_err(|e| format!("generated invalid project.yaml: {e}"))?;
        if outcome.changed || prev_project.is_none() {
            let final_text = preserve_crlf(prev_project.as_deref(), outcome.text);
            fs::write(&project_path, final_text)
                .map_err(|e| format!("cannot write {}: {e}", project_path.display()))?;
            wrote_project = true;
            updated_fields.extend(outcome.updated_fields);
        }
    }

    let wrote_file = match (wrote_project, wrote_local) {
        (true, true) => Some("both".to_owned()),
        (true, false) => Some("project".to_owned()),
        (false, true) => Some("local".to_owned()),
        (false, false) => None,
    };

    Ok(WorkspacePatchResult {
        ok: true,
        changed: wrote_file.is_some(),
        wrote_file,
        project_yaml: project_path
            .is_file()
            .then(|| project_path.to_string_lossy().into_owned()),
        local_yaml: local_path
            .is_file()
            .then(|| local_path.to_string_lossy().into_owned()),
        updated_fields,
        previous_project_content: prev_project,
        previous_local_content: prev_local,
    })
}

#[cfg(test)]
mod tests;
