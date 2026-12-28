//! `haltd serve` and `haltd dap` dispatch helpers for both stable and isolated preview channels.

use std::time::Duration;

use serde_json::json;

use crate::cli_error::CliError;

pub(crate) fn run_serve(
    explicit_port: Option<u16>,
    dap_port: Option<u16>,
    idle_exit_secs: u64,
    ensure: bool,
    preview: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if preview {
        let profile = resolve_preview_profile(explicit_port, dap_port);
        if ensure {
            let exe = current_executable_resolved();
            let outcome = server::launch::ensure_channel_daemon(
                server::launch::LaunchEntry::Timeline,
                &profile,
                &exe,
                server::launch::LaunchPolicy::default(),
            );
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string(&outcome).unwrap_or_else(|_| "{}".to_owned())
                );
                if outcome.is_ready() {
                    return Ok(());
                }
                // Outcome JSON has already been written to stdout; exit silently
                // so callers parse one clean JSON document instead of two lines.
                return Err(CliError::silent(crate::cli_error::exit_code::TARGET_ERROR));
            }
            if outcome.is_ready() {
                println!(
                    "preview daemon ready on http://127.0.0.1:{} (DAP {})",
                    profile.http_port, profile.dap_port
                );
                return Ok(());
            }
            return Err(CliError::target(format!(
                "preview daemon unavailable: {}",
                serde_json::to_string(&outcome).unwrap_or_else(|_| format!("{outcome:?}"))
            )));
        }
        let idle_limit = (idle_exit_secs > 0).then(|| Duration::from_secs(idle_exit_secs));
        return server::daemon::serve_preview(profile, idle_limit)
            .map_err(|e| CliError::target(e.to_string()));
    }

    let http_port = explicit_port.unwrap_or(server::DEFAULT_PORT);
    let effective_dap_port =
        dap_port.unwrap_or_else(|| http_port.saturating_add(server::DAP_PORT_OFFSET));
    if ensure {
        server::bridge::ensure_daemon(http_port, effective_dap_port)
            .map_err(|e| CliError::target(e.to_string()))?;
        if json_out {
            println!(
                "{}",
                json!({"ok": true, "port": http_port, "dapPort": effective_dap_port})
            );
        } else {
            println!("daemon ready on http://127.0.0.1:{http_port} (DAP {effective_dap_port})");
        }
        return Ok(());
    }
    let idle_limit = (idle_exit_secs > 0).then(|| Duration::from_secs(idle_exit_secs));
    server::daemon::serve(http_port, effective_dap_port, idle_limit)
        .map_err(|e| CliError::target(e.to_string()))
}

pub(crate) fn run_dap(
    explicit_port: Option<u16>,
    dap_port: Option<u16>,
    preview: bool,
) -> Result<(), CliError> {
    if preview {
        let profile = resolve_preview_profile(explicit_port, dap_port);
        let exe = current_executable_resolved();
        return server::bridge::run_preview(
            &profile,
            &exe,
            server::launch::LaunchPolicy::default(),
        )
        .map_err(CliError::target);
    }
    let http_port = explicit_port.unwrap_or(server::DEFAULT_PORT);
    let effective_dap_port =
        dap_port.unwrap_or_else(|| http_port.saturating_add(server::DAP_PORT_OFFSET));
    server::bridge::run(effective_dap_port).map_err(|e| CliError::target(e.to_string()))
}

fn resolve_preview_profile(
    explicit_port: Option<u16>,
    dap_port: Option<u16>,
) -> server::launch::LaunchProfile {
    let cache_root =
        symbols::paths::cache_root().unwrap_or_else(|| std::env::temp_dir().join("haltd-cache"));
    let mut profile =
        server::launch::LaunchProfile::for_channel(server::launch::Channel::Preview, &cache_root);
    if let Some(http_port) = explicit_port {
        profile.http_port = http_port;
        profile.dap_port = http_port.saturating_add(server::DAP_PORT_OFFSET);
    }
    if let Some(dp) = dap_port {
        profile.dap_port = dp;
    }
    profile
}

fn current_executable_resolved() -> server::launch::ResolvedExecutable {
    let path = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            server::launch::PlatformKind::current()
                .executable_name()
                .to_owned()
        });
    server::launch::ResolvedExecutable {
        platform: server::launch::PlatformKind::current(),
        exists: std::path::Path::new(&path).is_file(),
        path,
        origin: server::launch::PathOrigin::Explicit,
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::{Cli, Command};

    use super::*;

    #[test]
    fn preview_serve_and_dap_default_to_isolated_preview_ports() {
        let serve_cli = Cli::parse_from(["haltd", "serve", "--preview", "--ensure", "--json"]);
        assert!(serve_cli.json);
        assert!(serve_cli.port.is_none());
        assert!(matches!(
            serve_cli.command,
            Command::Serve {
                preview: true,
                ensure: true,
                dap_port: None,
                ..
            }
        ));

        let profile = resolve_preview_profile(None, None);
        assert_eq!(profile.channel, server::launch::Channel::Preview);
        assert_eq!(profile.http_port, server::launch::PREVIEW_HTTP_PORT);
        assert_eq!(
            profile.dap_port,
            server::launch::PREVIEW_HTTP_PORT + server::DAP_PORT_OFFSET
        );
        assert_eq!(profile.project_write_dir, ".haltd-preview");

        let custom = resolve_preview_profile(Some(49000), None);
        assert_eq!(custom.http_port, 49000);
        assert_eq!(custom.dap_port, 49001);

        let dap_cli = Cli::parse_from(["haltd", "dap", "--preview"]);
        assert!(matches!(
            dap_cli.command,
            Command::Dap {
                preview: true,
                dap_port: None,
            }
        ));
    }
}
