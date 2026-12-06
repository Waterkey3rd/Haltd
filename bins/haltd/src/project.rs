//! Project context discovery CLI wrapper (`haltd project`).

use std::path::Path;

pub use engine::project::ProjectSummary;

use crate::cli_error::CliError;

pub fn discover_project(dir: &Path) -> Result<ProjectSummary, CliError> {
    engine::project::discover_project(dir).map_err(CliError::target)
}

pub fn print_project(summary: &ProjectSummary, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(summary).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    println!("Project {}", summary.root);
    println!(
        "  device         {}",
        summary.device.as_deref().unwrap_or("<unknown>")
    );
    if let Some(family) = &summary.family {
        println!("  family         {family}");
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
    if let Some(preset) = &summary.active_preset {
        println!(
            "  activePreset   {preset} ({} signals)",
            summary.preset_signals
        );
    }
    Ok(())
}
