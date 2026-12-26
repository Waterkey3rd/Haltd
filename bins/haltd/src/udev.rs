//! Linux USB udev permission rules management (`haltd probe udev`).
//!
//! Single source of truth: `packaging/udev/69-haltd.rules` is embedded at compile
//! time via `include_str!` so single-binary VSIX/Release users can inspect and
//! install rules without cloning the repository.

mod rules;
#[cfg(test)]
mod tests;

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Subcommand;
use serde::Serialize;

use self::rules::{
    builtin_covers_vid_pid, format_cli_flags, is_managed_by_haltd, parse_rules_version,
    render_rules, UdevRenderArgs, DEFAULT_RULES_DIR, HALTD_VERSION, MANAGED_MARKER, RULES_FILENAME,
};
#[cfg(test)]
use self::rules::{parse_vid_pid, BASE_RULES};
use crate::cli_error::CliError;

#[derive(Subcommand)]
pub(crate) enum UdevCommand {
    /// Print the generated `69-haltd.rules` to stdout (safe to review or pipe to `sudo tee`).
    Print(UdevRenderArgs),
    /// Inspect installed udev rules and detect any probes blocked by Linux USB permissions.
    Status,
    /// Install `/etc/udev/rules.d/69-haltd.rules` and reload udev (Linux, requires root).
    Install {
        #[command(flatten)]
        render: UdevRenderArgs,
        /// Write the rules file without running `udevadm control --reload-rules` / `trigger`.
        #[arg(long)]
        no_reload: bool,
    },
    /// Remove `/etc/udev/rules.d/69-haltd.rules` if managed by haltd (Linux, requires root).
    Uninstall {
        /// Remove the rules file without running `udevadm`.
        #[arg(long)]
        no_reload: bool,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UdevPrintReport {
    ok: bool,
    version: &'static str,
    filename: &'static str,
    rules: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeniedProbeInfo {
    kind: String,
    product: String,
    selector: String,
    vid_pid: Option<String>,
    covered_by_builtin: bool,
    suggested_flag: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UdevStatusReport {
    ok: bool,
    haltd_version: &'static str,
    rules_path: String,
    installed: bool,
    managed_by_haltd: bool,
    installed_version: Option<String>,
    up_to_date: bool,
    other_probe_rules: Vec<String>,
    headless_session: bool,
    permission_denied_probes: Vec<DeniedProbeInfo>,
    recommended_action: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UdevMutationReport {
    ok: bool,
    action: &'static str,
    version: &'static str,
    rules_path: String,
    reloaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

pub(crate) fn run(command: UdevCommand, json: bool) -> Result<(), CliError> {
    match command {
        UdevCommand::Print(args) => run_print(&args, json),
        UdevCommand::Status => run_status(json),
        UdevCommand::Install { render, no_reload } => run_install(&render, no_reload, json),
        UdevCommand::Uninstall { no_reload } => run_uninstall(no_reload, json),
    }
}

fn run_print(args: &UdevRenderArgs, json: bool) -> Result<(), CliError> {
    let rules = render_rules(args)?;
    if json {
        let report = UdevPrintReport {
            ok: true,
            version: HALTD_VERSION,
            filename: RULES_FILENAME,
            rules,
        };
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
    } else {
        print!("{rules}");
    }
    Ok(())
}

fn ensure_linux() -> Result<(), CliError> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        Err(CliError::usage(
            "udev rules are only applicable on Linux (use `haltd probe udev print` to inspect the rule file)",
        ))
    }
}

fn run_status(json: bool) -> Result<(), CliError> {
    ensure_linux()?;
    let probes = server::probe_factory::enumerate_probes();
    let headless =
        std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    let report = collect_status(Path::new(DEFAULT_RULES_DIR), &probes, headless);
    if json {
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    println!(
        "udev rules: {} (installed={}, version={}, expected={})",
        report.rules_path,
        report.installed,
        report.installed_version.as_deref().unwrap_or("none"),
        report.haltd_version
    );
    if !report.other_probe_rules.is_empty() {
        println!("  other rules: {}", report.other_probe_rules.join(", "));
    }
    if report.headless_session {
        println!("  note: SSH/headless session detected; TAG+=\"uaccess\" only grants local desktop seats (consider --group plugdev or --mode 0666)");
    }
    if !report.permission_denied_probes.is_empty() {
        println!("  permission denied probes:");
        for p in &report.permission_denied_probes {
            println!(
                "    {} {} ({}) vid:pid={}",
                p.kind,
                p.product,
                p.selector,
                p.vid_pid.as_deref().unwrap_or("unknown")
            );
        }
    }
    if let Some(action) = &report.recommended_action {
        println!("  recommended: {action}");
    }
    Ok(())
}

fn collect_status(
    rules_dir: &Path,
    probes: &[probe_api::ProbeDescriptor],
    headless_session: bool,
) -> UdevStatusReport {
    let rules_path = rules_dir.join(RULES_FILENAME);
    let contents = fs::read_to_string(&rules_path).ok();
    let installed = contents.is_some();
    let managed = contents.as_deref().is_some_and(is_managed_by_haltd);
    let installed_version = contents.as_deref().and_then(parse_rules_version);
    let up_to_date = installed && managed && installed_version.as_deref() == Some(HALTD_VERSION);

    let other_probe_rules = list_other_probe_rules(rules_dir);
    let permission_denied_probes: Vec<DeniedProbeInfo> = probes
        .iter()
        .filter(|p| p.permission_denied)
        .map(|p| {
            let vid_pid = match (p.vid, p.pid) {
                (Some(v), Some(pid)) => Some(format!("{v:04x}:{pid:04x}")),
                _ => None,
            };
            let covered = match (p.vid, p.pid) {
                (Some(v), Some(pid)) => builtin_covers_vid_pid(v, pid),
                _ => false,
            };
            let suggested_flag = match (p.vid, p.pid) {
                (Some(0x1366), _) => Some("--with-jlink".to_owned()),
                (Some(v), Some(pid)) if !covered => {
                    Some(format!("--extra-vid-pid {v:04x}:{pid:04x}"))
                }
                _ => None,
            };
            DeniedProbeInfo {
                kind: p.kind.to_string(),
                product: p.product.clone(),
                selector: p.selector.clone(),
                vid_pid,
                covered_by_builtin: covered,
                suggested_flag,
            }
        })
        .collect();

    let mut extra_flags: Vec<String> = permission_denied_probes
        .iter()
        .filter_map(|p| p.suggested_flag.clone())
        .collect();
    extra_flags.sort();
    extra_flags.dedup();
    if headless_session && (!installed || !permission_denied_probes.is_empty()) {
        extra_flags.push("--group plugdev".to_owned());
    }

    let recommended_action = if !installed || !up_to_date || !permission_denied_probes.is_empty() {
        let suffix = if extra_flags.is_empty() {
            String::new()
        } else {
            format!(" {}", extra_flags.join(" "))
        };
        Some(format!("sudo haltd probe udev install{suffix}"))
    } else {
        None
    };

    UdevStatusReport {
        ok: true,
        haltd_version: HALTD_VERSION,
        rules_path: rules_path.to_string_lossy().into_owned(),
        installed,
        managed_by_haltd: managed,
        installed_version,
        up_to_date,
        other_probe_rules,
        headless_session,
        permission_denied_probes,
        recommended_action,
    }
}

fn list_other_probe_rules(rules_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(rules_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name != RULES_FILENAME && name.ends_with(".rules"))
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            [
                "probe-rs", "jlink", "stlink", "xrdap", "cmsis", "openocd", "dap",
            ]
            .iter()
            .any(|kw| lower.contains(kw))
        })
        .collect();
    names.sort();
    names
}

fn run_install(args: &UdevRenderArgs, no_reload: bool, json: bool) -> Result<(), CliError> {
    ensure_linux()?;
    let rules = render_rules(args)?;
    let dest = PathBuf::from(DEFAULT_RULES_DIR).join(RULES_FILENAME);
    write_rules_file(&dest, &rules, args)?;
    let (reloaded, warning) = if no_reload {
        (false, None)
    } else {
        reload_udev()
    };
    emit_mutation(
        UdevMutationReport {
            ok: true,
            action: "install",
            version: HALTD_VERSION,
            rules_path: dest.to_string_lossy().into_owned(),
            reloaded,
            warning,
        },
        json,
    )
}

fn write_rules_file(dest: &Path, rules: &str, args: &UdevRenderArgs) -> Result<(), CliError> {
    if let Some(parent) = dest.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            return Err(map_udev_io_error(dest, err, args));
        }
    }
    if let Err(err) = fs::write(dest, rules) {
        return Err(map_udev_io_error(dest, err, args));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(0o644));
    }
    Ok(())
}

fn map_udev_io_error(dest: &Path, err: std::io::Error, args: &UdevRenderArgs) -> CliError {
    if err.kind() == ErrorKind::PermissionDenied {
        let flags = format_cli_flags(args);
        return CliError::usage(format!(
            "permission denied writing {}; run with root privileges:\n  sudo \"$(command -v haltd)\" probe udev install{flags}\n  or: haltd probe udev print{flags} | sudo tee {} >/dev/null && sudo udevadm control --reload-rules && sudo udevadm trigger --subsystem-match=usb --subsystem-match=tty",
            dest.display(),
            dest.display()
        ));
    }
    CliError::target(format!("cannot write {}: {err}", dest.display()))
}

fn run_uninstall(no_reload: bool, json: bool) -> Result<(), CliError> {
    ensure_linux()?;
    let dest = PathBuf::from(DEFAULT_RULES_DIR).join(RULES_FILENAME);
    remove_rules_file(&dest)?;
    let (reloaded, warning) = if no_reload {
        (false, None)
    } else {
        reload_udev()
    };
    emit_mutation(
        UdevMutationReport {
            ok: true,
            action: "uninstall",
            version: HALTD_VERSION,
            rules_path: dest.to_string_lossy().into_owned(),
            reloaded,
            warning,
        },
        json,
    )
}

fn remove_rules_file(dest: &Path) -> Result<(), CliError> {
    if !dest.exists() {
        return Ok(());
    }
    let contents = fs::read_to_string(dest).map_err(|e| {
        if e.kind() == ErrorKind::PermissionDenied {
            CliError::usage(format!(
                "permission denied reading {}; run: sudo \"$(command -v haltd)\" probe udev uninstall",
                dest.display()
            ))
        } else {
            CliError::target(format!("cannot read {}: {e}", dest.display()))
        }
    })?;
    if !is_managed_by_haltd(&contents) {
        return Err(CliError::usage(format!(
            "refusing to remove {}: file is missing `{MANAGED_MARKER}`",
            dest.display()
        )));
    }
    fs::remove_file(dest).map_err(|e| {
        if e.kind() == ErrorKind::PermissionDenied {
            CliError::usage(format!(
                "permission denied removing {}; run: sudo \"$(command -v haltd)\" probe udev uninstall",
                dest.display()
            ))
        } else {
            CliError::target(format!("cannot remove {}: {e}", dest.display()))
        }
    })
}

fn reload_udev() -> (bool, Option<String>) {
    let reload = Command::new("udevadm")
        .args(["control", "--reload-rules"])
        .status();
    match reload {
        Ok(status) if status.success() => {
            let trigger = Command::new("udevadm")
                .args(["trigger", "--subsystem-match=usb", "--subsystem-match=tty"])
                .status();
            match trigger {
                Ok(s) if s.success() => (true, None),
                Ok(s) => (
                    false,
                    Some(format!(
                        "udevadm trigger exited with {s}; reconnect USB probes manually"
                    )),
                ),
                Err(e) => (
                    false,
                    Some(format!("udevadm trigger failed: {e}; reconnect USB probes")),
                ),
            }
        }
        Ok(status) => (
            false,
            Some(format!(
                "udevadm control --reload-rules exited with {status}; reload udev manually"
            )),
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => (
            false,
            Some("udevadm not found; reload udev manually or reboot".to_owned()),
        ),
        Err(e) => (false, Some(format!("udevadm failed: {e}"))),
    }
}

fn emit_mutation(report: UdevMutationReport, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(&report).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
    } else {
        println!(
            "{} {} (reloaded={})",
            if report.action == "install" {
                "Installed"
            } else {
                "Removed"
            },
            report.rules_path,
            report.reloaded
        );
        if let Some(warn) = &report.warning {
            eprintln!("warning: {warn}");
        }
        if report.action == "install" {
            println!("Reconnect your USB probe if permissions do not apply immediately.");
        }
    }
    Ok(())
}
