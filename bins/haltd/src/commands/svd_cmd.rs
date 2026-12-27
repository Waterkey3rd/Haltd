//! CLI `haltd svd` subcommands (`resolve` and `fetch`).

use serde_json::json;

use crate::cli::SvdCommand;
use crate::cli_error::CliError;

pub(crate) fn run_svd(action: &SvdCommand, json_out: bool) -> Result<(), CliError> {
    let cache_root = symbols::paths::cache_root();
    match action {
        SvdCommand::Resolve {
            device,
            configured,
            manufacturer,
            mirror,
        } => {
            let res = svd::resolve::resolve_svd(
                device.trim(),
                configured.as_deref(),
                manufacturer.as_deref(),
                mirror.as_deref(),
                cache_root.as_deref(),
            );
            if json_out {
                let out =
                    serde_json::to_string(&res).map_err(|e| CliError::target(e.to_string()))?;
                println!("{out}");
            } else {
                println!(
                    "{}: {} ({})",
                    res.device,
                    res.status,
                    res.path.as_deref().unwrap_or("none")
                );
            }
            Ok(())
        }
        SvdCommand::Fetch {
            device,
            manufacturer,
            mirror,
            force,
        } => {
            let root = cache_root
                .ok_or_else(|| CliError::target("cannot determine haltd cache directory"))?;
            let path = svd::resolve::fetch_with_options(
                device.trim(),
                manufacturer.as_deref(),
                mirror.as_deref(),
                *force,
                &root,
            );
            if json_out {
                println!(
                    "{}",
                    json!({
                        "ok": path.is_some(),
                        "device": device.trim(),
                        "path": path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    })
                );
            } else if let Some(p) = path {
                println!("{}", p.display());
            } else {
                return Err(CliError::target(format!(
                    "no official SVD found for {}",
                    device.trim()
                )));
            }
            Ok(())
        }
    }
}
