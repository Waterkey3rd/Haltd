//! Project context discovery and initialization CLI wrapper (`haltd project`).

use std::path::Path;

pub use engine::project::{InitProjectOptions, InitProjectResult, ProjectSummary, SpeedSetting};
pub use engine::project_edit::{
    LocalPatch, ProbeSelectOptions, ProbeSelectResult, ProjectPatch, WorkspacePatchResult,
};

use crate::cli_error::CliError;

pub fn discover_project(dir: &Path) -> Result<ProjectSummary, CliError> {
    engine::project::discover_project(dir).map_err(CliError::target)
}

pub fn init_project(dir: &Path, opts: &InitProjectOptions) -> Result<InitProjectResult, CliError> {
    engine::project::init_project(dir, opts).map_err(CliError::target)
}

pub fn patch_project(
    dir: &Path,
    project: Option<&ProjectPatch>,
    local: Option<&LocalPatch>,
) -> Result<WorkspacePatchResult, CliError> {
    engine::project_edit::patch_workspace(dir, project, local).map_err(CliError::target)
}

pub fn select_probe_project(
    dir: &Path,
    opts: &ProbeSelectOptions,
) -> Result<ProbeSelectResult, CliError> {
    engine::project_edit::select_probe(dir, opts).map_err(CliError::usage)
}

pub fn print_select_probe(result: &ProbeSelectResult, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(result).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    let label = if result.selector.is_empty() {
        format!("{} (local USB)", result.kind)
    } else {
        format!("{} · {}", result.kind, result.selector)
    };
    if result.applied {
        println!("Saved probe {label} to {}", result.local_yaml);
    } else {
        println!(
            "Dry-run probe {label} ({}, clearDll={})",
            result.local_yaml, result.clear_dll
        );
    }
    Ok(())
}

pub fn print_patch_project(result: &WorkspacePatchResult, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(result).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    if result.changed {
        println!(
            "Updated {} ({})",
            result.wrote_file.as_deref().unwrap_or("project"),
            result.updated_fields.join(", ")
        );
    } else {
        println!("No changes.");
    }
    Ok(())
}

pub fn print_project(summary: &ProjectSummary, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(summary).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    println!("Project {}", summary.root);
    if let Some(src) = &summary.config_source {
        println!("  source         {src}");
    }
    println!(
        "  device         {}",
        summary.device.as_deref().unwrap_or("<unknown>")
    );
    if let Some(family) = &summary.family {
        println!("  family         {family}");
    }
    if let Some(iface) = &summary.interface {
        println!("  interface      {iface}");
    }
    if let Some(speed) = summary.speed_khz {
        println!("  speedKhz       {speed}");
    }
    if let Some(kind) = &summary.probe_kind {
        println!("  probeKind      {kind}");
    }
    if let Some(selector) = summary.probe_selector.as_ref().or(summary.serial.as_ref()) {
        println!("  probeSelector  {selector}");
    }
    if let Some(dll) = &summary.dll {
        println!("  dll            {dll}");
    }
    println!(
        "  elf            {} ({})",
        summary.elf.as_deref().unwrap_or("<none>"),
        if summary.elf_exists {
            "present"
        } else {
            "missing"
        }
    );
    if let Some(cmd) = &summary.build_command {
        println!("  build          {cmd}");
    }
    if let Some(yaml) = &summary.project_yaml {
        println!("  projectYaml    {yaml}");
    }
    if let Some(preset) = &summary.active_preset {
        println!(
            "  activePreset   {preset} ({} signals)",
            summary.preset_signals
        );
    }
    Ok(())
}

pub fn print_init_project(result: &InitProjectResult, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(result).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    println!("Initialized Haltd project under {}", result.root);
    println!("  project.yaml   {}", result.project_yaml);
    if let Some(local) = &result.local_yaml {
        println!("  local.yaml     {local}");
    }
    println!("  .gitignore     {}", result.gitignore);
    if let Some(dev) = &result.device {
        println!("  device         {dev}");
    }
    if let Some(elf) = &result.elf {
        println!("  elf            {elf}");
    }
    Ok(())
}
