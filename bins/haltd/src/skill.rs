//! Embedded `skills/haltd/` installer, version checker, and updater (`haltd skill`).

mod targets;
#[cfg(test)]
mod tests;
mod version;

use std::cmp::Ordering;
use std::fs;
use std::path::Path;

use rust_embed::RustEmbed;
use serde::Serialize;

use self::targets::{discover_locations, resolve_explicit_location, SkillLocation};
pub use self::targets::{SkillScope, SkillTarget};
use self::version::{
    compare_versions, parse_skill_version, prune_removed_files, read_manifest, write_manifest,
    HALTD_VERSION,
};
use crate::cli_error::{exit_code, CliError};

#[derive(RustEmbed)]
#[folder = "../../skills/haltd"]
struct SkillAssets;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSyncStatus {
    UpToDate,
    Outdated,
    NewerSkill,
    Modified,
    NotInstalled,
}

impl SkillSyncStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::Outdated => "outdated",
            Self::NewerSkill => "newer_skill",
            Self::Modified => "modified",
            Self::NotInstalled => "not_installed",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInstallReport {
    pub ok: bool,
    pub haltd_version: &'static str,
    pub target: &'static str,
    pub global: bool,
    pub destination: String,
    pub files: Vec<String>,
    pub skipped: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCheckEntry {
    pub target: &'static str,
    pub global: bool,
    pub path: String,
    pub status: SkillSyncStatus,
    pub skill_version: Option<String>,
    pub missing_files: Vec<String>,
    pub modified_files: Vec<String>,
    pub recommended_action: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCheckReport {
    pub ok: bool,
    pub status: SkillSyncStatus,
    pub haltd_version: &'static str,
    pub checked: Vec<SkillCheckEntry>,
    pub recommended_action: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUpdateEntry {
    pub target: &'static str,
    pub global: bool,
    pub destination: String,
    pub previous_version: Option<String>,
    pub updated: bool,
    pub files: Vec<String>,
    pub skipped: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUpdateReport {
    pub ok: bool,
    pub haltd_version: &'static str,
    pub updated: Vec<SkillUpdateEntry>,
}

fn is_ignored_asset(rel: &str) -> bool {
    rel.split('/')
        .any(|seg| seg == "__pycache__" || seg == ".DS_Store")
        || rel.ends_with(".pyc")
}

fn embedded_asset_paths() -> Vec<String> {
    let mut paths: Vec<String> = SkillAssets::iter()
        .map(|p| p.into_owned())
        .filter(|rel| !is_ignored_asset(rel))
        .collect();
    paths.sort();
    paths
}

struct BundleWrite {
    files: Vec<String>,
    skipped: Vec<String>,
    removed: Vec<String>,
}

fn write_bundle(dest_root: &Path, force: bool) -> Result<BundleWrite, CliError> {
    let previous = read_manifest(dest_root)
        .map(|m| m.files)
        .unwrap_or_default();
    fs::create_dir_all(dest_root)
        .map_err(|e| CliError::usage(format!("cannot create {}: {e}", dest_root.display())))?;

    let asset_paths = embedded_asset_paths();
    let mut installed = Vec::new();
    let mut skipped = Vec::new();

    for rel in &asset_paths {
        let Some(asset) = SkillAssets::get(rel) else {
            continue;
        };
        let out_path = dest_root.join(rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| CliError::usage(format!("cannot create {}: {e}", parent.display())))?;
        }
        if out_path.exists() {
            let same = fs::read(&out_path)
                .map(|existing| existing == asset.data.as_ref())
                .unwrap_or(false);
            if same {
                skipped.push(rel.clone());
                continue;
            }
            if !force {
                return Err(CliError::usage(format!(
                    "{} already exists and differs; pass --force or run `haltd skill update`",
                    out_path.display()
                )));
            }
        }
        fs::write(&out_path, asset.data.as_ref())
            .map_err(|e| CliError::usage(format!("cannot write {}: {e}", out_path.display())))?;
        #[cfg(unix)]
        if rel.ends_with(".py") {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&out_path)
                .map_err(|e| CliError::usage(e.to_string()))?
                .permissions();
            perms.set_mode(0o755);
            let _ = fs::set_permissions(&out_path, perms);
        }
        installed.push(rel.clone());
    }

    let removed = if force && !previous.is_empty() {
        prune_removed_files(dest_root, &previous, &asset_paths)
    } else {
        Vec::new()
    };
    write_manifest(dest_root, &asset_paths)?;
    Ok(BundleWrite {
        files: installed,
        skipped,
        removed,
    })
}

fn inspect_location(loc: &SkillLocation) -> SkillCheckEntry {
    let skill_md_path = loc.path.join("SKILL.md");
    if !loc.path.is_dir() && !skill_md_path.is_file() {
        return SkillCheckEntry {
            target: loc.target_label(),
            global: loc.global,
            path: loc.path.to_string_lossy().into_owned(),
            status: SkillSyncStatus::NotInstalled,
            skill_version: None,
            missing_files: embedded_asset_paths(),
            modified_files: Vec::new(),
            recommended_action: Some(format!("haltd skill install {}", loc.cli_locator())),
        };
    }

    let skill_version = fs::read_to_string(&skill_md_path)
        .ok()
        .and_then(|text| parse_skill_version(&text));

    let mut missing_files = Vec::new();
    let mut modified_files = Vec::new();
    for rel in embedded_asset_paths() {
        let Some(asset) = SkillAssets::get(&rel) else {
            continue;
        };
        let path = loc.path.join(&rel);
        match fs::read(&path) {
            Ok(existing) if existing == asset.data.as_ref() => {}
            Ok(_) => modified_files.push(rel),
            Err(_) => missing_files.push(rel),
        }
    }

    let (status, recommended_action) = match skill_version.as_deref() {
        Some(sv) => match compare_versions(sv, HALTD_VERSION) {
            Some(Ordering::Greater) => (
                SkillSyncStatus::NewerSkill,
                Some(format!(
                    "Upgrade haltd binary to >= {sv} (installed skill is newer than haltd {HALTD_VERSION})"
                )),
            ),
            Some(Ordering::Less) | None => (
                SkillSyncStatus::Outdated,
                Some(format!("haltd skill update {}", loc.cli_locator())),
            ),
            Some(Ordering::Equal) => {
                if missing_files.is_empty() && modified_files.is_empty() {
                    (SkillSyncStatus::UpToDate, None)
                } else {
                    (
                        SkillSyncStatus::Modified,
                        Some(format!("haltd skill update {}", loc.cli_locator())),
                    )
                }
            }
        },
        None => (
            SkillSyncStatus::Outdated,
            Some(format!("haltd skill update {}", loc.cli_locator())),
        ),
    };

    SkillCheckEntry {
        target: loc.target_label(),
        global: loc.global,
        path: loc.path.to_string_lossy().into_owned(),
        status,
        skill_version,
        missing_files,
        modified_files,
        recommended_action,
    }
}

fn aggregate_status(entries: &[SkillCheckEntry]) -> SkillSyncStatus {
    if entries.is_empty() {
        return SkillSyncStatus::NotInstalled;
    }
    if entries
        .iter()
        .any(|e| e.status == SkillSyncStatus::NewerSkill)
    {
        return SkillSyncStatus::NewerSkill;
    }
    if entries
        .iter()
        .any(|e| e.status == SkillSyncStatus::Outdated)
    {
        return SkillSyncStatus::Outdated;
    }
    if entries
        .iter()
        .any(|e| e.status == SkillSyncStatus::Modified)
    {
        return SkillSyncStatus::Modified;
    }
    if entries
        .iter()
        .any(|e| e.status == SkillSyncStatus::NotInstalled)
    {
        return SkillSyncStatus::NotInstalled;
    }
    SkillSyncStatus::UpToDate
}

pub fn install_skill(scope: &SkillScope<'_>, force: bool, json: bool) -> Result<(), CliError> {
    install_skill_with_home(scope, force, json, None)
}

fn install_skill_with_home(
    scope: &SkillScope<'_>,
    force: bool,
    json: bool,
    override_home: Option<&Path>,
) -> Result<(), CliError> {
    let loc = resolve_explicit_location(scope, override_home)?;
    let written = write_bundle(&loc.path, force)?;
    let report = SkillInstallReport {
        ok: true,
        haltd_version: HALTD_VERSION,
        target: loc.target_label(),
        global: loc.global,
        destination: loc.path.to_string_lossy().into_owned(),
        files: written.files,
        skipped: written.skipped,
        removed: written.removed,
    };
    if json {
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
    } else {
        println!(
            "Installed haltd skill v{} into {} ({} written, {} unchanged, {} removed)",
            report.haltd_version,
            report.destination,
            report.files.len(),
            report.skipped.len(),
            report.removed.len()
        );
    }
    Ok(())
}

pub fn check_skill(scope: &SkillScope<'_>, json: bool) -> Result<(), CliError> {
    let report = build_check_report(scope, None)?;
    if json {
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
    } else if report.checked.is_empty() {
        println!(
            "No installed haltd skill found (haltd {}). Install with: haltd skill install --target <claude|agents|codex|cursor|gemini|copilot|windsurf|opencode> (or --path <DIR>)",
            report.haltd_version
        );
    } else {
        println!(
            "haltd {} skill status: {}",
            report.haltd_version,
            report.status.as_str()
        );
        for entry in &report.checked {
            println!(
                "  [{}] {} ({}) version={} path={}",
                entry.status.as_str(),
                entry.target,
                if entry.global { "global" } else { "project" },
                entry.skill_version.as_deref().unwrap_or("unknown"),
                entry.path
            );
            if let Some(action) = &entry.recommended_action {
                println!("    action: {action}");
            }
        }
    }
    if report.ok {
        Ok(())
    } else {
        Err(CliError::silent(exit_code::ASSERTION_FAILED))
    }
}

fn build_check_report(
    scope: &SkillScope<'_>,
    override_home: Option<&Path>,
) -> Result<SkillCheckReport, CliError> {
    let locations = discover_locations(scope, override_home)?;
    let checked: Vec<SkillCheckEntry> = locations.iter().map(inspect_location).collect();
    let status = aggregate_status(&checked);
    let recommended_action = match status {
        SkillSyncStatus::UpToDate => None,
        SkillSyncStatus::NotInstalled if checked.is_empty() => {
            Some("haltd skill install --target agents".to_owned())
        }
        _ => checked.iter().find_map(|e| e.recommended_action.clone()),
    };
    Ok(SkillCheckReport {
        ok: status == SkillSyncStatus::UpToDate,
        status,
        haltd_version: HALTD_VERSION,
        checked,
        recommended_action,
    })
}

pub fn update_skill(
    scope: &SkillScope<'_>,
    all: bool,
    force: bool,
    json: bool,
) -> Result<(), CliError> {
    let report = run_update_skill(scope, all, force, None)?;
    if json {
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
    } else {
        for entry in &report.updated {
            if entry.updated {
                println!(
                    "Updated {} ({} -> {}) at {} ({} written, {} unchanged, {} removed)",
                    entry.target,
                    entry.previous_version.as_deref().unwrap_or("unknown"),
                    report.haltd_version,
                    entry.destination,
                    entry.files.len(),
                    entry.skipped.len(),
                    entry.removed.len()
                );
            } else {
                println!(
                    "Already up to date: {} ({}) at {}",
                    entry.target, report.haltd_version, entry.destination
                );
            }
        }
    }
    Ok(())
}

fn run_update_skill(
    scope: &SkillScope<'_>,
    all: bool,
    force: bool,
    override_home: Option<&Path>,
) -> Result<SkillUpdateReport, CliError> {
    let explicit = scope.target.is_some() || scope.path.is_some();
    let locations = discover_locations(scope, override_home)?;
    if locations.is_empty() {
        return Err(CliError::usage(
            "no installed haltd skill found; run `haltd skill install --target <agent>` or `--path <DIR>` first",
        ));
    }
    if !explicit && !all && locations.len() > 1 {
        let paths: Vec<String> = locations
            .iter()
            .map(|l| format!("{} ({})", l.path.display(), l.cli_locator()))
            .collect();
        return Err(CliError::usage(format!(
            "multiple haltd skill installations found; pass --all or specify one: {}",
            paths.join(", ")
        )));
    }

    let mut updated = Vec::new();
    for loc in &locations {
        let check = inspect_location(loc);
        match check.status {
            SkillSyncStatus::NotInstalled if !force => {
                return Err(CliError::usage(format!(
                    "haltd skill is not installed at {}; run `haltd skill install {}` (or pass --force)",
                    loc.path.display(),
                    loc.cli_locator()
                )));
            }
            SkillSyncStatus::NewerSkill if !force => {
                return Err(CliError::usage(format!(
                    "installed skill at {} is version {} which is newer than haltd {}; upgrade haltd binary (or pass --force to downgrade)",
                    loc.path.display(),
                    check.skill_version.as_deref().unwrap_or("unknown"),
                    HALTD_VERSION
                )));
            }
            SkillSyncStatus::UpToDate => {
                updated.push(SkillUpdateEntry {
                    target: loc.target_label(),
                    global: loc.global,
                    destination: loc.path.to_string_lossy().into_owned(),
                    previous_version: check.skill_version,
                    updated: false,
                    files: Vec::new(),
                    skipped: embedded_asset_paths(),
                    removed: Vec::new(),
                });
            }
            _ => {
                let written = write_bundle(&loc.path, true)?;
                updated.push(SkillUpdateEntry {
                    target: loc.target_label(),
                    global: loc.global,
                    destination: loc.path.to_string_lossy().into_owned(),
                    previous_version: check.skill_version,
                    updated: true,
                    files: written.files,
                    skipped: written.skipped,
                    removed: written.removed,
                });
            }
        }
    }

    Ok(SkillUpdateReport {
        ok: true,
        haltd_version: HALTD_VERSION,
        updated,
    })
}
