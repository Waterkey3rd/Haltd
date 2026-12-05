//! Embedded `skills/haltd/` installer (`haltd skill install`).

use std::fs;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use rust_embed::RustEmbed;
use serde::Serialize;

use crate::cli_error::CliError;

#[derive(RustEmbed)]
#[folder = "../../skills/haltd"]
struct SkillAssets;

#[derive(Clone, Copy, ValueEnum)]
pub enum SkillTarget {
    Claude,
    Agents,
}

impl SkillTarget {
    fn folder_name(self) -> &'static str {
        match self {
            SkillTarget::Claude => ".claude",
            SkillTarget::Agents => ".agents",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            SkillTarget::Claude => "claude",
            SkillTarget::Agents => "agents",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInstallReport {
    pub ok: bool,
    pub target: &'static str,
    pub destination: String,
    pub files: Vec<String>,
    pub skipped: Vec<String>,
}

fn home_dir() -> Result<PathBuf, CliError> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| CliError::usage("cannot determine home directory for --global install"))
}

pub fn install_skill(
    target: SkillTarget,
    global: bool,
    base_dir: Option<&Path>,
    force: bool,
    json: bool,
) -> Result<(), CliError> {
    let root = if global {
        home_dir()?
    } else {
        match base_dir {
            Some(dir) => dir.to_path_buf(),
            None => std::env::current_dir().map_err(|e| CliError::usage(e.to_string()))?,
        }
    };
    let dest_root = root.join(target.folder_name()).join("skills").join("haltd");
    fs::create_dir_all(&dest_root)
        .map_err(|e| CliError::usage(format!("cannot create {}: {e}", dest_root.display())))?;

    let mut installed = Vec::new();
    let mut skipped = Vec::new();
    for asset_path in SkillAssets::iter() {
        let rel = asset_path.as_ref();
        let Some(asset) = SkillAssets::get(rel) else {
            continue;
        };
        let out_path = dest_root.join(rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| CliError::usage(format!("cannot create {}: {e}", parent.display())))?;
        }
        if out_path.exists() && !force {
            let same = fs::read(&out_path)
                .map(|existing| existing == asset.data.as_ref())
                .unwrap_or(false);
            if same {
                skipped.push(rel.to_owned());
                continue;
            }
            return Err(CliError::usage(format!(
                "{} already exists; pass --force to overwrite",
                out_path.display()
            )));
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
        installed.push(rel.to_owned());
    }

    installed.sort();
    skipped.sort();
    let report = SkillInstallReport {
        ok: true,
        target: target.as_str(),
        destination: dest_root.to_string_lossy().into_owned(),
        files: installed,
        skipped,
    };
    if json {
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
    } else {
        println!(
            "Installed {} skill files into {} ({} unchanged)",
            report.files.len(),
            report.destination,
            report.skipped.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_skill_assets_install_cleanly() {
        let dir = std::env::temp_dir().join(format!("haltd-skill-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        install_skill(SkillTarget::Claude, false, Some(&dir), false, false).unwrap();
        let installed = dir.join(".claude/skills/haltd");
        assert!(installed.join("SKILL.md").is_file());
        assert!(installed.join("reference/cli.md").is_file());
        assert!(installed.join("reference/safety.md").is_file());
        assert!(installed.join("reference/workflows.md").is_file());
        assert!(installed.join("scripts/capture.py").is_file());
        assert!(installed.join("scripts/analyze.py").is_file());
        assert!(installed.join("templates/verify.yaml").is_file());

        // Re-installing identical files without --force skips cleanly.
        install_skill(SkillTarget::Claude, false, Some(&dir), false, false).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
