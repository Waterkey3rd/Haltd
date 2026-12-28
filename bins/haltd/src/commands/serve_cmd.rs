//! `haltd serve` and `haltd dap` dispatch helpers for both stable and isolated preview channels.

use std::time::Duration;

use serde_json::json;
use server::launch::{ensure_channel_daemon, Channel, LaunchEntry, LaunchPolicy, LaunchProfile};

use crate::cli_error::CliError;

pub(crate) fn run_serve(
    explicit_port: Option<u16>,
    dap_port: Option<u16>,
    idle_exit_secs: u64,
    ensure: bool,
    preview: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let profile = resolve_profile(preview, explicit_port, dap_port);
    let (http, dap) = (profile.http_port, profile.dap_port);
    if ensure {
        let outcome = ensure_channel_daemon(
            LaunchEntry::Timeline,
            &profile,
            &current_executable_resolved(),
            LaunchPolicy::default(),
        );
        if json_out && preview {
            println!("{}", json!(outcome));
            // Emit just the launch result, not a second error document.
            return if outcome.is_ready() {
                Ok(())
            } else {
                Err(CliError::silent(crate::cli_error::exit_code::TARGET_ERROR))
            };
        }
        if !outcome.is_ready() {
            return Err(CliError::target(format!(
                "daemon unavailable: {}",
                json!(outcome)
            )));
        }
        if json_out {
            println!("{}", json!({"ok":true, "port":http, "dapPort":dap}));
        } else {
            println!("daemon ready on http://127.0.0.1:{http} (DAP {dap})");
        }
        return Ok(());
    }
    let idle = (idle_exit_secs > 0).then(|| Duration::from_secs(idle_exit_secs));
    match profile.channel {
        Channel::Stable => server::daemon::serve(http, dap, idle),
        Channel::Preview => server::daemon::serve_preview(profile, idle),
    }
    .map_err(|e| CliError::target(e.to_string()))
}

pub(crate) fn run_dap(
    explicit_port: Option<u16>,
    dap_port: Option<u16>,
    preview: bool,
) -> Result<(), CliError> {
    let profile = resolve_profile(preview, explicit_port, dap_port);
    server::bridge::run(&profile, &current_executable_resolved()).map_err(CliError::target)
}

fn resolve_profile(
    preview: bool,
    explicit_port: Option<u16>,
    dap_port: Option<u16>,
) -> LaunchProfile {
    // A spawned child's HALTD_CACHE_DIR already includes its channel.
    let cache_root = std::env::var_os("HALTD_LAUNCH_ROOT")
        .map(std::path::PathBuf::from)
        .or_else(symbols::paths::cache_root)
        .unwrap_or_else(|| std::env::temp_dir().join("haltd-cache"));
    let channel = if preview {
        Channel::Preview
    } else {
        Channel::Stable
    };
    let mut profile = LaunchProfile::for_channel(channel, &cache_root);
    profile.http_port = explicit_port.unwrap_or(profile.http_port);
    profile.dap_port =
        dap_port.unwrap_or_else(|| profile.http_port.saturating_add(server::DAP_PORT_OFFSET));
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

        let profile = resolve_profile(true, None, None);
        assert_eq!(profile.channel, server::launch::Channel::Preview);
        assert_eq!(profile.http_port, server::launch::PREVIEW_HTTP_PORT);
        assert_eq!(
            profile.dap_port,
            server::launch::PREVIEW_HTTP_PORT + server::DAP_PORT_OFFSET
        );
        assert_eq!(profile.project_write_dir, ".haltd-preview");

        let custom = resolve_profile(true, Some(49000), None);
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
