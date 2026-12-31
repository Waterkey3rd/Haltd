//! Offline plugin scaffold, discovery, and zero-hardware self-test CLI
//! (`haltd plugin init | list | test`).

mod self_test;
mod templates;

use std::fs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use haltd_operator::{PluginManifest, PLUGIN_MANIFEST_FILE};
use serde_json::{json, Value};
use server::plugins::PluginSupervisor;

use crate::cli_error::CliError;

use self::self_test::cmd_test;
use self::templates::{render_template, RUST_CARGO_TOML};

#[derive(Subcommand)]
pub(crate) enum PluginCommand {
    /// Generate a minimal arch-neutral plugin scaffold (`haltd-plugin.yaml` + starter code).
    Init {
        /// Target plugin directory to create.
        dir: PathBuf,
        /// Plugin role (`source`, `operator`, `tool`, or `pack`).
        #[arg(long, default_value = "operator", value_parser = ["source", "operator", "tool", "pack"])]
        role: String,
        /// Starter language (`python` or `rust`).
        #[arg(long, default_value = "python", value_parser = ["python", "rust"])]
        lang: String,
        /// Reverse-domain plugin ID (defaults to `com.local.<dir_name>`).
        #[arg(long)]
        id: Option<String>,
        /// Human-readable plugin name.
        #[arg(long)]
        name: Option<String>,
        /// Overwrite existing scaffold files if present.
        #[arg(long)]
        force: bool,
    },
    /// Discover and validate installed user and workspace `haltd-plugin.yaml` manifests.
    List {
        /// Extra plugin root directory to include.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Workspace root containing `.haltd/plugins` (defaults to current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Decode a Cortex-M ELF offline using an explicitly selected trusted decoder directory.
    Disassemble {
        path: PathBuf,
        #[arg(long)]
        elf: PathBuf,
        #[arg(long)]
        address: String,
        #[arg(long, default_value_t = 32)]
        count: usize,
    },
    /// Run zero-hardware self-tests on a plugin directory (manifest, permissions, chunk invariance, live parity).
    Test {
        /// Plugin directory containing `haltd-plugin.yaml` (or direct path to manifest).
        path: PathBuf,
        /// Optional sealed `HLREC v3` Run directory to replay (uses built-in offline fixture when omitted).
        #[arg(long)]
        run: Option<PathBuf>,
        /// Optional JSON configuration passed to operator plugins.
        #[arg(long, default_value = "{}")]
        config: String,
        /// Per-batch timeout in milliseconds.
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
}

pub(crate) fn run_plugin(action: &PluginCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        PluginCommand::Init {
            dir,
            role,
            lang,
            id,
            name,
            force,
        } => cmd_init(
            dir,
            role,
            lang,
            id.as_deref(),
            name.as_deref(),
            *force,
            json_out,
        ),
        PluginCommand::List { dir, workspace } => {
            cmd_list(dir.as_deref(), workspace.as_deref(), json_out)
        }
        PluginCommand::Disassemble {
            path,
            elf,
            address,
            count,
        } => {
            let provider = haltd_operator::load_discovered(
                &path.join(PLUGIN_MANIFEST_FILE),
                haltd_operator::PluginOrigin::Explicit,
            )
            .map_err(|e| CliError::usage(e.to_string()))?;
            let page = server::disassembly::offline(&provider, elf, address, *count)
                .map_err(|e| CliError::target(e.message))?;
            if json_out {
                println!("{page}");
            } else if let Some(rows) = page["instructions"].as_array() {
                for row in rows {
                    let field = |key: &str| row[key].as_str().unwrap_or("");
                    println!(
                        "{}  {:11}  {}",
                        field("address"),
                        field("instructionBytes"),
                        field("instruction")
                    );
                }
            }
            Ok(())
        }
        PluginCommand::Test {
            path,
            run,
            config,
            timeout_ms,
        } => cmd_test(path, run.as_deref(), config, *timeout_ms, json_out),
    }
}

pub(super) fn cmd_init(
    dir: &Path,
    role: &str,
    lang: &str,
    id_opt: Option<&str>,
    name_opt: Option<&str>,
    force: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let slug = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("my-plugin")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let plugin_id = id_opt
        .map(str::to_owned)
        .unwrap_or_else(|| format!("com.local.{slug}"));
    let display_name = name_opt
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Haltd {role} plugin ({slug})"));
    let manifest_path = dir.join(PLUGIN_MANIFEST_FILE);
    if manifest_path.exists() && !force {
        return Err(CliError::usage(format!(
            "{} already exists (pass --force to overwrite)",
            manifest_path.display()
        )));
    }
    fs::create_dir_all(dir)
        .map_err(|e| CliError::usage(format!("cannot create {}: {e}", dir.display())))?;

    let (manifest_yaml, entry_file, entry_content) =
        render_template(&plugin_id, &display_name, role, lang);
    let rust = lang == "rust" && role != "pack";
    if !force
        && (entry_file.is_some_and(|file| dir.join(file).exists())
            || (rust && dir.join("Cargo.toml").exists()))
    {
        return Err(CliError::usage(
            "starter files already exist (pass --force to overwrite)",
        ));
    }
    fs::write(&manifest_path, manifest_yaml)
        .map_err(|e| CliError::usage(format!("cannot write manifest: {e}")))?;

    let mut created_files = vec![manifest_path.to_string_lossy().into_owned()];
    if let (Some(fname), Some(body)) = (entry_file, entry_content) {
        let entry_path = dir.join(fname);
        fs::write(&entry_path, body)
            .map_err(|e| CliError::usage(format!("cannot write {}: {e}", entry_path.display())))?;
        created_files.push(entry_path.to_string_lossy().into_owned());
    }

    if rust {
        let cargo = dir.join("Cargo.toml");
        fs::write(&cargo, RUST_CARGO_TOML)
            .map_err(|e| CliError::usage(format!("cannot write {}: {e}", cargo.display())))?;
        created_files.push(cargo.to_string_lossy().into_owned());
    }

    // Validate immediately so generated scaffolds are guaranteed schema-clean.
    PluginManifest::load(&manifest_path)
        .map_err(|e| CliError::usage(format!("generated manifest failed validation: {e}")))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "id": plugin_id,
                "role": role,
                "lang": lang,
                "dir": dir.to_string_lossy(),
                "files": created_files,
            })
        );
    } else {
        println!("Initialized {role} plugin {plugin_id} in {}", dir.display());
        if rust {
            println!(
                "Build with cargo build --manifest-path {:?}",
                dir.join("Cargo.toml")
            );
        }
        println!("Next: haltd plugin test {}", dir.display());
    }
    Ok(())
}

fn cmd_list(
    extra_dir: Option<&Path>,
    workspace: Option<&Path>,
    json_out: bool,
) -> Result<(), CliError> {
    let supervisor = PluginSupervisor::new();
    if let Some(dir) = extra_dir {
        supervisor.add_search_dir(dir.to_path_buf());
    }
    let ws = workspace
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let found = supervisor.discover(ws.as_deref());
    if json_out {
        let items: Vec<Value> = found
            .iter()
            .map(|p| {
                json!({
                    "id": p.manifest.id,
                    "name": p.manifest.name,
                    "version": p.manifest.version,
                    "role": p.manifest.role,
                    "archs": p.manifest.archs,
                    "origin": p.origin,
                    "dir": p.dir.to_string_lossy(),
                    "trustDigest": p.trust_digest,
                    "permissions": p.manifest.permissions,
                })
            })
            .collect();
        println!("{}", json!({ "plugins": items }));
    } else if found.is_empty() {
        println!("No haltd-plugin.yaml plugins found.");
    } else {
        for p in &found {
            println!(
                "{:<28} role={:<8} v{:<8} arch={:?} origin={:?} ({})",
                p.manifest.id,
                p.manifest.role.as_str(),
                p.manifest.version,
                p.manifest.archs,
                p.origin,
                p.dir.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_roles_have_buildable_entries_and_valid_role_permissions() {
        let root = std::env::temp_dir().join(format!("haltd-rust-roles-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for role in ["source", "operator", "tool"] {
            let dir = root.join(role);
            cmd_init(&dir, role, "rust", None, None, false, true).unwrap();
            assert!(dir.join("main.rs").is_file());
            assert!(dir.join("Cargo.toml").is_file());
            let manifest = PluginManifest::load(&dir.join(PLUGIN_MANIFEST_FILE)).unwrap();
            assert_eq!(manifest.role.as_str(), role);
            assert!(manifest
                .entry
                .unwrap()
                .starts_with("./target/debug/haltd-plugin-bin"));
        }
        fs::remove_dir_all(root).unwrap();
    }
}
