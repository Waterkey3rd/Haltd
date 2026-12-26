//! Version parsing, SemVer comparison, and managed-file manifest helpers for `haltd skill`.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::cli_error::CliError;

pub(super) const HALTD_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(super) const MANIFEST_FILE: &str = ".haltd-skill-manifest.json";
const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct SkillManifest {
    pub schema_version: u32,
    pub haltd_version: String,
    pub files: Vec<String>,
}

/// Extract `metadata.version` (or fallback top-level `version`) from `SKILL.md` YAML frontmatter.
pub(super) fn parse_skill_version(markdown: &str) -> Option<String> {
    let text = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            closed = true;
            break;
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    if !closed {
        return None;
    }
    let doc: serde_yaml::Value = serde_yaml::from_str(&yaml).ok()?;
    let version = doc
        .get("metadata")
        .and_then(|meta| meta.get("version"))
        .and_then(value_as_version)
        .or_else(|| doc.get("version").and_then(value_as_version))?;
    let trimmed = version.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn value_as_version(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
}

fn parse_semver(raw: &str) -> Option<SemVer<'_>> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let without_build = trimmed.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next()?.parse::<u64>().ok()?;
    let patch = nums.next()?.parse::<u64>().ok()?;
    if nums.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_prerelease(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => {
            for (ia, ib) in pa.split('.').zip(pb.split('.')) {
                let ord = match (ia.parse::<u64>(), ib.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => ia.cmp(ib),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            pa.split('.').count().cmp(&pb.split('.').count())
        }
    }
}

/// Compare two SemVer strings (`MAJOR.MINOR.PATCH[-PRERELEASE]`).
pub(super) fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let va = parse_semver(a)?;
    let vb = parse_semver(b)?;
    Some(
        (va.major, va.minor, va.patch)
            .cmp(&(vb.major, vb.minor, vb.patch))
            .then_with(|| compare_prerelease(va.pre, vb.pre)),
    )
}

pub(super) fn read_manifest(dest_root: &Path) -> Option<SkillManifest> {
    let raw = fs::read_to_string(dest_root.join(MANIFEST_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(super) fn write_manifest(dest_root: &Path, files: &[String]) -> Result<(), CliError> {
    let manifest = SkillManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        haltd_version: HALTD_VERSION.to_owned(),
        files: files.to_vec(),
    };
    let encoded = serde_json::to_string_pretty(&manifest)
        .map_err(|e| CliError::target(format!("cannot serialize skill manifest: {e}")))?;
    let path = dest_root.join(MANIFEST_FILE);
    fs::write(&path, format!("{encoded}\n"))
        .map_err(|e| CliError::usage(format!("cannot write {}: {e}", path.display())))
}

fn is_safe_relative(rel: &str) -> bool {
    let path = Path::new(rel);
    !rel.is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|comp| matches!(comp, Component::Normal(_)))
}

/// Remove files managed by a prior manifest that are no longer part of the embedded bundle.
pub(super) fn prune_removed_files(
    dest_root: &Path,
    previous: &[String],
    current: &[String],
) -> Vec<String> {
    let current_set: BTreeSet<&str> = current.iter().map(String::as_str).collect();
    let mut removed = Vec::new();
    for rel in previous {
        if current_set.contains(rel.as_str()) || !is_safe_relative(rel) {
            continue;
        }
        let target = dest_root.join(rel);
        if target.is_file() && fs::remove_file(&target).is_ok() {
            removed.push(rel.clone());
            prune_empty_parents(dest_root, target.parent());
        }
    }
    removed.sort();
    removed
}

fn prune_empty_parents(dest_root: &Path, mut dir: Option<&Path>) {
    while let Some(current) = dir {
        if current == dest_root || !current.starts_with(dest_root) {
            break;
        }
        if fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}
