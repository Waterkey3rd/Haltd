//! Supported AI agent targets, custom path scopes, and skill installation discovery.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use clap::ValueEnum;

use crate::cli_error::CliError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SkillTarget {
    Claude,
    Agents,
    Codex,
    Cursor,
    Gemini,
    Copilot,
    Windsurf,
    Opencode,
}

impl SkillTarget {
    pub(crate) const ALL: &'static [Self] = &[
        Self::Claude,
        Self::Agents,
        Self::Codex,
        Self::Cursor,
        Self::Gemini,
        Self::Copilot,
        Self::Windsurf,
        Self::Opencode,
    ];

    fn local_rel_dir(self) -> &'static str {
        match self {
            Self::Claude => ".claude/skills/haltd",
            Self::Agents => ".agents/skills/haltd",
            Self::Codex => ".codex/skills/haltd",
            Self::Cursor => ".cursor/skills/haltd",
            Self::Gemini => ".gemini/skills/haltd",
            Self::Copilot => ".github/skills/haltd",
            Self::Windsurf => ".windsurf/skills/haltd",
            Self::Opencode => ".opencode/skills/haltd",
        }
    }

    fn global_rel_dir(self) -> &'static str {
        match self {
            Self::Claude => ".claude/skills/haltd",
            Self::Agents => ".agents/skills/haltd",
            Self::Codex => ".codex/skills/haltd",
            Self::Cursor => ".cursor/skills/haltd",
            Self::Gemini => ".gemini/skills/haltd",
            Self::Copilot => ".copilot/skills/haltd",
            Self::Windsurf => ".codeium/windsurf/skills/haltd",
            Self::Opencode => ".config/opencode/skills/haltd",
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agents => "agents",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Gemini => "gemini",
            Self::Copilot => "copilot",
            Self::Windsurf => "windsurf",
            Self::Opencode => "opencode",
        }
    }

    pub(super) fn destination(self, base: &Path, global: bool) -> PathBuf {
        base.join(if global {
            self.global_rel_dir()
        } else {
            self.local_rel_dir()
        })
    }
}

#[derive(Clone, Debug)]
pub struct SkillScope<'a> {
    pub target: Option<SkillTarget>,
    pub global: bool,
    pub dir: Option<&'a Path>,
    pub path: Option<&'a Path>,
}

#[derive(Clone, Debug)]
pub(super) struct SkillLocation {
    pub(super) target: Option<SkillTarget>,
    pub(super) global: bool,
    pub(super) path: PathBuf,
}

impl SkillLocation {
    pub(super) fn target_label(&self) -> &'static str {
        self.target.map_or("custom", SkillTarget::as_str)
    }

    pub(super) fn cli_locator(&self) -> String {
        match self.target {
            Some(target) if self.global => format!("--target {} --global", target.as_str()),
            Some(target) => format!("--target {}", target.as_str()),
            None => format!("--path {}", quote_arg(&self.path.to_string_lossy())),
        }
    }
}

fn quote_arg(raw: &str) -> String {
    if raw.chars().any(char::is_whitespace) {
        format!("\"{raw}\"")
    } else {
        raw.to_owned()
    }
}

fn home_dir(override_home: Option<&Path>) -> Result<PathBuf, CliError> {
    if let Some(home) = override_home {
        return Ok(home.to_path_buf());
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| CliError::usage("cannot determine home directory for --global skill path"))
}

fn project_root(base_dir: Option<&Path>) -> Result<PathBuf, CliError> {
    match base_dir {
        Some(dir) => Ok(dir.to_path_buf()),
        None => std::env::current_dir().map_err(|e| CliError::usage(e.to_string())),
    }
}

pub(super) fn resolve_explicit_location(
    scope: &SkillScope<'_>,
    override_home: Option<&Path>,
) -> Result<SkillLocation, CliError> {
    if let Some(custom) = scope.path {
        return Ok(SkillLocation {
            target: None,
            global: false,
            path: custom.to_path_buf(),
        });
    }
    let target = scope.target.ok_or_else(|| {
        CliError::usage(
            "specify --target <claude|agents|codex|cursor|gemini|copilot|windsurf|opencode> or --path <DIR>",
        )
    })?;
    let base = if scope.global {
        home_dir(override_home)?
    } else {
        project_root(scope.dir)?
    };
    Ok(SkillLocation {
        target: Some(target),
        global: scope.global,
        path: target.destination(&base, scope.global),
    })
}

pub(super) fn discover_locations(
    scope: &SkillScope<'_>,
    override_home: Option<&Path>,
) -> Result<Vec<SkillLocation>, CliError> {
    if scope.path.is_some() || scope.target.is_some() {
        return Ok(vec![resolve_explicit_location(scope, override_home)?]);
    }
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();

    if !scope.global {
        let local_root = project_root(scope.dir)?;
        for &target in SkillTarget::ALL {
            let path = target.destination(&local_root, false);
            push_if_installed(&mut found, &mut seen, target, false, path);
        }
    }
    if scope.global || scope.dir.is_none() {
        if let Ok(home) = home_dir(override_home) {
            for &target in SkillTarget::ALL {
                let path = target.destination(&home, true);
                push_if_installed(&mut found, &mut seen, target, true, path);
            }
        }
    }
    Ok(found)
}

fn push_if_installed(
    found: &mut Vec<SkillLocation>,
    seen: &mut BTreeSet<PathBuf>,
    target: SkillTarget,
    global: bool,
    path: PathBuf,
) {
    if !path.join("SKILL.md").is_file() && !path.is_dir() {
        return;
    }
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if seen.insert(key) {
        found.push(SkillLocation {
            target: Some(target),
            global,
            path,
        });
    }
}
