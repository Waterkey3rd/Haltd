//! Strictly offline CLI for M5/P1-03 cross-version read-only compatibility checks,
//! synthetic corpus generation, matrix verification, and frozen minimal public surface inspection.

use std::path::PathBuf;

use clap::Subcommand;
use haltd_run::{
    frozen_public_surface, generate_compat_corpus, inspect_artifact_readonly,
    render_compat_matrix_markdown, verify_compat_corpus, ReadabilityClass,
};
use serde_json::json;

use crate::cli_error::CliError;

#[derive(Subcommand)]
pub(crate) enum CompatCommand {
    /// Inspect an HLREC v3 Run, Bundle v1, or raw `.hlrec3` segment strictly read-only.
    /// Exits 0 for fullRecomputable / partiallyReadable, non-zero for unreadable.
    Inspect {
        /// Path to a Run directory, Bundle directory, or `.hlrec3` segment file.
        path: PathBuf,
    },
    /// Generate the public 9-case offline cross-version & fault compatibility corpus.
    GenerateCorpus {
        /// Output directory (empty temp dir recommended).
        out_dir: PathBuf,
    },
    /// Verify every case in a generated compatibility corpus read-only and print the matrix.
    VerifyMatrix {
        /// Corpus directory produced by `haltd compat generate-corpus`.
        corpus_dir: PathBuf,
        /// Render a Markdown compatibility table instead of plain summary text.
        #[arg(long)]
        markdown: bool,
    },
    /// Print the frozen minimal public interface descriptor (versions, schemas, feature masks).
    FrozenSurface,
}

pub(crate) fn run_compat(action: &CompatCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        CompatCommand::Inspect { path } => {
            let report = inspect_artifact_readonly(path);
            let readable = !matches!(report.readability, ReadabilityClass::Unreadable { .. });
            if json_out {
                println!("{}", json!({ "ok": readable, "report": report }));
            } else {
                println!(
                    "Compat inspect {:?}: class={} format=v{:?} reqFeat={:?} optFeat={:?} samples={} untouched={}",
                    report.artifact_kind,
                    report.readability.label(),
                    report.detected_format_version,
                    report.detected_required_features,
                    report.detected_optional_features,
                    report.total_samples,
                    report.input_untouched
                );
                if !report.skipped_optional_tags.is_empty() {
                    println!("  skippedOptionalTags: {:?}", report.skipped_optional_tags);
                }
                if !report.missing_resources.is_empty() {
                    println!("  missingResources: {:?}", report.missing_resources);
                }
                if let ReadabilityClass::Unreadable { error_kind, detail } = &report.readability {
                    println!("  error ({error_kind}): {detail}");
                }
            }
            if !readable {
                return Err(CliError::usage(format!(
                    "artifact {} is unreadable",
                    path.display()
                )));
            }
            Ok(())
        }
        CompatCommand::GenerateCorpus { out_dir } => {
            let manifest = generate_compat_corpus(out_dir)
                .map_err(|e| CliError::target(format!("failed to generate compat corpus: {e}")))?;
            if json_out {
                println!("{}", json!({ "ok": true, "corpus": manifest }));
            } else {
                println!(
                    "Generated {} cross-version compatibility cases under {}:",
                    manifest.cases.len(),
                    out_dir.display()
                );
                for c in &manifest.cases {
                    println!(
                        "  - {} (v{}, req={:#x}, opt={:#x}) -> expected {}",
                        c.name,
                        c.writer_format_version,
                        c.required_features,
                        c.optional_features,
                        c.expected_readability
                    );
                }
            }
            Ok(())
        }
        CompatCommand::VerifyMatrix {
            corpus_dir,
            markdown,
        } => {
            let report = verify_compat_corpus(corpus_dir)
                .map_err(|e| CliError::target(format!("failed to verify compat corpus: {e}")))?;
            if json_out {
                println!("{}", json!({ "ok": report.all_passed, "matrix": report }));
            } else if *markdown {
                print!("{}", render_compat_matrix_markdown(&report));
            } else {
                println!(
                    "Cross-version matrix ({} cases, allPassed={}):",
                    report.rows.len(),
                    report.all_passed
                );
                for row in &report.rows {
                    println!(
                        "  [{}] {}: expected={} actual={} exit={} untouched={}",
                        if row.passed { "PASS" } else { "FAIL" },
                        row.case.name,
                        row.case.expected_readability,
                        row.actual_readability,
                        row.exit_code,
                        row.input_untouched
                    );
                }
            }
            if !report.all_passed {
                return Err(CliError::target(
                    "one or more compatibility matrix cases failed",
                ));
            }
            Ok(())
        }
        CompatCommand::FrozenSurface => {
            let surface = frozen_public_surface();
            if json_out {
                println!("{}", json!({ "ok": true, "surface": surface }));
            } else {
                println!(
                    "Haltd v2 Candidate Minimal Public Surface (product={}, HLREC=v{}, manifest=v{}, bundle=v{}, reqFeat={:#x}):",
                    surface.product_version,
                    surface.hlrec_format_version,
                    surface.manifest_version,
                    surface.bundle_format_version,
                    surface.supported_required_features
                );
                for entry in &surface.contracts {
                    println!(
                        "  - {} ({}, {:?}): {}",
                        entry.name, entry.version, entry.tier, entry.format_or_schema
                    );
                }
                println!("  surfaceDigestBlake3: {}", surface.surface_digest_blake3);
            }
            Ok(())
        }
    }
}
