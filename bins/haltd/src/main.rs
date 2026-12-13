mod capture;
mod cli_error;
mod daemon_client;
mod project;
mod record_cmd;
mod skill;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use engine::fault;
use engine::rtos::freertos::{FreeRtos, TaskState};
use probe_api::{
    AccessWidth, BpKind, ConnectCfg, Interface, Probe, ProbeConfig, ProbeError, ProbeExt,
    ProbeInfo, ProbeKind, Progress, Reg, ResetKind, TargetInfo, DEFAULT_SPEED_KHZ,
};
use serde_json::{json, Value};
use symbols::{
    CoreRegisters, FormatOptions, FrameKind, FrameRegisters, LoadOptions, Located, MemoryReader,
    Place, StackFrame, SymbolDb, UnwindStopReason,
};

use crate::capture::{run_capture, run_export, run_rtt, CaptureArgs, RttArgs};
use crate::cli_error::{exit_code, parse_duration, CliError};
use crate::daemon_client::{resolve_daemon, DaemonClient};
use crate::project::{
    discover_project, init_project, print_init_project, print_project, InitProjectOptions,
};
use crate::record_cmd::{run_record, RecordCommand};
use crate::skill::{install_skill, SkillTarget};

const BREAKPOINT_TIMEOUT: Duration = Duration::from_secs(3);

/// J-Link debug backend for STM32.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Log filter, e.g. "info" or "jlink=trace".
    #[arg(long, global = true, default_value = "warn", env = "HALTD_LOG")]
    log: String,
    /// Emit machine-readable JSON on stdout.
    #[arg(long, global = true)]
    json: bool,
    /// HTTP and WebSocket port of the haltd daemon.
    #[arg(long, global = true, default_value_t = server::DEFAULT_PORT, env = "HALTD_PORT")]
    port: u16,
    /// Never forward commands to a running daemon; fail with exit code 6 if busy.
    #[arg(long, global = true)]
    no_daemon: bool,
    /// Extra Lua visualizer rule file(s) (repeatable; overrides `.haltd/` and built-ins).
    #[arg(long = "visualizer", global = true, value_name = "FILE")]
    visualizers: Vec<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
        #[command(flatten)]
        connection: Connection,
    },
    /// Halt the target core.
    Halt {
        #[command(flatten)]
        connection: Connection,
    },
    /// Resume the target core.
    Go {
        #[command(flatten)]
        connection: Connection,
    },
    /// Reset the target core.
    Reset {
        /// Stay halted at the reset vector.
        #[arg(long)]
        halt: bool,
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
    /// Inspect, snapshot, export, and prune `.haltd/recordings/`.
    Record {
        #[command(subcommand)]
        action: RecordCommand,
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
        #[command(flatten)]
        connection: Connection,
    },
    /// Run the background process that owns the probe.
    Serve {
        #[arg(long, default_value_t = server::DEFAULT_PORT + server::DAP_PORT_OFFSET)]
        dap_port: u16,
        /// Exit after this long unused; 0 keeps running, as for a system service.
        #[arg(long, default_value_t = 30)]
        idle_exit_secs: u64,
        /// Ensure the background daemon is running and reachable, then exit.
        #[arg(long)]
        ensure: bool,
    },
    /// Debug Adapter Protocol on stdio, forwarded to the background process.
    Dap {
        #[arg(long, default_value_t = server::DEFAULT_PORT + server::DAP_PORT_OFFSET)]
        dap_port: u16,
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
    },
    /// List target devices known to the J-Link library; no probe is needed.
    Devices {
        /// Case-insensitive substring filter on device name (e.g. "STM32").
        #[arg(long)]
        filter: Option<String>,
        /// Path of the J-Link library (libjlinkarm.so or JLink_x64.dll).
        #[arg(long, env = "HALTD_DLL")]
        dll: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// Initialize `.haltd/project.yaml`, optional `.haltd/local.yaml`, and `.haltd/.gitignore`.
    Init {
        /// Project root directory (defaults to current working directory).
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Target J-Link device name (e.g. STM32H723VG).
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
}

#[derive(Subcommand)]
enum SkillCommand {
    /// Install the embedded `skills/haltd/` bundle into `.claude/skills/haltd/` or `.agents/skills/haltd/`.
    Install {
        #[arg(long, value_enum)]
        target: SkillTarget,
        /// Install under the user's home directory instead of the project directory.
        #[arg(long)]
        global: bool,
        /// Target project directory when installing locally.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Overwrite existing files.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum InterfaceArg {
    Swd,
    Jtag,
}

#[derive(Args)]
pub struct Connection {
    #[arg(long, env = "HALTD_DEVICE")]
    pub device: Option<String>,
    #[arg(long, value_enum)]
    pub interface: Option<InterfaceArg>,
    /// Interface clock in kHz.
    #[arg(long)]
    pub speed: Option<u32>,
    /// Probe backend (`auto`, `jlink`, `probe-rs`, `xrdap`).
    #[arg(long, env = "HALTD_PROBE")]
    pub probe: Option<ProbeKind>,
    /// Probe selector or serial number, when several probes are attached.
    #[arg(long, alias = "selector")]
    pub serial: Option<String>,
    /// Path of the J-Link library (libjlinkarm.so or JLink_x64.dll).
    #[arg(long, env = "HALTD_DLL")]
    pub dll: Option<PathBuf>,
}

fn find_workspace_from_hint(hint: Option<&Path>) -> Option<PathBuf> {
    hint.and_then(engine::project::find_haltd_workspace)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|cwd| engine::project::find_haltd_workspace(&cwd))
        })
}

pub(crate) fn resolve_project_elf(explicit: Option<&Path>) -> Result<Option<PathBuf>, CliError> {
    if let Some(path) = explicit {
        return Ok(Some(path.to_path_buf()));
    }
    let Some(ws) = find_workspace_from_hint(None) else {
        return Ok(None);
    };
    let cfg = engine::project::ProjectConfig::load_workspace(&ws).map_err(CliError::usage)?;
    Ok(cfg
        .target
        .elf
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| engine::project::resolve_workspace_path(&ws, raw)))
}

impl Connection {
    pub(crate) fn resolve_in(
        &self,
        hint: Option<&Path>,
    ) -> Result<(ConnectCfg, ProbeConfig), CliError> {
        let project = match find_workspace_from_hint(hint) {
            Some(ws) => {
                Some(engine::project::ProjectConfig::load_workspace(&ws).map_err(CliError::usage)?)
            }
            None => None,
        };
        let target = project.as_ref().map(|p| &p.target);

        let device = self
            .device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                target
                    .and_then(|t| t.device.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "STM32H723VG".to_owned());

        let interface = match self.interface {
            Some(InterfaceArg::Swd) => Interface::Swd,
            Some(InterfaceArg::Jtag) => Interface::Jtag,
            None => match target
                .and_then(|t| t.interface.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) if raw.eq_ignore_ascii_case("swd") => Interface::Swd,
                Some(raw) if raw.eq_ignore_ascii_case("jtag") => Interface::Jtag,
                Some(other) => {
                    return Err(CliError::usage(format!(
                        "invalid target.interface {other:?} in .haltd/project.yaml"
                    )));
                }
                None => Interface::Swd,
            },
        };

        let speed_khz = match self.speed {
            Some(khz) => khz,
            None => match target.and_then(|t| t.speed.as_ref()) {
                Some(setting) => setting.to_khz().map_err(CliError::usage)?,
                None => DEFAULT_SPEED_KHZ,
            },
        };

        let mut probe = project
            .as_ref()
            .map(engine::project::ProjectConfig::effective_probe_config)
            .unwrap_or_default();
        if let Some(kind) = self.probe {
            probe.kind = kind;
        }
        if let Some(selector) = self
            .serial
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            probe.selector = Some(selector.to_owned());
        }
        if let Some(dll) = self.dll.clone() {
            probe.dll = Some(dll);
        }

        Ok((
            ConnectCfg {
                device,
                interface,
                speed_khz,
            },
            probe,
        ))
    }

    pub(crate) fn open_probe_with_hint(
        &self,
        hint: Option<&Path>,
    ) -> Result<Box<dyn Probe>, CliError> {
        let (_, opts) = self.resolve_in(hint)?;
        server::probe_factory::open_probe(&opts)
            .context("cannot open probe")
            .map_err(CliError::from_anyhow)
    }

    pub fn config(&self) -> ConnectCfg {
        self.resolve_in(None)
            .map(|(cfg, _)| cfg)
            .unwrap_or_else(|_| ConnectCfg {
                device: self
                    .device
                    .clone()
                    .unwrap_or_else(|| "STM32H723VG".to_owned()),
                interface: match self.interface {
                    Some(InterfaceArg::Jtag) => Interface::Jtag,
                    _ => Interface::Swd,
                },
                speed_khz: self.speed.unwrap_or(DEFAULT_SPEED_KHZ),
            })
    }

    pub(crate) fn connect_with_hint(
        &self,
        hint: Option<&Path>,
    ) -> Result<Box<dyn Probe>, CliError> {
        let (config, opts) = self.resolve_in(hint)?;
        let mut probe = server::probe_factory::open_probe(&opts)
            .context("cannot open probe")
            .map_err(CliError::from_anyhow)?;
        probe
            .connect(&config)
            .with_context(|| {
                format!(
                    "cannot connect to {} via {} at {} kHz",
                    config.device,
                    match config.interface {
                        Interface::Swd => "SWD",
                        Interface::Jtag => "JTAG",
                    },
                    config.speed_khz
                )
            })
            .map_err(CliError::from_anyhow)?;
        Ok(probe)
    }

    pub fn connect(&self) -> Result<Box<dyn Probe>, CliError> {
        self.connect_with_hint(None)
    }
}

struct ProbeMemory<'a>(&'a mut dyn Probe);

impl MemoryReader for ProbeMemory<'_> {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        self.0
            .read_mem(addr, buf, AccessWidth::Auto)
            .map_err(|e| e.to_string())
    }
}

struct LocalFrameMemory<'a> {
    probe: &'a mut dyn Probe,
    synthetic: Vec<u8>,
}

const LOCAL_SYNTHETIC_BASE: u32 = 0xFFF0_0000;

impl MemoryReader for LocalFrameMemory<'_> {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        if addr >= LOCAL_SYNTHETIC_BASE {
            let start = (addr - LOCAL_SYNTHETIC_BASE) as usize;
            let slice = self
                .synthetic
                .get(start..start + buf.len())
                .ok_or_else(|| "synthetic local out of bounds".to_owned())?;
            buf.copy_from_slice(slice);
            return Ok(());
        }
        self.probe
            .read_mem(addr, buf, AccessWidth::Auto)
            .map_err(|e| e.to_string())
    }
}

fn wants_json_from_args() -> bool {
    std::env::args_os().any(|arg| arg == "--json")
}

fn main() {
    let want_json = wants_json_from_args();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            if err.exit_code() == 0 {
                let _ = err.print();
                std::process::exit(exit_code::OK);
            }
            if want_json {
                CliError::usage(err.to_string().trim().to_owned()).emit_and_exit(true);
            } else {
                let _ = err.print();
                std::process::exit(exit_code::USAGE);
            }
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(&cli.log))
        .with_writer(std::io::stderr)
        .init();

    let json_flag = cli.json;
    if let Err(err) = dispatch(cli) {
        err.emit_and_exit(json_flag);
    }
}

fn dispatch(cli: Cli) -> Result<(), CliError> {
    let port = cli.port;
    let no_daemon = cli.no_daemon;
    let json = cli.json;
    let visualizers = cli.visualizers;

    match cli.command {
        Command::Info {
            connection,
            no_target,
            fault,
            elf,
            dump_stack,
        } => info(
            &connection,
            no_target,
            fault,
            elf.as_deref(),
            dump_stack.as_deref(),
            port,
            no_daemon,
            json,
        ),
        Command::Flash {
            file,
            connection,
            no_run,
        } => flash(file.as_deref(), &connection, no_run, port, no_daemon, json),
        Command::Read {
            target,
            elf,
            count,
            width,
            connection,
        } => {
            let width: usize = width
                .parse()
                .map_err(|_| CliError::usage("invalid width"))?;
            read(
                &target,
                elf.as_deref(),
                count,
                width,
                &visualizers,
                &connection,
                port,
                no_daemon,
                json,
            )
        }
        Command::Write {
            target,
            value,
            elf,
            width,
            yes,
            connection,
        } => {
            let width: usize = width
                .parse()
                .map_err(|_| CliError::usage("invalid width"))?;
            write_cmd(
                &target,
                &value,
                elf.as_deref(),
                width,
                yes,
                &visualizers,
                &connection,
                port,
                no_daemon,
                json,
            )
        }
        Command::Halt { connection } => {
            run_control("target.halt", &connection, port, no_daemon, json)
        }
        Command::Go { connection } => run_control("target.go", &connection, port, no_daemon, json),
        Command::Reset { halt, connection } => reset_cmd(&connection, halt, port, no_daemon, json),
        Command::BreakAt {
            target,
            elf,
            timeout,
            locals,
            backtrace,
            resume,
            connection,
        } => break_at_cmd(
            &target,
            elf.as_deref(),
            &timeout,
            locals,
            backtrace,
            resume,
            &connection,
            port,
            no_daemon,
            json,
        ),
        Command::WaitFor {
            expr,
            elf,
            timeout,
            interval,
            connection,
        } => wait_for_cmd(
            &expr,
            elf.as_deref(),
            &timeout,
            &interval,
            &visualizers,
            &connection,
            port,
            no_daemon,
            json,
        ),
        Command::Assert {
            expr,
            elf,
            connection,
        } => assert_cmd(
            &expr,
            elf.as_deref(),
            &visualizers,
            &connection,
            port,
            no_daemon,
            json,
        ),
        Command::Capture(args) => run_capture(&args, &visualizers, port, no_daemon, json),
        Command::Export {
            hlrec,
            csv,
            zoh,
            series,
            absolute_time,
        } => run_export(&hlrec, &csv, zoh, &series, absolute_time, json),
        Command::Rtt(args) => run_rtt(&args, port, no_daemon, json),
        Command::Rpc { method, params } => rpc_cmd(port, &method, &params, json),
        Command::Project { dir, action } => match action {
            None => {
                let summary = discover_project(&dir)?;
                print_project(&summary, json)
            }
            Some(ProjectCommand::Init {
                dir: init_dir,
                device,
                elf,
                interface,
                speed,
                probe,
                serial,
                dll,
                build,
                force,
            }) => {
                let target_dir = if init_dir == Path::new(".") && dir != Path::new(".") {
                    &dir
                } else {
                    &init_dir
                };
                let result = init_project(
                    target_dir,
                    &InitProjectOptions {
                        device,
                        elf: elf.map(|p| p.to_string_lossy().into_owned()),
                        interface,
                        speed,
                        probe_kind: probe,
                        serial,
                        dll: dll.map(|p| p.to_string_lossy().into_owned()),
                        build_command: build,
                        force,
                    },
                )?;
                print_init_project(&result, json)
            }
        },
        Command::Record { action } => run_record(&action, json),
        Command::Skill { action } => match action {
            SkillCommand::Install {
                target,
                global,
                dir,
                force,
            } => install_skill(target, global, dir.as_deref(), force, json),
        },
        Command::Tasks {
            elf,
            halt,
            backtrace,
            break_at,
            dump_stack,
            connection,
        } => {
            if dump_stack.is_none() && break_at.is_none() {
                if let Some(daemon) = resolve_daemon(port, no_daemon)? {
                    let reply = daemon.call(
                        "target.tasks",
                        json!({
                            "halt": halt || backtrace,
                            "backtrace": backtrace,
                        }),
                        Duration::from_secs(10),
                    )?;
                    return print_tasks_reply(&reply, backtrace, json);
                }
            } else {
                let _ = resolve_daemon(port, true)?;
            }
            let resolved = resolve_project_elf(elf.as_deref())?;
            let elf = resolved.ok_or_else(|| {
                CliError::usage("`haltd tasks` requires --elf or target.elf in .haltd/project.yaml")
            })?;
            tasks(
                &elf,
                halt || backtrace || break_at.is_some() || dump_stack.is_some(),
                backtrace,
                break_at.as_deref(),
                dump_stack.as_deref(),
                &connection,
                json,
            )
        }
        Command::Serve {
            dap_port,
            idle_exit_secs,
            ensure,
        } => {
            if ensure {
                server::bridge::ensure_daemon(port, dap_port)
                    .map_err(|e| CliError::target(e.to_string()))?;
                if json {
                    println!("{}", json!({"ok": true, "port": port, "dapPort": dap_port}));
                } else {
                    println!("daemon ready on http://127.0.0.1:{port} (DAP {dap_port})");
                }
                Ok(())
            } else {
                let idle_limit = (idle_exit_secs > 0).then(|| Duration::from_secs(idle_exit_secs));
                server::daemon::serve(port, dap_port, idle_limit)
                    .map_err(|e| CliError::target(e.to_string()))
            }
        }
        Command::Dap { dap_port } => {
            server::bridge::run(dap_port).map_err(|e| CliError::target(e.to_string()))
        }
        Command::Symbols {
            elf,
            no_cache,
            lookup,
            inspect,
            depth,
            max_children,
            resolve,
            list,
            filter,
            limit,
            sizes,
            top,
        } => symbols_report(
            elf.as_deref(),
            no_cache,
            &lookup,
            inspect.as_deref(),
            depth,
            max_children,
            &resolve,
            list,
            filter.as_deref(),
            limit,
            sizes,
            top,
            &visualizers,
            json,
        ),
        Command::Devices { filter, dll } => devices_report(filter.as_deref(), json, dll),
    }
}

fn write_gate_confirmed(yes: bool) -> Result<(), CliError> {
    if yes || std::env::var("HALTD_ALLOW_WRITE").as_deref() == Ok("1") {
        return Ok(());
    }
    Err(CliError::write_gate(
        "refusing to write target memory without --yes or HALTD_ALLOW_WRITE=1",
    ))
}

fn print_probe(info: &ProbeInfo) {
    println!("Probe");
    println!("  product      {}", info.product);
    println!("  serial       {}", info.serial.as_deref().unwrap_or("-"));
    println!("  firmware     {}", info.firmware);
    println!("  hardware     {}", info.hardware_version);
    println!("  DLL          V{}", info.dll_version);
    println!("  caps         {:#010x}", info.caps);
    println!("  capabilities {}", info.cap_names.join(" "));
    if !info.missing_symbols.is_empty() {
        println!("  missing      {}", info.missing_symbols.join(" "));
    }
}

fn print_target(target: &TargetInfo) {
    println!("Target");
    println!("  device       {}", target.device);
    println!("  speed        {} kHz", target.speed_khz);
    println!("  CPUID        {:#010x}", target.cpuid);
    println!("  HW breakpoints {}", target.hw_breakpoints);
    println!(
        "  state        {}",
        if target.halted { "halted" } else { "running" }
    );
}

fn decode_fault_standalone(probe: &mut dyn Probe, elf: Option<&Path>) -> Result<Value, CliError> {
    let regs = fault::FaultRegisters::read(probe)?;
    let causes = fault::decode_causes(&regs);
    let address = fault::fault_address(&regs);
    let imprecise = fault::is_imprecise(&regs);
    let halted = probe.is_halted().unwrap_or(false);

    let mut exception = 0u32;
    let mut pc_val = None;
    let mut func_name = None;
    let mut file_loc = None;

    if halted {
        if let Ok(core) = current_registers(probe) {
            exception = core.xpsr & 0x1FF;
            if let Some(elf_path) = elf {
                if let Ok(db) = SymbolDb::load(elf_path, &LoadOptions::default()) {
                    if let Ok(frames) = db.unwind(&core, &mut ProbeMemory(probe)) {
                        let boundary = frames
                            .iter()
                            .position(|f| matches!(f.kind, FrameKind::Exception { .. }));
                        let site = boundary
                            .and_then(|idx| frames.get(idx + 1))
                            .or(frames.first());
                        if let Some(frame) = site {
                            pc_val = Some(frame.pc);
                            func_name = frame
                                .function
                                .clone()
                                .or_else(|| db.function_at(frame.lookup_pc).map(|f| f.name));
                            file_loc = db.line_at(frame.lookup_pc).ok().flatten();
                        }
                    }
                }
            }
        }
    }

    let summary = if causes.is_empty() && exception == 0 {
        "No latched fault bits".to_owned()
    } else {
        fault::summarize(if exception == 0 { 3 } else { exception }, &regs)
    };
    let causes_json: Vec<Value> = causes
        .iter()
        .map(|c| json!({"register": c.register, "name": c.name, "meaning": c.meaning}))
        .collect();
    let mut out = json!({
        "exception": exception,
        "name": if exception == 0 { "None".to_owned() } else { fault::exception_name(exception) },
        "summary": summary,
        "causes": causes_json,
        "imprecise": imprecise,
        "cfsr": format!("{:#010x}", regs.cfsr),
        "hfsr": format!("{:#010x}", regs.hfsr),
        "mmfar": format!("{:#010x}", regs.mmfar),
        "bfar": format!("{:#010x}", regs.bfar),
        "afsr": format!("{:#010x}", regs.afsr),
        "halted": halted,
    });
    if let Some((reg, addr)) = address {
        out["address"] = json!({"register": reg, "value": format!("{addr:#010x}")});
    }
    if let Some(pc) = pc_val {
        out["pc"] = json!(format!("{pc:#010x}"));
    }
    if let Some(f) = func_name {
        out["function"] = json!(f);
    }
    if let Some(loc) = file_loc {
        out["file"] = json!(loc.file);
        out["line"] = json!(loc.line);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn info(
    connection: &Connection,
    no_target: bool,
    fault_mode: bool,
    elf: Option<&Path>,
    dump_stack: Option<&Path>,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        let mut status = daemon.status().clone();
        if fault_mode {
            let fault_val = daemon.call("session.fault", json!({}), Duration::from_secs(5))?;
            status["fault"] = fault_val;
        }
        if json_out {
            let mut out = status;
            out["ok"] = json!(true);
            out["viaDaemon"] = json!(true);
            println!("{out}");
        } else {
            println!(
                "Daemon connected on port {port}: {}",
                status["device"].as_str().unwrap_or("target")
            );
            if let Some(f) = status.get("fault") {
                println!("Fault: {}", f["summary"].as_str().unwrap_or("unknown"));
            }
        }
        return Ok(());
    }

    let mut probe = connection.open_probe_with_hint(elf)?;
    let pinfo = probe.info();
    if !json_out {
        print_probe(&pinfo);
    }
    if no_target {
        if json_out {
            println!(
                "{}",
                json!({"ok": true, "probe": pinfo, "target": Value::Null})
            );
        }
        return Ok(());
    }

    let (cfg, _) = connection.resolve_in(elf)?;
    let target_res = probe.connect(&cfg);
    let mut target_json = Value::Null;
    let mut target_err = None;
    let mut fault_json_val = None;

    match target_res {
        Ok(target) => {
            if !json_out {
                print_target(&target);
            }
            target_json = json!(target);
            if fault_mode {
                let resolved = resolve_project_elf(elf)?;
                let f = decode_fault_standalone(probe.as_mut(), resolved.as_deref())?;
                if !json_out {
                    println!("Fault\n  {}", f["summary"].as_str().unwrap_or(""));
                }
                fault_json_val = Some(f);
            }
            if let Some(path) = dump_stack {
                write_stack_dump(probe.as_mut(), path, None)?;
                if !json_out {
                    println!("wrote stack dump to {}", path.display());
                }
            }
        }
        Err(error) => {
            let msg = error.to_string();
            if !json_out {
                println!("Target\n  not connected: {msg}");
            }
            target_err = Some(msg);
        }
    }
    if json_out {
        let mut out = json!({
            "ok": true,
            "probe": pinfo,
            "target": target_json,
            "targetError": target_err,
            "dumpStack": dump_stack,
        });
        if let Some(f) = fault_json_val {
            out["fault"] = f;
        }
        println!("{out}");
    }
    Ok(())
}

fn flash(
    file: Option<&Path>,
    connection: &Connection,
    no_run: bool,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let resolved = resolve_project_elf(file)?;
    let file = resolved.as_deref().ok_or_else(|| {
        CliError::usage(
            "`haltd flash` requires a firmware file or target.elf in .haltd/project.yaml",
        )
    })?;
    if !file.is_file() {
        return Err(CliError::usage(format!("{} is not a file", file.display())));
    }
    let abs_file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());

    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        let started = Instant::now();
        daemon.call(
            "flash.reload",
            json!({ "elf": abs_file }),
            Duration::from_secs(60),
        )?;
        if no_run {
            let _ = daemon.call("target.halt", json!({}), Duration::from_secs(5));
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "viaDaemon": true,
                    "file": abs_file,
                    "elapsedMs": elapsed_ms,
                    "state": if no_run { "halted" } else { "running" },
                })
            );
        } else {
            println!(
                "download finished via daemon in {} ms; target {}",
                elapsed_ms,
                if no_run { "halted" } else { "running" }
            );
        }
        return Ok(());
    }

    let mut probe = connection.connect_with_hint(Some(file))?;
    let stats = probe
        .flash_backend()
        .ok_or_else(|| ProbeError::Unsupported("flash download".to_owned()))?
        .download(file, &|progress: Progress| {
            eprint!(
                "\r{:<12} {:>3}% {:<32}",
                progress.action, progress.percent, progress.item
            );
        })
        .with_context(|| format!("cannot program {}", file.display()))?;
    eprintln!();
    probe.reset(ResetKind::Normal, no_run)?;
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "viaDaemon": false,
                "file": abs_file,
                "elapsedMs": stats.elapsed.as_millis() as u64,
                "state": if no_run { "halted" } else { "running" },
            })
        );
    } else {
        println!(
            "download finished in {:.2?}; target {}",
            stats.elapsed,
            if no_run { "halted" } else { "running" }
        );
    }
    Ok(())
}

pub(crate) fn discover_visualizer_files(elf: Option<&Path>, extra: &[PathBuf]) -> Vec<PathBuf> {
    let ws = std::env::current_dir()
        .ok()
        .and_then(|cwd| engine::project::find_haltd_workspace(&cwd))
        .or_else(|| elf.and_then(engine::project::find_haltd_workspace));
    let mut files = match ws {
        Some(root) => {
            let project_yaml = root.join(".haltd").join("project.yaml");
            let configured = if project_yaml.is_file() {
                engine::project::ProjectConfig::load(&project_yaml)
                    .map(|cfg| cfg.visualizers)
                    .unwrap_or_else(|error| {
                        tracing::warn!("cannot load {}: {error}", project_yaml.display());
                        Vec::new()
                    })
            } else {
                Vec::new()
            };
            engine::project::ProjectConfig::resolve_visualizer_files(&root, &configured)
        }
        None => Vec::new(),
    };
    for path in extra {
        files.retain(|existing| existing != path);
        files.push(path.clone());
    }
    files
}

pub(crate) fn load_visualizers(
    elf: Option<&Path>,
    extra: &[PathBuf],
) -> Result<visualizer::Visualizers, CliError> {
    let rules = visualizer::Visualizers::with_builtin()
        .map_err(|e| CliError::target(format!("cannot start visualizer runtime: {e}")))?;
    let auto_files = discover_visualizer_files(elf, &[]);
    for path in auto_files {
        if extra.iter().any(|e| e == &path) {
            continue;
        }
        if let Err(error) = rules.load_file(&path) {
            tracing::warn!("cannot load {}: {error}", path.display());
        }
    }
    for path in extra {
        rules.load_file(path).map_err(|e| {
            CliError::usage(format!("cannot load visualizer {}: {e}", path.display()))
        })?;
    }
    Ok(rules)
}

pub(crate) fn reload_daemon_visualizers(
    daemon: &DaemonClient,
    extra: &[PathBuf],
) -> Result<(), CliError> {
    if extra.is_empty() {
        return Ok(());
    }
    let files: Vec<String> = extra
        .iter()
        .map(|p| {
            std::fs::canonicalize(p)
                .unwrap_or_else(|_| p.clone())
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    daemon.call(
        "visualizers.reload",
        json!({ "files": files }),
        Duration::from_secs(5),
    )?;
    Ok(())
}

fn parse_address(text: &str) -> Option<u32> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    u32::from_str_radix(digits, 16).ok()
}

#[allow(clippy::too_many_arguments)]
fn read(
    target: &str,
    elf: Option<&Path>,
    count: usize,
    width: usize,
    extra_visualizers: &[PathBuf],
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        reload_daemon_visualizers(&daemon, extra_visualizers)?;
        let mut res = daemon.call(
            "eval.read",
            json!({ "target": target, "count": count, "width": width }),
            Duration::from_secs(5),
        )?;
        if json_out {
            res["ok"] = json!(true);
            res["viaDaemon"] = json!(true);
            println!("{res}");
        } else {
            println!("{target} = {}", res["value"].as_str().unwrap_or(""));
            if let Some(addr) = res["address"].as_str() {
                let ty = res["type"].as_str().unwrap_or("");
                if ty.is_empty() {
                    println!("  (@ {addr})");
                } else {
                    println!("  ({ty} @ {addr})");
                }
            }
        }
        return Ok(());
    }

    if let Some(address) = parse_address(target) {
        let mut probe = connection.connect()?;
        return read_address(probe.as_mut(), address, count, width, json_out);
    }

    let resolved = resolve_project_elf(elf)?;
    let elf = resolved.as_deref().ok_or_else(|| {
        CliError::usage("reading an expression requires --elf or target.elf in .haltd/project.yaml")
    })?;
    let rules = load_visualizers(Some(elf), extra_visualizers)?;
    let db = SymbolDb::load(elf, &LoadOptions::default())
        .with_context(|| format!("cannot load {}", elf.display()))?;
    let mut probe = connection.connect_with_hint(Some(elf))?;
    let result = db.read_expression_virtual(
        target,
        &mut ProbeMemory(probe.as_mut()),
        &FormatOptions::default(),
        Some(&rules),
    )?;
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "viaDaemon": false,
                "target": target,
                "value": result.value,
                "type": result.type_name,
                "address": result.addr.map(|a| format!("{a:#010x}")),
            })
        );
    } else {
        println!("{target} = {}", result.value);
        match result.addr {
            Some(address) => println!("  ({} @ {address:#010x})", result.type_name),
            None => println!("  ({})", result.type_name),
        }
    }
    Ok(())
}

fn parse_raw_int_literal(text: &str, width: usize) -> Result<u64, CliError> {
    let s = text.trim();
    let val: i128 = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16)
            .map_err(|_| CliError::usage(format!("invalid hex literal {text:?}")))?
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2)
            .map_err(|_| CliError::usage(format!("invalid binary literal {text:?}")))?
    } else {
        s.parse::<i128>()
            .map_err(|_| CliError::usage(format!("invalid integer literal {text:?}")))?
    };
    let bits = (width * 8) as u32;
    let max_u = (1i128 << bits) - 1;
    let min_s = -(1i128 << (bits - 1));
    if val < min_s || val > max_u {
        return Err(CliError::usage(format!(
            "{text} does not fit in {bits} bits"
        )));
    }
    Ok((val as u64) & (max_u as u64))
}

#[allow(clippy::too_many_arguments)]
fn write_cmd(
    target: &str,
    value: &str,
    elf: Option<&Path>,
    width: usize,
    yes: bool,
    extra_visualizers: &[PathBuf],
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    write_gate_confirmed(yes)?;

    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        reload_daemon_visualizers(&daemon, extra_visualizers)?;
        let mut res = daemon.call(
            "eval.write",
            json!({ "target": target, "value": value, "width": width }),
            Duration::from_secs(5),
        )?;
        if json_out {
            res["ok"] = json!(true);
            res["viaDaemon"] = json!(true);
            println!("{res}");
        } else {
            println!(
                "wrote {target} = {}",
                res["value"].as_str().unwrap_or(value)
            );
        }
        return Ok(());
    }

    if let Some(address) = parse_address(target) {
        let encoded = parse_raw_int_literal(value, width)?;
        let access = match width {
            1 => AccessWidth::U8,
            2 => AccessWidth::U16,
            _ => AccessWidth::U32,
        };
        let raw = encoded.to_le_bytes();
        let mut probe = connection.connect()?;
        probe.write_mem(address, &raw[..width], access)?;
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "target": target,
                    "address": format!("{address:#010x}"),
                    "width": width,
                    "value": encoded.to_string(),
                })
            );
        } else {
            println!("wrote {width} byte(s) at {address:#010x} = {encoded:#x}");
        }
        return Ok(());
    }

    let resolved = resolve_project_elf(elf)?;
    let elf = resolved.as_deref().ok_or_else(|| {
        CliError::usage("writing an expression requires --elf or target.elf in .haltd/project.yaml")
    })?;
    let rules = load_visualizers(Some(elf), extra_visualizers)?;
    let db = SymbolDb::load(elf, &LoadOptions::default())
        .with_context(|| format!("cannot load {}", elf.display()))?;
    let parsed = symbols::parse(target)?;
    let mut probe = connection.connect_with_hint(Some(elf))?;
    let evaluated = db.evaluate_virtual(&parsed, &mut ProbeMemory(probe.as_mut()), Some(&rules))?;
    let symbols::Evaluated::Place(place) = evaluated else {
        return Err(CliError::symbol(
            "NOT_WRITABLE",
            format!("{target:?} does not resolve to writable target storage"),
        ));
    };
    let scalar = symbols::Scalar::of(&db, &place).ok_or_else(|| {
        CliError::symbol("NOT_WRITABLE", "only numeric scalar values can be written")
    })?;
    let encoded = db
        .encode_place_value(&place, value)
        .map_err(CliError::usage)?;
    write_place_direct(probe.as_mut(), place, scalar, encoded)?;

    let read_back = db.read_expression_virtual(
        target,
        &mut ProbeMemory(probe.as_mut()),
        &FormatOptions::default(),
        Some(&rules),
    )?;
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "target": target,
                "value": read_back.value,
                "type": read_back.type_name,
                "address": read_back.addr.map(|a| format!("{a:#010x}")),
            })
        );
    } else {
        println!("wrote {target} = {}", read_back.value);
    }
    Ok(())
}

fn write_place_direct(
    probe: &mut dyn Probe,
    place: Place,
    scalar: symbols::Scalar,
    encoded: u64,
) -> Result<(), CliError> {
    let raw = if let Some(bits) = scalar.bits {
        let mut buf = [0u8; 8];
        let len = (scalar.size as usize).min(buf.len());
        probe.read_mem(place.addr, &mut buf[..len], AccessWidth::Auto)?;
        let existing = buf[..len]
            .iter()
            .rev()
            .fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
        let mask = if bits.bit_size >= 64 {
            u64::MAX
        } else {
            ((1u64 << bits.bit_size) - 1) << bits.bit_offset
        };
        (existing & !mask) | ((encoded << bits.bit_offset) & mask)
    } else {
        encoded
    };
    let bytes = raw.to_le_bytes();
    let access = match scalar.size {
        1 => AccessWidth::U8,
        2 => AccessWidth::U16,
        4 => AccessWidth::U32,
        _ => AccessWidth::Auto,
    };
    probe.write_mem(place.addr, &bytes[..scalar.size as usize], access)?;
    Ok(())
}

fn run_control(
    rpc_method: &str,
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        let mut res = daemon.call(rpc_method, json!({}), Duration::from_secs(5))?;
        if json_out {
            res["ok"] = json!(true);
            res["viaDaemon"] = json!(true);
            res["action"] = json!(rpc_method);
            println!("{res}");
        } else {
            println!("{rpc_method} completed via daemon");
        }
        return Ok(());
    }

    let mut probe = connection.connect()?;
    match rpc_method {
        "target.halt" => probe.halt()?,
        "target.go" => probe.resume()?,
        _ => {}
    }
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "viaDaemon": false,
                "action": rpc_method,
            })
        );
    } else {
        println!("{rpc_method} completed");
    }
    Ok(())
}

fn reset_cmd(
    connection: &Connection,
    halt: bool,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        let mut res = daemon.call(
            "target.reset",
            json!({ "halt": halt }),
            Duration::from_secs(10),
        )?;
        if json_out {
            res["ok"] = json!(true);
            res["viaDaemon"] = json!(true);
            println!("{res}");
        } else {
            println!(
                "reset completed via daemon ({})",
                if halt { "halted" } else { "running" }
            );
        }
        return Ok(());
    }

    let mut probe = connection.connect()?;
    probe.reset(ResetKind::Normal, halt)?;
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "viaDaemon": false,
                "halted": halt,
            })
        );
    } else {
        println!(
            "reset completed ({})",
            if halt { "halted" } else { "running" }
        );
    }
    Ok(())
}

fn resolve_breakpoint_address(db: &SymbolDb, target: &str) -> Result<(u32, String), CliError> {
    if let Some((file_part, line_str)) = target.rsplit_once(':') {
        if let Ok(line) = line_str.parse::<u32>() {
            let resolved = db.resolve_line(file_part, line)?.ok_or_else(|| {
                CliError::symbol(
                    "LOCATION_NOT_FOUND",
                    format!("no code near {file_part}:{line}"),
                )
            })?;
            let addr = resolved.addresses.first().copied().ok_or_else(|| {
                CliError::symbol(
                    "LOCATION_NOT_FOUND",
                    format!("no address for {file_part}:{line}"),
                )
            })?;
            return Ok((addr, format!("{}:{}", resolved.file, resolved.line)));
        }
    }
    let funcs = db.functions(target);
    let found = funcs.first().ok_or_else(|| {
        CliError::symbol("SYMBOL_NOT_FOUND", format!("no function named {target:?}"))
    })?;
    let addr = db
        .after_prologue(found.low, found.high)
        .unwrap_or(found.low);
    Ok((addr, found.name.clone()))
}

#[allow(clippy::too_many_arguments)]
fn break_at_cmd(
    target: &str,
    elf: Option<&Path>,
    timeout_raw: &str,
    include_locals: bool,
    include_backtrace: bool,
    resume_after: bool,
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let timeout = parse_duration(timeout_raw)?;
    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        let reply = daemon.call(
            "target.breakAt",
            json!({
                "target": target,
                "timeoutMs": timeout.as_millis() as u64,
                "locals": include_locals,
                "backtrace": include_backtrace,
                "resume": resume_after,
            }),
            timeout + Duration::from_secs(5),
        )?;
        return print_break_at_reply(&reply, include_locals, include_backtrace, json_out);
    }

    let resolved = resolve_project_elf(elf)?;
    let elf = resolved.as_deref().ok_or_else(|| {
        CliError::usage(
            "`haltd break-at` requires --elf or target.elf in .haltd/project.yaml when standalone",
        )
    })?;
    let db = SymbolDb::load(elf, &LoadOptions::default())
        .with_context(|| format!("cannot load {}", elf.display()))?;
    let (bp_addr, label) = resolve_breakpoint_address(&db, target)?;

    let mut probe = connection.connect_with_hint(Some(elf))?;
    let bp = engine::coresight::fpb::set_breakpoint(probe.as_mut(), bp_addr, BpKind::Hw)?;
    let wait_res = (|| -> Result<bool, CliError> {
        probe.resume()?;
        let started = Instant::now();
        while started.elapsed() < timeout {
            if probe.is_halted()? {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = probe.halt();
        Ok(false)
    })();
    let clear_res = engine::coresight::fpb::clear_breakpoint(probe.as_mut(), bp);
    let reached = wait_res?;
    clear_res?;

    if !reached {
        return Err(CliError::assertion(
            "BREAKPOINT_TIMEOUT",
            format!("{label} ({bp_addr:#010x}) was not reached within {timeout:?}"),
        ));
    }

    let regs = current_registers(probe.as_mut())?;
    let (frames, stop_reason) = db.unwind_detailed(&regs, &mut ProbeMemory(probe.as_mut()), 64)?;

    let mut locals_json = Vec::new();
    if include_locals {
        if let Some(frame) = frames.first() {
            if let Ok(chain) = db.scope_at(frame.lookup_pc) {
                if let Some(scope) = chain.first() {
                    let frame_regs = FrameRegisters {
                        pc: frame.lookup_pc,
                        r: &frame.registers,
                        s: None,
                        cfa: frame.cfa,
                    };
                    let mut seen = HashSet::new();
                    for var in &scope.vars {
                        if !seen.insert(var.name.clone()) {
                            continue;
                        }
                        let mut fmem = LocalFrameMemory {
                            probe: probe.as_mut(),
                            synthetic: Vec::new(),
                        };
                        let place = match (var.ty, db.locate(var, &frame_regs, &mut fmem)) {
                            (Some(ty), Ok(Located::Memory(addr))) => Some(Place::new(addr, ty)),
                            (Some(ty), Ok(Located::Bytes(bytes))) => {
                                let addr = LOCAL_SYNTHETIC_BASE + fmem.synthetic.len() as u32;
                                let size = db.size_of(ty, 0).unwrap_or(bytes.len() as u64) as usize;
                                let mut padded = bytes;
                                padded.resize(size, 0);
                                fmem.synthetic.extend_from_slice(&padded);
                                Some(Place::new(addr, ty))
                            }
                            _ => None,
                        };
                        let ty_name = var.ty.map_or_else(String::new, |ty| db.type_name(ty));
                        let (val, addr_str) = match place {
                            Some(p) => {
                                let v = db
                                    .render_place(&p, &mut fmem, &FormatOptions::default())
                                    .unwrap_or_else(|e| format!("<{e}>"));
                                let a = (p.addr < LOCAL_SYNTHETIC_BASE)
                                    .then(|| format!("{:#010x}", p.addr));
                                (v, a)
                            }
                            None => ("<optimized out>".to_owned(), None),
                        };
                        locals_json.push(json!({
                            "name": var.name,
                            "type": ty_name,
                            "value": val,
                            "address": addr_str,
                        }));
                    }
                }
            }
        }
    }

    let frames_json: Vec<Value> = if include_backtrace {
        frames
            .iter()
            .enumerate()
            .map(|(depth, f)| {
                let loc = db.line_at(f.lookup_pc).ok().flatten();
                json!({
                    "depth": depth,
                    "pc": format!("{:#010x}", f.pc),
                    "sp": format!("{:#010x}", f.sp),
                    "function": f.function,
                    "file": loc.as_ref().map(|l| &l.file),
                    "line": loc.as_ref().map(|l| l.line),
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    if resume_after {
        probe.resume()?;
    }

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "target": label,
                "breakpointAddress": format!("{bp_addr:#010x}"),
                "pc": format!("{:#010x}", regs.r[15]),
                "sp": format!("{:#010x}", regs.r[13]),
                "lr": format!("{:#010x}", regs.r[14]),
                "stopReason": format!("{stop_reason:?}"),
                "locals": locals_json,
                "backtrace": frames_json,
                "resumed": resume_after,
            })
        );
    } else {
        println!(
            "Hit breakpoint {label} @ {bp_addr:#010x} (pc={:#010x})",
            regs.r[15]
        );
        if include_backtrace {
            print_backtrace(&frames);
        }
        if include_locals {
            println!("Locals:");
            for item in &locals_json {
                println!(
                    "  {} ({}) = {}",
                    item["name"].as_str().unwrap_or(""),
                    item["type"].as_str().unwrap_or(""),
                    item["value"].as_str().unwrap_or("")
                );
            }
        }
    }
    Ok(())
}

fn print_break_at_reply(
    reply: &Value,
    include_locals: bool,
    include_backtrace: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if json_out {
        println!("{reply}");
        return Ok(());
    }
    println!(
        "Hit breakpoint {} @ {} (pc={})",
        reply["target"].as_str().unwrap_or(""),
        reply["breakpointAddress"].as_str().unwrap_or(""),
        reply["pc"].as_str().unwrap_or(""),
    );
    if include_backtrace {
        if let Some(frames) = reply["backtrace"].as_array() {
            for frame in frames {
                let depth = frame["depth"].as_u64().unwrap_or(0);
                let pc = frame["pc"].as_str().unwrap_or("0x00000000");
                let sp = frame["sp"].as_str().unwrap_or("0x00000000");
                let func = frame["function"].as_str().unwrap_or("??");
                println!("    #{depth:<2} {pc} {func} sp={sp}");
            }
        }
    }
    if include_locals {
        println!("Locals:");
        if let Some(locals) = reply["locals"].as_array() {
            for item in locals {
                println!(
                    "  {} ({}) = {}",
                    item["name"].as_str().unwrap_or(""),
                    item["type"].as_str().unwrap_or(""),
                    item["value"].as_str().unwrap_or("")
                );
            }
        }
    }
    Ok(())
}

fn eval_truthy_via_daemon(daemon: &DaemonClient, expr: &str) -> Result<(bool, String), CliError> {
    let reply = daemon.call(
        "eval.truthy",
        json!({ "expr": expr }),
        Duration::from_secs(5),
    )?;
    let truthy = reply["ok"].as_bool().unwrap_or(false);
    let val_str = reply["value"].as_str().unwrap_or("").to_owned();
    Ok((truthy, val_str))
}

#[allow(clippy::too_many_arguments)]
fn wait_for_cmd(
    expr: &str,
    elf: Option<&Path>,
    timeout_raw: &str,
    interval_raw: &str,
    extra_visualizers: &[PathBuf],
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let timeout = parse_duration(timeout_raw)?;
    let interval = parse_duration(interval_raw)?.max(Duration::from_millis(1));
    let parsed = symbols::parse(expr)?;
    let started = Instant::now();

    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        reload_daemon_visualizers(&daemon, extra_visualizers)?;
        loop {
            let (ok, val) = eval_truthy_via_daemon(&daemon, expr)?;
            if ok {
                if json_out {
                    println!(
                        "{}",
                        json!({"ok": true, "expr": expr, "value": val, "elapsedMs": started.elapsed().as_millis() as u64})
                    );
                } else {
                    println!("{expr} satisfied ({val})");
                }
                return Ok(());
            }
            if started.elapsed() >= timeout {
                return Err(CliError::assertion(
                    "TIMEOUT",
                    format!("{expr:?} stayed false ({val}) after {timeout:?}"),
                ));
            }
            std::thread::sleep(interval);
        }
    }

    let resolved = resolve_project_elf(elf)?;
    let elf = resolved.as_deref().ok_or_else(|| {
        CliError::usage(
            "`haltd wait-for` requires --elf or target.elf in .haltd/project.yaml when standalone",
        )
    })?;
    let rules = load_visualizers(Some(elf), extra_visualizers)?;
    let db = SymbolDb::load(elf, &LoadOptions::default())
        .with_context(|| format!("cannot load {}", elf.display()))?;
    let mut probe = connection.connect_with_hint(Some(elf))?;
    loop {
        let val = db.evaluate_number_virtual(
            &parsed,
            &mut ProbeMemory(probe.as_mut()),
            &[],
            Some(&rules),
        )?;
        if val.is_true() {
            if json_out {
                println!(
                    "{}",
                    json!({"ok": true, "expr": expr, "value": val.to_string(), "elapsedMs": started.elapsed().as_millis() as u64})
                );
            } else {
                println!("{expr} satisfied ({val})");
            }
            return Ok(());
        }
        if started.elapsed() >= timeout {
            return Err(CliError::assertion(
                "TIMEOUT",
                format!("{expr:?} stayed false ({val}) after {timeout:?}"),
            ));
        }
        std::thread::sleep(interval);
    }
}

fn assert_cmd(
    expr: &str,
    elf: Option<&Path>,
    extra_visualizers: &[PathBuf],
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let parsed = symbols::parse(expr)?;
    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        reload_daemon_visualizers(&daemon, extra_visualizers)?;
        let (ok, val) = eval_truthy_via_daemon(&daemon, expr)?;
        if !ok {
            return Err(CliError::assertion(
                "ASSERTION_FAILED",
                format!("assertion {expr:?} failed (evaluated to {val})"),
            ));
        }
        if json_out {
            println!("{}", json!({"ok": true, "expr": expr, "value": val}));
        } else {
            println!("assertion passed: {expr} ({val})");
        }
        return Ok(());
    }

    let resolved = resolve_project_elf(elf)?;
    let elf = resolved.as_deref().ok_or_else(|| {
        CliError::usage(
            "`haltd assert` requires --elf or target.elf in .haltd/project.yaml when standalone",
        )
    })?;
    let rules = load_visualizers(Some(elf), extra_visualizers)?;
    let db = SymbolDb::load(elf, &LoadOptions::default())
        .with_context(|| format!("cannot load {}", elf.display()))?;
    let mut probe = connection.connect_with_hint(Some(elf))?;
    let val =
        db.evaluate_number_virtual(&parsed, &mut ProbeMemory(probe.as_mut()), &[], Some(&rules))?;
    if !val.is_true() {
        return Err(CliError::assertion(
            "ASSERTION_FAILED",
            format!("assertion {expr:?} failed (evaluated to {val})"),
        ));
    }
    if json_out {
        println!(
            "{}",
            json!({"ok": true, "expr": expr, "value": val.to_string()})
        );
    } else {
        println!("assertion passed: {expr} ({val})");
    }
    Ok(())
}

fn rpc_cmd(port: u16, method: &str, params_raw: &str, json_out: bool) -> Result<(), CliError> {
    let params: Value = serde_json::from_str(params_raw)
        .map_err(|e| CliError::usage(format!("invalid JSON params: {e}")))?;
    let Some(daemon) = DaemonClient::probe(port) else {
        return Err(CliError::no_probe(format!(
            "no haltd daemon is listening on 127.0.0.1:{port}"
        )));
    };
    let result = daemon.call(method, params, Duration::from_secs(30))?;
    if json_out {
        println!(
            "{}",
            json!({"ok": true, "method": method, "result": result})
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).unwrap_or_default()
        );
    }
    Ok(())
}

fn current_registers(probe: &mut dyn Probe) -> Result<CoreRegisters> {
    let mut ids: Vec<Reg> = (0..16).map(Reg::R).collect();
    ids.extend([Reg::Xpsr, Reg::Msp, Reg::Psp]);
    let mut values = [0u32; 19];
    probe.read_core_regs(&ids, &mut values)?;
    let mut registers = CoreRegisters {
        xpsr: values[16],
        msp: values[17],
        psp: values[18],
        ..CoreRegisters::default()
    };
    registers.r.copy_from_slice(&values[..16]);
    Ok(registers)
}

fn print_backtrace(frames: &[StackFrame]) {
    for (depth, frame) in frames.iter().enumerate() {
        match frame.kind {
            FrameKind::Exception { number, heuristic } => {
                let tag = if heuristic { " (heuristic)" } else { "" };
                println!(
                    "    #{depth:<2} <exception {number}{tag}> sp={:#010x}",
                    frame.sp
                );
            }
            FrameKind::Code => println!(
                "    #{depth:<2} {:#010x} {} sp={:#010x}",
                frame.pc,
                frame.function.as_deref().unwrap_or("??"),
                frame.sp
            ),
        }
    }
}

fn dump_stack_window(probe: &mut dyn Probe, center: u32) -> Value {
    let start = center.saturating_sub(64) & !3;
    let words: Vec<Value> = (0..64)
        .filter_map(|i| {
            let addr = start.saturating_add(i * 4);
            probe.read_u32(addr).ok().map(|val| {
                json!({
                    "addr": format!("{addr:#010x}"),
                    "value": format!("{val:#010x}"),
                })
            })
        })
        .collect();
    json!({
        "center": format!("{center:#010x}"),
        "start": format!("{start:#010x}"),
        "words": words,
    })
}

fn write_stack_dump(
    probe: &mut dyn Probe,
    path: &Path,
    unwind: Option<(&[StackFrame], &UnwindStopReason)>,
) -> Result<()> {
    let was_halted = probe.is_halted()?;
    if !was_halted {
        probe.halt()?;
    }
    let result = (|| -> Result<()> {
        let regs = current_registers(probe)?;
        let icsr = probe.read_u32(0xE000_ED04).ok();
        let fpccr = probe.read_u32(0xE000_EF34).ok();
        let dhcsr = probe.read_u32(0xE000_EDF0).ok();
        let dfsr = probe.read_u32(0xE000_ED30).ok();
        let msp_dump = dump_stack_window(probe, regs.msp);
        let psp_dump = dump_stack_window(probe, regs.psp);
        let reg_hex: Vec<String> = regs.r.iter().map(|v| format!("{v:#010x}")).collect();
        let frames_json: Option<Value> = unwind.map(|(frames, stop)| {
            let list: Vec<Value> = frames
                .iter()
                .map(|f| {
                    json!({
                        "pc": format!("{:#010x}", f.pc),
                        "sp": format!("{:#010x}", f.sp),
                        "function": f.function,
                        "kind": format!("{:?}", f.kind),
                    })
                })
                .collect();
            json!({
                "stopReason": format!("{stop:?}"),
                "frames": list,
            })
        });
        let payload = json!({
            "registers": {
                "r": reg_hex,
                "xpsr": format!("{:#010x}", regs.xpsr),
                "msp": format!("{:#010x}", regs.msp),
                "psp": format!("{:#010x}", regs.psp),
            },
            "scs": {
                "icsr": icsr.map(|v| format!("{v:#010x}")),
                "fpccr": fpccr.map(|v| format!("{v:#010x}")),
                "dhcsr": dhcsr.map(|v| format!("{v:#010x}")),
                "dfsr": dfsr.map(|v| format!("{v:#010x}")),
            },
            "mspStack": msp_dump,
            "pspStack": psp_dump,
            "unwind": frames_json,
        });
        std::fs::write(path, serde_json::to_string_pretty(&payload)?)
            .with_context(|| format!("cannot write {}", path.display()))?;
        Ok(())
    })();
    if !was_halted {
        let _ = probe.resume();
    }
    result
}

fn print_tasks(
    db: &SymbolDb,
    rtos: &FreeRtos,
    probe: &mut dyn Probe,
    backtrace: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let list = rtos.tasks(&mut ProbeMemory(&mut *probe))?;
    let mut json_tasks = Vec::new();
    if !json_out {
        println!(
            "{:<16} {:<10} {:>5} {:>10} {:>10} {:>11}",
            "NAME", "STATE", "PRIO", "TCB", "STACK", "FREE BYTES"
        );
    }
    for task in &list.tasks {
        let frames = if backtrace {
            let registers = if task.state == TaskState::Running {
                current_registers(probe)?
            } else {
                rtos.saved_context(task, &mut ProbeMemory(&mut *probe))?
            };
            Some(db.unwind(&registers, &mut ProbeMemory(&mut *probe))?)
        } else {
            None
        };
        if json_out {
            let bt_json: Vec<Value> = frames
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|f| {
                    json!({
                        "pc": format!("{:#010x}", f.pc),
                        "sp": format!("{:#010x}", f.sp),
                        "function": f.function,
                    })
                })
                .collect();
            json_tasks.push(json!({
                "name": task.name,
                "state": task.state.name(),
                "priority": task.priority,
                "tcb": format!("{:#010x}", task.tcb),
                "stackBase": format!("{:#010x}", task.stack_base),
                "stackFreeBytes": task.stack_free_bytes,
                "backtrace": bt_json,
            }));
        } else {
            println!(
                "{:<16} {:<10} {:>5} {:#010x} {:#010x} {:>11}",
                task.name,
                task.state.name(),
                task.priority,
                task.tcb,
                task.stack_base,
                task.stack_free_bytes
            );
            if let Some(frames) = frames.as_deref() {
                print_backtrace(frames);
            }
        }
    }
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "kernelTaskCount": list.kernel_task_count,
                "tasks": json_tasks,
            })
        );
    } else if list.tasks.len() != list.kernel_task_count as usize {
        println!(
            "warning: found {} tasks but the kernel counts {}",
            list.tasks.len(),
            list.kernel_task_count
        );
    }
    Ok(())
}

fn print_tasks_reply(reply: &Value, backtrace: bool, json_out: bool) -> Result<(), CliError> {
    if json_out {
        println!("{reply}");
        return Ok(());
    }
    println!(
        "{:<16} {:<10} {:>5} {:>10} {:>10} {:>11}",
        "NAME", "STATE", "PRIO", "TCB", "STACK", "FREE BYTES"
    );
    let tasks = reply["tasks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for task in tasks {
        println!(
            "{:<16} {:<10} {:>5} {:>10} {:>10} {:>11}",
            task["name"].as_str().unwrap_or(""),
            task["state"].as_str().unwrap_or(""),
            task["priority"].as_u64().unwrap_or(0),
            task["tcb"].as_str().unwrap_or(""),
            task["stackBase"].as_str().unwrap_or(""),
            task["stackFreeBytes"].as_u64().unwrap_or(0),
        );
        if backtrace {
            if let Some(frames) = task["backtrace"].as_array() {
                for (depth, frame) in frames.iter().enumerate() {
                    let pc = frame["pc"].as_str().unwrap_or("0x00000000");
                    let sp = frame["sp"].as_str().unwrap_or("0x00000000");
                    let func = frame["function"].as_str().unwrap_or("??");
                    println!("    #{depth:<2} {pc} {func} sp={sp}");
                }
            }
        }
    }
    let kernel_count = reply["kernelTaskCount"].as_u64().unwrap_or(0) as usize;
    if tasks.len() != kernel_count {
        println!(
            "warning: found {} tasks but the kernel counts {}",
            tasks.len(),
            kernel_count
        );
    }
    Ok(())
}

/// Resume, wait for a hardware breakpoint at `function`, and remove it.
fn run_to(probe: &mut dyn Probe, db: &SymbolDb, function: &str) -> Result<()> {
    let address = db
        .functions(function)
        .first()
        .map(|found| found.low)
        .with_context(|| format!("no function named {function}"))?;
    let breakpoint = engine::coresight::fpb::set_breakpoint(probe, address, BpKind::Hw)?;
    let reached = (|| -> Result<bool> {
        probe.resume()?;
        let started = Instant::now();
        while started.elapsed() < BREAKPOINT_TIMEOUT {
            if probe.is_halted()? {
                return Ok(true);
            }
        }
        probe.halt()?;
        Ok(false)
    })();
    engine::coresight::fpb::clear_breakpoint(probe, breakpoint)?;
    if !reached? {
        bail!("{function} was not reached within {BREAKPOINT_TIMEOUT:?}");
    }
    Ok(())
}

fn tasks(
    elf: &Path,
    halt: bool,
    backtrace: bool,
    break_at: Option<&str>,
    dump_stack: Option<&Path>,
    connection: &Connection,
    json_out: bool,
) -> Result<(), CliError> {
    let db = SymbolDb::load(elf, &LoadOptions::default())
        .with_context(|| format!("cannot load {}", elf.display()))?;
    let rtos = FreeRtos::detect(&db)?.context("this image does not contain FreeRTOS")?;
    let mut probe = connection.connect_with_hint(Some(elf))?;
    let resume = halt && !probe.is_halted()?;
    if halt {
        probe.halt()?;
    }
    let printed = match break_at {
        Some(function) => run_to(probe.as_mut(), &db, function).map_err(CliError::from_anyhow),
        None => Ok(()),
    }
    .and_then(|()| {
        print_tasks(&db, &rtos, probe.as_mut(), backtrace, json_out)?;
        if let Some(path) = dump_stack {
            let regs = current_registers(probe.as_mut())?;
            let (frames, stop_reason) =
                db.unwind_detailed(&regs, &mut ProbeMemory(probe.as_mut()), 64)?;
            write_stack_dump(probe.as_mut(), path, Some((&frames, &stop_reason)))?;
            if !json_out {
                println!("wrote stack dump to {}", path.display());
            }
        }
        Ok(())
    });
    if resume {
        probe.resume()?;
    }
    printed
}

fn read_address(
    probe: &mut dyn Probe,
    address: u32,
    count: usize,
    width: usize,
    json_out: bool,
) -> Result<(), CliError> {
    let access = match width {
        1 => AccessWidth::U8,
        2 => AccessWidth::U16,
        _ => AccessWidth::U32,
    };
    let mut buffer = vec![0u8; count * width];
    probe.read_mem(address, &mut buffer, access)?;
    if json_out {
        let values: Vec<u32> = buffer
            .chunks(width)
            .map(|item| {
                item.iter()
                    .rev()
                    .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte))
            })
            .collect();
        let hex_values: Vec<String> = values
            .iter()
            .map(|v| format!("0x{v:0digits$x}", digits = width * 2))
            .collect();
        println!(
            "{}",
            json!({
                "ok": true,
                "address": format!("{address:#010x}"),
                "count": count,
                "width": width,
                "values": values,
                "hexValues": hex_values,
                "value": if hex_values.len() == 1 { hex_values[0].clone() } else { hex_values.join(" ") },
            })
        );
        return Ok(());
    }
    for (line, row) in buffer.chunks(16).enumerate() {
        print!("{:#010x}:", address + (line * 16) as u32);
        for item in row.chunks(width) {
            let value = item
                .iter()
                .rev()
                .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte));
            print!(" {value:0digits$x}", digits = width * 2);
        }
        println!();
    }
    Ok(())
}

fn print_inspect_node(node: &symbols::InspectNode, indent: usize) {
    let pad = "  ".repeat(indent);
    let addr = node.address.as_deref().unwrap_or("-");
    let bits = node.bit_range.as_deref().unwrap_or("");
    let size = node.size.map_or_else(String::new, |s| format!(" ({s}B)"));
    let suffix = if node.deref_requires_target {
        " [pointer: target required]"
    } else {
        ""
    };
    println!(
        "{pad}{} : {}{bits}{size} @ {addr}{suffix}",
        node.name, node.type_name
    );
    for child in &node.children {
        print_inspect_node(child, indent + 1);
    }
}

#[allow(clippy::too_many_arguments)]
fn symbols_report(
    elf: Option<&Path>,
    no_cache: bool,
    lookups: &[String],
    inspect: Option<&str>,
    depth: usize,
    max_children: usize,
    resolve: &[String],
    list: bool,
    filter: Option<&str>,
    limit: usize,
    sizes: bool,
    top: usize,
    extra_visualizers: &[PathBuf],
    json_out: bool,
) -> Result<(), CliError> {
    let resolved = resolve_project_elf(elf)?;
    let elf = resolved.as_deref().ok_or_else(|| {
        CliError::usage(
            "`haltd symbols` requires an ELF argument or target.elf in .haltd/project.yaml",
        )
    })?;
    let db = SymbolDb::load(
        elf,
        &LoadOptions {
            no_cache,
            ..LoadOptions::default()
        },
    )
    .with_context(|| format!("cannot load {}", elf.display()))?;

    if let Some(expr) = inspect {
        let rules = load_visualizers(Some(elf), extra_visualizers)?;
        let node = db.inspect_expression_virtual(expr, depth, max_children, Some(&rules))?;
        let leaves = db
            .inspect_leaves_virtual(expr, Some(&rules))
            .unwrap_or_default();
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "elf": elf,
                    "node": node,
                    "leaves": leaves,
                })
            );
        } else {
            print_inspect_node(&node, 0);
        }
        return Ok(());
    }

    if !resolve.is_empty() {
        let resolved = db.resolve_candidates(resolve);
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "resolved": resolved.resolved,
                    "matched": resolved.matched,
                    "address": resolved.address.map(|a| format!("{a:#010x}")),
                    "type": resolved.type_name,
                })
            );
        } else if resolved.matched {
            println!(
                "{} -> {} @ {}",
                resolved.resolved,
                resolved.type_name.as_deref().unwrap_or(""),
                resolved
                    .address
                    .map_or_else(String::new, |a| format!("{a:#010x}"))
            );
        } else {
            println!("unresolved: {}", resolved.resolved);
        }
        return Ok(());
    }

    if list {
        let items: Vec<Value> = db
            .list_globals(filter, limit)
            .into_iter()
            .map(|item| {
                json!({
                    "name": item.name,
                    "type": item.type_name,
                    "address": format!("{:#010x}", item.addr),
                })
            })
            .collect();
        if json_out {
            println!("{}", json!({"ok": true, "elf": elf, "items": items}));
        } else {
            for item in &items {
                println!(
                    "{:<40} {:<24} {}",
                    item["name"].as_str().unwrap_or(""),
                    item["type"].as_str().unwrap_or(""),
                    item["address"].as_str().unwrap_or("")
                );
            }
        }
        return Ok(());
    }

    if sizes {
        let report = db.section_sizes(top)?;
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "elf": elf,
                    "flashBytes": report.flash_bytes,
                    "ramBytes": report.ram_bytes,
                    "sections": report.sections,
                    "largestGlobals": report.largest_globals,
                    "largestFunctions": report.largest_functions,
                })
            );
        } else {
            println!(
                "{}: Flash {} B, RAM {} B",
                elf.display(),
                report.flash_bytes,
                report.ram_bytes
            );
            for sec in &report.sections {
                println!(
                    "  {:<20} {:>8} B  {} ({})",
                    sec.name, sec.size, sec.address, sec.region
                );
            }
        }
        return Ok(());
    }

    let stats = db.stats();
    let rtos = FreeRtos::detect(&db)?;
    if json_out {
        let lookup_results: Vec<Value> = lookups
            .iter()
            .map(|name| {
                let globals: Vec<Value> = db
                    .globals(name)
                    .into_iter()
                    .map(|v| json!({"addr": format!("{:#010x}", v.addr), "size": v.size}))
                    .collect();
                let functions: Vec<Value> = db
                    .functions(name)
                    .into_iter()
                    .map(|f| json!({"low": format!("{:#010x}", f.low), "high": format!("{:#010x}", f.high)}))
                    .collect();
                let elf_sym = db
                    .elf_symbol(name)
                    .map(|(a, s)| json!({"addr": format!("{a:#010x}"), "size": s}));
                json!({"name": name, "globals": globals, "functions": functions, "elfSymbol": elf_sym})
            })
            .collect();
        println!(
            "{}",
            json!({
                "ok": true,
                "elf": elf,
                "hash": db.hash(),
                "cacheHit": stats.cache_hit,
                "totalMs": stats.total.as_secs_f64() * 1000.0,
                "units": stats.units,
                "globals": stats.globals,
                "functions": stats.functions,
                "types": stats.types,
                "files": stats.files,
                "stringBytes": stats.string_bytes,
                "freeRtos": rtos.map(|r| json!({"port": format!("{:?}", r.port()), "priorityLevels": r.priority_levels()})),
                "lookups": lookup_results,
            })
        );
        return Ok(());
    }

    println!("{}", elf.display());
    println!("  hash         {}", db.hash());
    println!(
        "  load         {:.1?} total ({:.1?} hashing, {:.1?} {})",
        stats.total,
        stats.hash,
        stats.index,
        if stats.cache_hit {
            "reading cache"
        } else {
            "building index"
        }
    );
    println!("  units        {}", stats.units);
    println!("  globals      {}", stats.globals);
    println!("  functions    {}", stats.functions);
    println!("  types        {}", stats.types);
    println!("  files        {}", stats.files);
    println!("  strings      {} KiB", stats.string_bytes / 1024);

    if let Some(rtos) = rtos {
        println!(
            "  FreeRTOS     {:?} port, {} priority levels",
            rtos.port(),
            rtos.priority_levels()
        );
    }

    for name in lookups {
        let globals = db.globals(name);
        let functions = db.functions(name);
        let symbol = db.elf_symbol(name);
        if globals.is_empty() && functions.is_empty() && symbol.is_none() {
            println!("{name}: not found");
        }
        for variable in &globals {
            println!(
                "{name}: variable @ {:#010x}, {} bytes",
                variable.addr, variable.size
            );
        }
        for function in &functions {
            println!(
                "{name}: function {:#010x}..{:#010x}",
                function.low, function.high
            );
        }
        if let (true, Some((address, size))) = (globals.is_empty() && functions.is_empty(), symbol)
        {
            println!("{name}: ELF symbol @ {address:#010x}, {size} bytes");
        }
    }
    Ok(())
}

fn devices_report(
    filter: Option<&str>,
    json_out: bool,
    dll: Option<PathBuf>,
) -> Result<(), CliError> {
    let devices = server::probe_factory::list_device_catalog(dll.as_deref(), filter)
        .context("cannot list supported devices")?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string(&devices).map_err(|e| CliError::target(e.to_string()))?
        );
    } else {
        for entry in &devices {
            println!(
                "{:<22} {:<16} flash={} KiB ram={} KiB ({})",
                entry.name,
                entry.core,
                entry.flash_size / 1024,
                entry.ram_size / 1024,
                entry.manufacturer
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hex_is_treated_as_an_address() {
        assert_eq!(parse_address("0x20000000"), Some(0x2000_0000));
        assert_eq!(parse_address("0X10"), Some(0x10));
        assert_eq!(parse_address("g_state"), None);
        assert_eq!(parse_address("123"), None);
        assert_eq!(parse_address("0xZZ"), None);
    }

    #[test]
    fn defaults_are_swd_at_4_mhz() {
        let cli = Cli::parse_from(["haltd", "info"]);
        let Command::Info { connection, .. } = cli.command else {
            panic!("expected info");
        };
        let config = connection.config();
        assert_eq!(config.interface, Interface::Swd);
        assert_eq!(config.speed_khz, 4000);
        assert_eq!(config.device, "STM32H723VG");
    }

    #[test]
    fn connection_inherits_project_and_local_yaml_with_cli_overrides() {
        let dir = std::env::temp_dir().join(format!("haltd-cli-conn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".haltd")).unwrap();
        std::fs::create_dir_all(dir.join("build")).unwrap();
        let elf = dir.join("build/fw.elf");
        std::fs::write(&elf, b"").unwrap();
        std::fs::write(
            dir.join(".haltd/project.yaml"),
            "target:\n  device: STM32G474RE\n  interface: SWD\n  speed: 4000\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".haltd/local.yaml"),
            "target:\n  speed: 8000\n  serial: 778899\n  dll: /opt/segger/libjlinkarm.so\n",
        )
        .unwrap();

        let empty_cli = Cli::parse_from(["haltd", "info"]);
        let Command::Info { connection, .. } = empty_cli.command else {
            panic!("expected info");
        };
        let (cfg, opts) = connection.resolve_in(Some(&elf)).unwrap();
        assert_eq!(cfg.device, "STM32G474RE");
        assert_eq!(cfg.interface, Interface::Swd);
        assert_eq!(cfg.speed_khz, 8000);
        assert_eq!(opts.kind, ProbeKind::Auto);
        assert_eq!(opts.selector.as_deref(), Some("778899"));
        assert_eq!(
            opts.dll.as_deref(),
            Some(Path::new("/opt/segger/libjlinkarm.so"))
        );

        let override_cli = Cli::parse_from([
            "haltd",
            "info",
            "--device",
            "STM32F103C8",
            "--interface",
            "jtag",
            "--speed",
            "2000",
            "--serial",
            "1234",
        ]);
        let Command::Info {
            connection: over_conn,
            ..
        } = override_cli.command
        else {
            panic!("expected info");
        };
        let (over_cfg, over_opts) = over_conn.resolve_in(Some(&elf)).unwrap();
        assert_eq!(over_cfg.device, "STM32F103C8");
        assert_eq!(over_cfg.interface, Interface::Jtag);
        assert_eq!(over_cfg.speed_khz, 2000);
        assert_eq!(over_opts.selector.as_deref(), Some("1234"));

        std::fs::write(
            dir.join(".haltd/local.yaml"),
            "probe:\n  kind: xrdap\n  selector: \"xrdap-1a2b.local\"\n",
        )
        .unwrap();
        let (_, xrdap_opts) = connection.resolve_in(Some(&elf)).unwrap();
        assert_eq!(xrdap_opts.kind, ProbeKind::XrDap);
        assert_eq!(xrdap_opts.selector.as_deref(), Some("xrdap-1a2b.local"));

        let xrdap_override =
            Cli::parse_from(["haltd", "info", "--probe", "jlink", "--serial", "69402581"]);
        let Command::Info {
            connection: xrdap_conn,
            ..
        } = xrdap_override.command
        else {
            panic!("expected info");
        };
        let (_, cli_probe_opts) = xrdap_conn.resolve_in(Some(&elf)).unwrap();
        assert_eq!(cli_probe_opts.kind, ProbeKind::JLink);
        assert_eq!(cli_probe_opts.selector.as_deref(), Some("69402581"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_arg_flash_symbols_and_project_init_parse() {
        let flash_cli = Cli::parse_from(["haltd", "flash"]);
        assert!(matches!(
            flash_cli.command,
            Command::Flash { file: None, .. }
        ));

        let sym_cli = Cli::parse_from(["haltd", "symbols", "--inspect", "g_state"]);
        assert!(matches!(
            sym_cli.command,
            Command::Symbols {
                elf: None,
                inspect: Some(_),
                ..
            }
        ));

        let proj_cli = Cli::parse_from([
            "haltd",
            "project",
            "init",
            "--device",
            "STM32H723VG",
            "--elf",
            "build/fw.elf",
            "--serial",
            "42",
        ]);
        assert!(matches!(
            proj_cli.command,
            Command::Project {
                action: Some(ProjectCommand::Init {
                    serial: Some(ref s),
                    ..
                }),
                ..
            } if s == "42"
        ));
    }

    #[test]
    fn write_gate_rejects_unconfirmed_writes() {
        let err = write_gate_confirmed(false).unwrap_err();
        assert_eq!(err.exit_code, exit_code::USAGE);
        assert_eq!(err.code, "WRITE_NOT_CONFIRMED");
        assert!(write_gate_confirmed(true).is_ok());
    }

    #[test]
    fn devices_subcommand_accepts_global_json_before_or_after() {
        let a = Cli::parse_from(["haltd", "devices", "--json"]);
        assert!(a.json);
        let b = Cli::parse_from(["haltd", "--json", "devices"]);
        assert!(b.json);
    }

    #[test]
    fn cli_accepts_repeatable_visualizer_flags_and_discovers_haltd_dir() {
        let cli = Cli::parse_from([
            "haltd",
            "symbols",
            "fw.elf",
            "--visualizer",
            "a.lua",
            "--visualizer",
            "b.lua",
            "--inspect",
            "g_state",
        ]);
        assert_eq!(
            cli.visualizers,
            vec![PathBuf::from("a.lua"), PathBuf::from("b.lua")]
        );
        let cli_before = Cli::parse_from([
            "haltd",
            "--visualizer",
            "a.lua",
            "--visualizer",
            "b.lua",
            "symbols",
            "fw.elf",
        ]);
        assert_eq!(
            cli_before.visualizers,
            vec![PathBuf::from("a.lua"), PathBuf::from("b.lua")]
        );

        let dir = std::env::temp_dir().join(format!("haltd-cli-vis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let haltd_dir = dir.join(".haltd");
        let build_dir = dir.join("build");
        std::fs::create_dir_all(&haltd_dir).unwrap();
        std::fs::create_dir_all(&build_dir).unwrap();
        let elf = build_dir.join("fw.elf");
        std::fs::write(&elf, b"").unwrap();
        let default_lua = haltd_dir.join("visualizers.lua");
        let extra_lua = dir.join("custom.lua");
        std::fs::write(&default_lua, "-- default\n").unwrap();
        std::fs::write(&extra_lua, "-- custom\n").unwrap();

        let files = discover_visualizer_files(Some(&elf), std::slice::from_ref(&extra_lua));
        assert!(files.contains(&default_lua));
        assert_eq!(files.last(), Some(&extra_lua));

        assert!(load_visualizers(Some(&elf), &[dir.join("missing.lua")]).is_err());
        assert!(load_visualizers(Some(&elf), &[extra_lua]).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
