use std::path::PathBuf;

use clap::{Parser, Subcommand};
use probe_api::ProbeKind;

use crate::capture::CaptureArgs;
use crate::commands::analyze_cmd::AnalyzeCommand;
use crate::commands::compat_cmd::CompatCommand;
use crate::commands::plugin_cmd::PluginCommand;
use crate::commands::rtt_cmd::RttArgs;
use crate::commands::tool_cmd::ToolCommand;
use crate::connect::Connection;
use crate::skill::SkillTarget;

/// Embedded debug backend for J-Link, CMSIS-DAP v2, ST-Link and XR-DAP.
#[derive(Parser)]
#[command(version, about)]
pub(crate) struct Cli {
    /// Log filter, e.g. "info" or "jlink=trace".
    #[arg(long, global = true, default_value = "warn", env = "HALTD_LOG")]
    pub(crate) log: String,
    /// Emit machine-readable JSON on stdout.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// HTTP and WebSocket port of the haltd daemon (default 47210).
    #[arg(long, global = true, env = "HALTD_PORT")]
    pub(crate) port: Option<u16>,
    /// Never forward commands to a running daemon; fail with exit code 6 if busy.
    #[arg(long, global = true)]
    pub(crate) no_daemon: bool,
    /// Extra YAML/JSON visualizer rule file(s) (repeatable; overrides `.haltd/` and built-ins).
    #[arg(long = "visualizer", global = true, value_name = "FILE")]
    pub(crate) visualizers: Vec<PathBuf>,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Show the probe and, unless --no-target is given, the connected target.
    Info {
        #[command(flatten)]
        connection: Connection,
        /// Query only the probe; do not attempt to attach to a target.
        #[arg(long)]
        no_target: bool,
        /// Decode Cortex-M Fault status registers (CFSR/HFSR/MMFAR/BFAR/AFSR).
        #[arg(long)]
        fault: bool,
        /// Optional ELF file for fault PC symbol/location resolution.
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Save a JSON snapshot of core registers, SCS state, and MSP/PSP stack RAM.
        #[arg(long, value_name = "FILE")]
        dump_stack: Option<PathBuf>,
        /// Wait up to this duration (e.g. 60s) for WebUI approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
    },
    /// Program an ELF or BIN file, rewriting only changed flash sectors.
    Flash {
        /// Firmware ELF/BIN path (defaults to `target.elf` in `.haltd/project.yaml`).
        file: Option<PathBuf>,
        #[command(flatten)]
        connection: Connection,
        /// Leave the core halted after programming.
        #[arg(long)]
        no_run: bool,
        /// Wait up to this duration (e.g. 60s) for WebUI approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
    },
    /// Read memory by address or a variable by expression, without halting.
    Read {
        /// An address such as 0x20000000, or an expression such as
        /// "g_state.items[2].gain".
        target: String,
        /// ELF file providing symbols; required for expressions when standalone.
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Number of items to read when given an address.
        #[arg(long, default_value_t = 1)]
        count: usize,
        /// Item size in bytes when given an address.
        #[arg(long, default_value = "4", value_parser = ["1", "2", "4"])]
        width: String,
        #[command(flatten)]
        connection: Connection,
    },
    /// Write a scalar variable or memory address (requires --yes or HALTD_ALLOW_WRITE=1).
    Write {
        /// An address such as 0x20000000, or an expression such as "g_ctrl.kp".
        target: String,
        /// Value to write (number, float, bool, or enum name).
        value: String,
        /// ELF file providing symbols; required for expressions when standalone.
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Item size in bytes when given an address.
        #[arg(long, default_value = "4", value_parser = ["1", "2", "4"])]
        width: String,
        /// Explicitly confirm memory write.
        #[arg(long)]
        yes: bool,
        /// Wait up to this duration (e.g. 30s) for controller approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Halt the target core.
    Halt {
        /// Wait up to this duration (e.g. 30s) for controller approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Resume the target core.
    Go {
        /// Wait up to this duration (e.g. 30s) for controller approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Reset the target core.
    Reset {
        /// Stay halted at the reset vector.
        #[arg(long)]
        halt: bool,
        /// Wait up to this duration (e.g. 30s) for controller approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Run to a hardware breakpoint at a function or `file:line`, then inspect state.
    BreakAt {
        /// Function name or `file:line` target.
        target: String,
        /// ELF file providing DWARF symbols and line tables (optional when daemon is active).
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Maximum time to wait for breakpoint hit, e.g. 5s or 500ms.
        #[arg(long, default_value = "5s")]
        timeout: String,
        /// Include frame local variables and arguments.
        #[arg(long)]
        locals: bool,
        /// Include unwound stack trace.
        #[arg(long)]
        backtrace: bool,
        /// Resume target execution after capturing the snapshot.
        #[arg(long)]
        resume: bool,
        /// Wait up to this duration (e.g. 60s) for WebUI approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Poll a C condition expression until true (exit 0) or timeout (exit 5).
    WaitFor {
        /// Condition expression such as "g_ready == 1".
        expr: String,
        /// ELF file providing symbols (standalone mode).
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Maximum wait time, e.g. 5s.
        #[arg(long, default_value = "5s")]
        timeout: String,
        /// Polling interval, e.g. 20ms.
        #[arg(long, default_value = "20ms")]
        interval: String,
        #[command(flatten)]
        connection: Connection,
    },
    /// Evaluate a C condition expression once; exit 0 if true, exit 5 if false.
    Assert {
        /// Condition expression such as "g_err == 0".
        expr: String,
        /// ELF file providing symbols (standalone mode).
        #[arg(long)]
        elf: Option<PathBuf>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Capture one or more expressions over HSS or polling to CSV / .hlrec / .jsonl.
    Capture(CaptureArgs),
    /// Convert an `.hlrec` recording file to CSV without a probe.
    Export {
        /// Source `.hlrec` (or legacy `.jlrec`) file.
        hlrec: PathBuf,
        /// Output CSV path.
        #[arg(long)]
        csv: PathBuf,
        /// Zero-order hold across mixed-rate series.
        #[arg(long)]
        zoh: bool,
        /// Optional series name filter (repeatable).
        #[arg(long)]
        series: Vec<String>,
        /// Emit absolute timestamps instead of t=0 relative seconds.
        #[arg(long)]
        absolute_time: bool,
    },
    /// Capture RTT terminal output on a channel.
    Rtt(RttArgs),
    /// Forward a raw JSON-RPC method to the running daemon over HTTP.
    Rpc {
        method: String,
        /// Optional JSON object parameters (defaults to `{}`).
        #[arg(default_value = "{}")]
        params: String,
    },
    /// Discover project settings or initialize `.haltd/project.yaml`.
    Project {
        /// Project root directory (defaults to current working directory).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[command(subcommand)]
        action: Option<ProjectCommand>,
    },
    /// Manage the bundled AI workflow skill (`skills/haltd/`).
    Skill {
        #[command(subcommand)]
        action: SkillCommand,
    },
    /// List FreeRTOS tasks. Without --halt the target keeps running and the
    /// snapshot may be inconsistent.
    Tasks {
        /// ELF file providing FreeRTOS kernel symbols (optional when daemon is active).
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Stop the core during the snapshot, restoring it afterwards.
        #[arg(long)]
        halt: bool,
        /// Print each task's call stack; implies --halt.
        #[arg(long)]
        backtrace: bool,
        /// Run to a hardware breakpoint on this function first; implies --halt.
        #[arg(long, value_name = "FUNCTION")]
        break_at: Option<String>,
        /// Save a JSON snapshot of core registers, SCS state, MSP/PSP RAM, and unwound stack; implies --halt.
        #[arg(long, value_name = "FILE")]
        dump_stack: Option<PathBuf>,
        /// Wait up to this duration (e.g. 60s) for WebUI approval when daemon is connected.
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// Run the background process that owns the probe.
    Serve {
        #[arg(long)]
        dap_port: Option<u16>,
        /// Exit after this long unused; 0 keeps running, as for a system service.
        #[arg(long, default_value_t = server::daemon::DEFAULT_IDLE_SECS)]
        idle_exit_secs: u64,
        /// Ensure the background daemon is running and reachable, then exit.
        #[arg(long)]
        ensure: bool,
    },
    /// Debug Adapter Protocol on stdio, forwarded to the background process.
    Dap {
        #[arg(long)]
        dap_port: Option<u16>,
    },
    /// Load an ELF and inspect symbols, layouts, or section sizes; no probe is needed.
    Symbols {
        /// Firmware ELF path (defaults to `target.elf` in `.haltd/project.yaml`).
        elf: Option<PathBuf>,
        /// Rebuild the index, ignoring the cache.
        #[arg(long)]
        no_cache: bool,
        /// Names of globals or functions to look up.
        #[arg(long)]
        lookup: Vec<String>,
        /// Inspect an expression's offline type tree and exact addresses.
        #[arg(long)]
        inspect: Option<String>,
        /// Maximum expansion depth for --inspect.
        #[arg(long, default_value_t = 3)]
        depth: usize,
        /// Maximum children per struct/array node for --inspect.
        #[arg(long, default_value_t = 128)]
        max_children: usize,
        /// Disambiguate scoped candidate expressions in priority order.
        #[arg(long, num_args = 1..)]
        resolve: Vec<String>,
        /// List global/static variables in the ELF.
        #[arg(long)]
        list: bool,
        /// Optional substring filter for --list.
        #[arg(long)]
        filter: Option<String>,
        /// Maximum items returned by --list.
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Report Flash/RAM section sizes and largest globals/functions.
        #[arg(long)]
        sizes: bool,
        /// Number of top symbols shown by --sizes.
        #[arg(long, default_value_t = 20)]
        top: usize,
        /// Emit full PT_LOAD region usage and DWARF-attributed symbol memory map.
        #[arg(long)]
        map: bool,
        /// Target device name used to resolve hardware memory regions for --map.
        #[arg(long)]
        device: Option<String>,
        /// Maximum symbols returned by --map (0 = unlimited).
        #[arg(long, default_value_t = 2000)]
        max_symbols: usize,
    },
    /// Offline signal analysis, read-only operators, and anchored run diffs (no probe needed).
    Analyze {
        #[command(subcommand)]
        action: AnalyzeCommand,
    },
    /// Offline official Tool capability/help verification and Pack support matrix (no probe needed).
    Tool {
        #[command(subcommand)]
        action: ToolCommand,
    },
    /// Offline cross-version format compatibility checks and frozen minimal public surface (no probe needed).
    Compat {
        #[command(subcommand)]
        action: CompatCommand,
    },
    /// Unified plugin scaffold, discovery, and zero-hardware self-test (`haltd-plugin.yaml`).
    Plugin {
        #[command(subcommand)]
        action: PluginCommand,
    },
    /// Resolve or fetch CMSIS-SVD peripheral description files.
    Svd {
        #[command(subcommand)]
        action: SvdCommand,
    },
    /// Discover or inspect debug probes without attaching to a target.
    Probe {
        #[command(subcommand)]
        action: ProbeCommand,
    },
    /// Search the combined J-Link and probe-rs catalogs; no probe is needed.
    Devices {
        /// Metadata source: all (combined), jlink, or probe-rs (no DLL).
        #[arg(long, default_value = "all")]
        source: server::probe_factory::CatalogSource,
        /// Case-insensitive name, package or family search (not an attach selector).
        #[arg(long)]
        filter: Option<String>,
        /// Describe a single device's memory regions, flash algorithms, and debug overlay.
        #[arg(long)]
        describe: Option<String>,
        /// Path of the J-Link library (libjlinkarm.so or JLink_x64.dll).
        #[arg(long, env = "HALTD_DLL")]
        dll: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ProbeCommand {
    /// Inspect a local XR-DAP probe without opening an SWD session.
    #[cfg(feature = "xrdap")]
    #[command(subcommand)]
    Xrdap(crate::wifi::XrdapCommand),
    /// List local probes, optionally including XR-DAP probes on the LAN.
    List {
        /// Also browse the LAN for XR-DAP probes via mDNS.
        #[arg(long)]
        lan: bool,
        /// LAN discovery time in milliseconds (200–5000, default 1500). Does not enable --lan.
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Validate and save machine-local probe selection into `.haltd/local.yaml`.
    Select {
        /// Project root directory (defaults to current working directory).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Probe backend (`auto`, `jlink`, `probe-rs`, `xrdap`).
        #[arg(long, required_unless_present = "auto")]
        kind: Option<String>,
        /// Probe selector (e.g. `69402581`, `usb:SN`, `mdns:SN`, `tcp:host:3241`).
        #[arg(long, alias = "serial", default_value = "")]
        selector: String,
        /// Shorthand for `--kind auto` (use local USB automatic discovery).
        #[arg(long, conflicts_with_all = ["kind", "selector"])]
        auto: bool,
        /// Preview changes without touching `.haltd/local.yaml`.
        #[arg(long)]
        dry_run: bool,
        /// Expected hash of `.haltd/local.yaml` from a prior `--dry-run` (optimistic lock).
        #[arg(long)]
        expected_hash: Option<String>,
    },
    /// Manage Linux USB udev permission rules for XR-DAP, CMSIS-DAP v2, and ST-Link.
    #[command(subcommand)]
    Udev(crate::udev::UdevCommand),
}

#[derive(Subcommand)]
pub(crate) enum ProjectCommand {
    /// Initialize `.haltd/project.yaml`, optional `.haltd/local.yaml`, and `.haltd/.gitignore`.
    Init {
        /// Project root directory (defaults to current working directory).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Target device name (e.g. STM32H723VG).
        #[arg(long)]
        device: Option<String>,
        /// Firmware ELF path (stored relative to project root when inside it).
        #[arg(long)]
        elf: Option<PathBuf>,
        /// Transport interface (`SWD` or `JTAG`).
        #[arg(long)]
        interface: Option<String>,
        /// Interface clock in kHz.
        #[arg(long)]
        speed: Option<u32>,
        /// Probe backend (`auto`, `jlink`, `probe-rs`, `xrdap`) written to gitignored `.haltd/local.yaml`.
        #[arg(long)]
        probe: Option<ProbeKind>,
        /// Personal probe selector or serial number (written to gitignored `.haltd/local.yaml`).
        #[arg(long, alias = "selector")]
        serial: Option<String>,
        /// Personal J-Link shared library path (written to gitignored `.haltd/local.yaml`).
        #[arg(long)]
        dll: Option<PathBuf>,
        /// Build command stored under `build.command`.
        #[arg(long)]
        build: Option<String>,
        /// Overwrite existing `.haltd/project.yaml`.
        #[arg(long)]
        force: bool,
    },
    /// Patch `.haltd/project.yaml` and/or `.haltd/local.yaml` while preserving comments.
    Set {
        /// Project root directory (defaults to current working directory).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Optional JSON object `{ "project": {...}, "local": {...} }` for batch edits.
        #[arg(long)]
        patch_json: Option<String>,
        /// Target device name (e.g. STM32H723VG).
        #[arg(long)]
        device: Option<String>,
        /// Firmware ELF path (stored relative to project root when inside it).
        #[arg(long)]
        elf: Option<String>,
        /// Interface clock in kHz or `auto`.
        #[arg(long)]
        speed: Option<String>,
        /// Flash policy (`changed`, `always`, `never`).
        #[arg(long)]
        flash: Option<String>,
        /// Probe backend (`auto`, `jlink`, `probe-rs`, `xrdap`) written to `.haltd/local.yaml`.
        #[arg(long)]
        probe: Option<String>,
        /// Probe selector or serial written to `.haltd/local.yaml`.
        #[arg(long, alias = "selector")]
        serial: Option<String>,
        /// Personal J-Link DLL override written to `.haltd/local.yaml`.
        #[arg(long)]
        dll: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum SvdCommand {
    /// Resolve local/cached SVD path and remote candidate URLs for a device.
    Resolve {
        /// Target device name (e.g. STM32H723VG).
        device: String,
        /// Optional configured SVD file path from project config.
        #[arg(long)]
        configured: Option<PathBuf>,
        /// Optional manufacturer hint (e.g. Nordic, NXP).
        #[arg(long)]
        manufacturer: Option<String>,
        /// Optional mirror prefix prepended to raw GitHub URLs.
        #[arg(long)]
        mirror: Option<String>,
    },
    /// Download and cache an official CMSIS-SVD file for a device.
    Fetch {
        /// Target device name (e.g. STM32H723VG).
        device: String,
        /// Optional manufacturer hint.
        #[arg(long)]
        manufacturer: Option<String>,
        /// Optional mirror prefix prepended to raw GitHub URLs.
        #[arg(long)]
        mirror: Option<String>,
        /// Ignore existing local cache and re-download.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum SkillCommand {
    /// Install the embedded `skills/haltd/` bundle for a supported agent or custom directory.
    Install {
        /// Target agent (`claude`, `agents`, `codex`, `cursor`, `gemini`, `copilot`, `windsurf`, `opencode`).
        #[arg(
            long,
            value_enum,
            required_unless_present = "path",
            conflicts_with = "path"
        )]
        target: Option<SkillTarget>,
        /// Install under the user's home directory instead of the project directory.
        #[arg(long, conflicts_with = "path")]
        global: bool,
        /// Target project directory when installing locally.
        #[arg(long, conflicts_with_all = ["global", "path"])]
        dir: Option<PathBuf>,
        /// Custom destination directory for the `haltd` skill bundle (e.g. `~/.gemini/antigravity/skills/haltd`).
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
        /// Overwrite existing files.
        #[arg(long)]
        force: bool,
    },
    /// Verify whether installed `haltd` skill version and files match this `haltd` binary.
    Check {
        /// Check only a specific agent target (auto-discovers local and global installs when omitted).
        #[arg(long, value_enum, conflicts_with = "path")]
        target: Option<SkillTarget>,
        /// Scope discovery/check to user home directory installs only.
        #[arg(long, conflicts_with_all = ["dir", "path"])]
        global: bool,
        /// Scope discovery/check to a specific project directory only.
        #[arg(long, conflicts_with = "path")]
        dir: Option<PathBuf>,
        /// Check a custom skill directory directly.
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
    },
    /// Update installed `haltd` skill bundle(s) to match this `haltd` binary version.
    Update {
        /// Update a specific agent target.
        #[arg(long, value_enum, conflicts_with = "path")]
        target: Option<SkillTarget>,
        /// Scope update to user home directory installs.
        #[arg(long, conflicts_with_all = ["dir", "path"])]
        global: bool,
        /// Scope update to a specific project directory.
        #[arg(long, conflicts_with = "path")]
        dir: Option<PathBuf>,
        /// Update a custom skill directory directly.
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
        /// Update all discovered installed copies when multiple locations exist.
        #[arg(long)]
        all: bool,
        /// Force overwrite even if installed skill is newer than this `haltd` binary or not yet installed.
        #[arg(long)]
        force: bool,
    },
}

pub(crate) fn wants_json_from_args() -> bool {
    std::env::args_os().any(|arg| arg == "--json")
}
