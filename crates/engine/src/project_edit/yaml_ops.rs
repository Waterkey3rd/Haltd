//! Low-level comment-preserving YAML block/flow/scalar patch primitives.

use std::collections::BTreeMap;

use super::YamlPatchOutcome;

pub(super) type SectionEntry = (String, String);

pub(super) struct SectionSpec<'a> {
    pub name: &'a str,
    pub entries: Vec<SectionEntry>,
    pub emit_blank_before_fresh: bool,
}

pub(super) fn strip_yaml_comment(line: &str) -> &str {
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

pub(super) fn quote_yaml(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub(super) fn split_top_flow_entries(flow_inner: &str) -> Vec<(String, String)> {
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

pub(super) fn find_probe_selector_alias(text: &str) -> Result<&'static str, String> {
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
pub(super) fn check_probe_section(text: &str) -> Result<(), String> {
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

pub(super) fn patch_yaml_document(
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
