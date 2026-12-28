//! Strictly offline CLI for M4/P1-02 official Tool capability/help verification
//! and Pack support matrix / `.FLM`-fenced manifest validation (zero probe access).

use std::path::PathBuf;

use clap::Subcommand;
use haltd_catalog::{official_pack_support_matrix, validate_pack, ChipPackManifest};
use haltd_session::tool_spec::{lookup_official_tool, OFFICIAL_SAFE_PARAM_SWEEP_ID};
use serde_json::json;

use crate::cli_error::CliError;

#[derive(Subcommand)]
pub(crate) enum ToolCommand {
    /// Print and optionally verify offline help and fixed capability manifest for an official Tool.
    /// Never launches the tool or requests hardware permissions.
    Describe {
        /// Official tool ID or slug (defaults to `official.safe_param_sweep`).
        #[arg(default_value = OFFICIAL_SAFE_PARAM_SWEEP_ID)]
        tool_id: String,
        /// Verify that rendered help satisfies all DOC-42 / manifest invariants (non-zero on drift).
        #[arg(long)]
        verify: bool,
    },
    /// Show the per-backend Pack verification matrix (identify/connect/uid/debug/flash).
    PackMatrix,
    /// Validate a declarative Chip Pack manifest JSON offline (verifies blake3 and rejects .FLM).
    ValidatePack {
        /// Path to a declarative ChipPackManifest JSON file.
        manifest: PathBuf,
        /// Optional pack root directory to verify artifact blake3 digests on disk.
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

pub(crate) fn run_tool(action: &ToolCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        ToolCommand::Describe { tool_id, verify } => {
            let manifest = lookup_official_tool(tool_id)
                .ok_or_else(|| CliError::usage(format!("unknown official tool {tool_id:?}")))?;
            let help_text = manifest.render_help();
            let verify_res = manifest.verify_help_text(&help_text);
            if *verify {
                if let Err(errs) = &verify_res {
                    return Err(CliError::target(format!(
                        "tool help verification failed: {}",
                        errs.join("; ")
                    )));
                }
            }
            if json_out {
                println!(
                    "{}",
                    json!({
                        "ok": verify_res.is_ok(),
                        "verified": verify_res.is_ok(),
                        "manifest": manifest,
                        "helpText": help_text,
                    })
                );
            } else {
                print!("{help_text}");
                if *verify {
                    println!(
                        "\n[VERIFIED] Help text matches manifest {} v{} (zero raw write / bypass instructions).",
                        manifest.tool_id, manifest.version
                    );
                }
            }
            Ok(())
        }
        ToolCommand::PackMatrix => {
            let matrix = official_pack_support_matrix();
            if json_out {
                println!("{}", json!({ "ok": true, "matrix": matrix }));
            } else {
                println!(
                    "Haltd v2 Pack & Backend Support Matrix (schema v{}):",
                    matrix.schema_version
                );
                for row in &matrix.rows {
                    println!(
                        "  - {} (previewEnabled={}): identify={:?}, connect={:?}, uid={:?}, debug={:?}, flash={:?}",
                        row.display_name,
                        row.preview_channel_enabled,
                        row.identify,
                        row.connect,
                        row.uid,
                        row.debug,
                        row.flash
                    );
                }
                println!("\nPolicy: {}", matrix.policy_note);
            }
            Ok(())
        }
        ToolCommand::ValidatePack { manifest, root } => {
            let raw = std::fs::read_to_string(manifest).map_err(|e| {
                CliError::usage(format!(
                    "cannot read pack manifest {}: {e}",
                    manifest.display()
                ))
            })?;
            let parsed: ChipPackManifest = serde_json::from_str(&raw)
                .map_err(|e| CliError::usage(format!("invalid pack manifest JSON: {e}")))?;
            let validated = validate_pack(&parsed, root.as_deref())
                .map_err(|e| CliError::usage(e.to_string()))?;
            if json_out {
                println!("{}", json!({ "ok": true, "pack": validated }));
            } else {
                println!(
                    "Pack {} v{} ({}) valid: {} chips, {} regions, {} artifacts verified, blake3={}",
                    validated.id,
                    validated.version,
                    validated.family,
                    validated.chip_count,
                    validated.region_count,
                    validated.artifacts_verified,
                    validated.pack_digest_blake3
                );
            }
            Ok(())
        }
    }
}
