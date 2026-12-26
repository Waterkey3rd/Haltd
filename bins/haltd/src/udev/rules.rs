//! Pure udev rule template embedding, option validation, and rendering.

use clap::Args;

use crate::cli_error::CliError;

pub(crate) const RULES_FILENAME: &str = "69-haltd.rules";
pub(crate) const DEFAULT_RULES_DIR: &str = "/etc/udev/rules.d";
pub(super) const HALTD_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(super) const MANAGED_MARKER: &str = "# managed-by: haltd";
const VERSION_PREFIX: &str = "# haltd-udev-version:";
const EXTRA_MARKER: &str =
    "# Additional optional rules (--with-jlink / --extra-vid-pid) are inserted below.";
const DEFAULT_GRANT_LINE: &str =
    r#"ENV{HALTD_PROBE}=="1", TAG+="uaccess", ENV{ID_MM_DEVICE_IGNORE}="1""#;

pub(super) const BASE_RULES: &str = include_str!("../../../../packaging/udev/69-haltd.rules");

#[derive(Args, Clone, Debug, Default)]
pub(crate) struct UdevRenderArgs {
    /// Optional Unix group for non-desktop/SSH access (sets `GROUP="<NAME>"`, defaults `MODE="0660"`).
    #[arg(long, value_name = "GROUP")]
    pub(crate) group: Option<String>,
    /// Optional explicit device node mode (`0660` or `0666`, useful for headless/SSH hosts).
    #[arg(long, value_parser = ["0660", "0666"])]
    pub(crate) mode: Option<String>,
    /// Also include SEGGER J-Link (`VID 1366`); omitted by default because SEGGER software registers its own rules.
    #[arg(long)]
    pub(crate) with_jlink: bool,
    /// Extra USB `VID:PID` pair(s) (4-digit hex each, repeatable) for custom CMSIS-DAP probes.
    #[arg(long = "extra-vid-pid", value_name = "VID:PID")]
    pub(crate) extra_vid_pids: Vec<String>,
}

pub(crate) fn parse_vid_pid(raw: &str) -> Result<(u16, u16), CliError> {
    let trimmed = raw.trim();
    let (v_str, p_str) = trimmed
        .split_once(':')
        .ok_or_else(|| CliError::usage(format!("invalid VID:PID {raw:?}; expected XXXX:YYYY")))?;
    if v_str.len() != 4 || p_str.len() != 4 {
        return Err(CliError::usage(format!(
            "invalid VID:PID {raw:?}; both VID and PID must be 4 hex digits"
        )));
    }
    let vid = u16::from_str_radix(v_str, 16)
        .map_err(|_| CliError::usage(format!("invalid hex VID in {raw:?}")))?;
    let pid = u16::from_str_radix(p_str, 16)
        .map_err(|_| CliError::usage(format!("invalid hex PID in {raw:?}")))?;
    Ok((vid, pid))
}

fn validate_group_name(raw: &str) -> Result<&str, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(CliError::usage(format!(
            "invalid Unix group name {raw:?}; use only ASCII letters, digits, '_', '-', '.'"
        )));
    }
    Ok(trimmed)
}

pub(crate) fn render_rules(args: &UdevRenderArgs) -> Result<String, CliError> {
    let group = args.group.as_deref().map(validate_group_name).transpose()?;
    let extras: Vec<(u16, u16)> = args
        .extra_vid_pids
        .iter()
        .map(|s| parse_vid_pid(s))
        .collect::<Result<_, _>>()?;

    let mut extra_block = String::new();
    if args.with_jlink {
        extra_block.push_str("# SEGGER J-Link (--with-jlink)\n");
        extra_block.push_str(
            r#"SUBSYSTEM=="usb", ENV{DEVTYPE}=="usb_device", ATTR{idVendor}=="1366", ENV{HALTD_PROBE}="1""#,
        );
        extra_block.push('\n');
    }
    for (vid, pid) in extras {
        extra_block.push_str(&format!(
            "SUBSYSTEM==\"usb\", ENV{{DEVTYPE}}==\"usb_device\", ATTR{{idVendor}}==\"{vid:04x}\", ATTR{{idProduct}}==\"{pid:04x}\", ENV{{HALTD_PROBE}}=\"1\"\n"
        ));
    }

    let mut grant = DEFAULT_GRANT_LINE.to_owned();
    if let Some(grp) = group {
        let mode = args.mode.as_deref().unwrap_or("0660");
        grant.push_str(&format!(", GROUP=\"{grp}\", MODE=\"{mode}\""));
    } else if let Some(mode) = args.mode.as_deref() {
        grant.push_str(&format!(", MODE=\"{mode}\""));
    }

    let mut out = BASE_RULES.replace("\r\n", "\n");
    if !extra_block.is_empty() {
        let replacement = format!("{EXTRA_MARKER}\n{extra_block}");
        out = out.replacen(EXTRA_MARKER, replacement.trim_end_matches('\n'), 1);
    }
    if grant != DEFAULT_GRANT_LINE {
        out = out.replacen(DEFAULT_GRANT_LINE, &grant, 1);
    }
    Ok(out)
}

pub(super) fn parse_rules_version(contents: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        line.trim()
            .strip_prefix(VERSION_PREFIX)
            .map(|rest| rest.trim().to_owned())
            .filter(|v| !v.is_empty())
    })
}

pub(super) fn is_managed_by_haltd(contents: &str) -> bool {
    contents.lines().any(|line| line.trim() == MANAGED_MARKER)
}

pub(super) fn builtin_covers_vid_pid(vid: u16, pid: u16) -> bool {
    let needle = format!(r#"ATTR{{idVendor}}=="{vid:04x}", ATTR{{idProduct}}=="{pid:04x}""#);
    BASE_RULES.contains(&needle)
}

pub(super) fn format_cli_flags(args: &UdevRenderArgs) -> String {
    let mut parts = Vec::new();
    if let Some(group) = &args.group {
        parts.push(format!("--group {group}"));
    }
    if let Some(mode) = &args.mode {
        parts.push(format!("--mode {mode}"));
    }
    if args.with_jlink {
        parts.push("--with-jlink".to_owned());
    }
    for vp in &args.extra_vid_pids {
        parts.push(format!("--extra-vid-pid {vp}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {}", parts.join(" "))
    }
}
