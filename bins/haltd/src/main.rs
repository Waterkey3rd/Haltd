mod capture;
mod cli;
mod cli_error;
mod commands;
mod connect;
mod daemon_client;
mod format;
mod project;
mod skill;
mod udev;
#[cfg(feature = "xrdap")]
mod wifi;

pub(crate) use connect::*;

use std::path::Path;

use clap::Parser;
use haltd_session::broker::ControlIntentKind;

use crate::capture::run_capture;
use crate::cli::{wants_json_from_args, Cli, Command, ProbeCommand, ProjectCommand, SkillCommand};
use crate::cli_error::{exit_code, CliError};
use crate::commands::analyze_cmd::run_analyze;
use crate::commands::compat_cmd::run_compat;
use crate::commands::debug_cmd::{assert_cmd, break_at_cmd, rpc_cmd, run_control, wait_for_cmd};
use crate::commands::export_cmd::run_export;
use crate::commands::flash_mem::{flash, read, write_cmd};
use crate::commands::info::{devices_report, info, probes_report, tasks, tasks_via_daemon};
use crate::commands::plugin_cmd::run_plugin;
use crate::commands::rtt_cmd::run_rtt;
use crate::commands::serve_cmd::{run_dap, run_serve};
use crate::commands::svd_cmd::run_svd;
use crate::commands::symbols_cmd::symbols_report;
use crate::commands::tool_cmd::run_tool;
use crate::daemon_client::resolve_daemon;
use crate::project::{
    discover_project, init_project, patch_project, print_init_project, print_patch_project,
    print_project, print_select_probe, select_probe_project, InitProjectOptions, LocalPatch,
    ProbeSelectOptions, ProjectPatch, SpeedSetting,
};
use crate::skill::{check_skill, install_skill, update_skill, SkillScope};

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
    let explicit_port = cli.port;
    let port = explicit_port.unwrap_or(server::DEFAULT_PORT);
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
            wait,
        } => info(
            &connection,
            no_target,
            fault,
            elf.as_deref(),
            dump_stack.as_deref(),
            wait.as_deref(),
            port,
            no_daemon,
            json,
        ),
        Command::Flash {
            file,
            connection,
            no_run,
            wait,
        } => flash(
            file.as_deref(),
            &connection,
            no_run,
            wait.as_deref(),
            port,
            no_daemon,
            json,
        ),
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
            wait,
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
                wait.as_deref(),
                &visualizers,
                &connection,
                port,
                no_daemon,
                json,
            )
        }
        Command::Halt { wait, connection } => run_control(
            ControlIntentKind::Halt,
            wait.as_deref(),
            &connection,
            port,
            no_daemon,
            json,
        ),
        Command::Go { wait, connection } => run_control(
            ControlIntentKind::Go,
            wait.as_deref(),
            &connection,
            port,
            no_daemon,
            json,
        ),
        Command::Reset {
            halt,
            wait,
            connection,
        } => run_control(
            ControlIntentKind::Reset { halt },
            wait.as_deref(),
            &connection,
            port,
            no_daemon,
            json,
        ),
        Command::BreakAt {
            target,
            elf,
            timeout,
            locals,
            backtrace,
            resume,
            wait,
            connection,
        } => break_at_cmd(
            &target,
            elf.as_deref(),
            &timeout,
            locals,
            backtrace,
            resume,
            wait.as_deref(),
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
            Some(ProjectCommand::Set {
                dir: set_dir,
                patch_json,
                device,
                elf,
                speed,
                flash,
                probe,
                serial,
                dll,
            }) => {
                let target_dir = if set_dir == Path::new(".") && dir != Path::new(".") {
                    &dir
                } else {
                    &set_dir
                };
                let (proj, loc) = if let Some(raw) = patch_json {
                    let parsed: serde_json::Value = serde_json::from_str(&raw)
                        .map_err(|e| CliError::usage(format!("invalid --patch-json: {e}")))?;
                    let proj = parsed
                        .get("project")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value::<ProjectPatch>(v.clone()))
                        .transpose()
                        .map_err(|e| CliError::usage(format!("invalid project patch: {e}")))?;
                    let loc = parsed
                        .get("local")
                        .filter(|v| !v.is_null())
                        .map(|v| serde_json::from_value::<LocalPatch>(v.clone()))
                        .transpose()
                        .map_err(|e| CliError::usage(format!("invalid local patch: {e}")))?;
                    (proj, loc)
                } else {
                    let parsed_speed = speed.map(|raw| {
                        raw.trim()
                            .parse::<u32>()
                            .map(SpeedSetting::KHz)
                            .unwrap_or_else(|_| SpeedSetting::Mode(raw))
                    });
                    let proj = ProjectPatch {
                        device,
                        elf,
                        speed: parsed_speed,
                        flash,
                        ..ProjectPatch::default()
                    };
                    let loc = LocalPatch {
                        probe_kind: probe,
                        probe_selector: serial,
                        dll,
                        ..LocalPatch::default()
                    };
                    (
                        (!proj.is_empty()).then_some(proj),
                        (!loc.is_empty()).then_some(loc),
                    )
                };
                let result = patch_project(target_dir, proj.as_ref(), loc.as_ref())?;
                print_patch_project(&result, json)
            }
        },
        Command::Analyze { action } => run_analyze(&action, json),
        Command::Plugin { action } => run_plugin(&action, json),
        Command::Svd { action } => run_svd(&action, json),
        Command::Skill { action } => match action {
            SkillCommand::Install {
                target,
                global,
                dir,
                path,
                force,
            } => install_skill(
                &SkillScope {
                    target,
                    global,
                    dir: dir.as_deref(),
                    path: path.as_deref(),
                },
                force,
                json,
            ),
            SkillCommand::Check {
                target,
                global,
                dir,
                path,
            } => check_skill(
                &SkillScope {
                    target,
                    global,
                    dir: dir.as_deref(),
                    path: path.as_deref(),
                },
                json,
            ),
            SkillCommand::Update {
                target,
                global,
                dir,
                path,
                all,
                force,
            } => update_skill(
                &SkillScope {
                    target,
                    global,
                    dir: dir.as_deref(),
                    path: path.as_deref(),
                },
                all,
                force,
                json,
            ),
        },
        Command::Tasks {
            elf,
            halt,
            backtrace,
            break_at,
            dump_stack,
            wait,
            connection,
        } => {
            if let Some(daemon) = resolve_daemon(port, no_daemon, &connection)? {
                if halt || break_at.is_some() {
                    return Err(CliError::probe_busy(daemon.busy_hint(
                        "use `haltd halt --wait` or `haltd break-at --wait` when a DAP session owns the probe",
                    )));
                }
                return tasks_via_daemon(
                    &daemon,
                    backtrace,
                    dump_stack.as_deref(),
                    wait.as_deref(),
                    json,
                );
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
        } => run_serve(explicit_port, dap_port, idle_exit_secs, ensure, json),
        Command::Dap { dap_port } => run_dap(explicit_port, dap_port),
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
            map,
            device,
            max_symbols,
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
            map,
            device.as_deref(),
            max_symbols,
            &visualizers,
            json,
        ),
        Command::Probe {
            action: ProbeCommand::List { lan, timeout_ms },
        } => probes_report(json, lan, timeout_ms),
        Command::Probe {
            action:
                ProbeCommand::Select {
                    dir,
                    kind,
                    selector,
                    auto,
                    dry_run,
                    expected_hash,
                },
        } => {
            let eff_kind = if auto {
                "auto".to_owned()
            } else {
                kind.unwrap_or_else(|| "auto".to_owned())
            };
            let res = select_probe_project(
                &dir,
                &ProbeSelectOptions {
                    kind: eff_kind,
                    selector: if auto { String::new() } else { selector },
                    dry_run,
                    expected_hash,
                },
            )?;
            print_select_probe(&res, json)
        }
        Command::Probe {
            action: ProbeCommand::Udev(command),
        } => udev::run(command, json),
        #[cfg(feature = "xrdap")]
        Command::Probe {
            action: ProbeCommand::Xrdap(command),
        } => wifi::run(command, json),
        Command::Devices {
            filter,
            describe,
            dll,
            source,
        } => devices_report(filter.as_deref(), describe.as_deref(), json, dll, source),
        Command::Tool { action } => run_tool(&action, json),
        Command::Compat { action } => run_compat(&action, json),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use probe_api::{Interface, ProbeKind};

    use super::*;

    #[test]
    fn cli_definition_passes_clap_debug_assert() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn probe_list_requires_lan_opt_in() {
        for (args, expected) in [
            (vec![], (false, None)),
            (vec!["--timeout-ms", "250"], (false, Some(250))),
            (vec!["--lan"], (true, None)),
            (
                vec!["--lan", "--timeout-ms", "5000", "--json"],
                (true, Some(5000)),
            ),
        ] {
            let cli = Cli::parse_from(["haltd", "probe", "list"].into_iter().chain(args));
            let Command::Probe {
                action: ProbeCommand::List { lan, timeout_ms },
            } = cli.command
            else {
                panic!("expected probe list");
            };
            assert_eq!((lan, timeout_ms), expected);
        }
    }

    #[test]
    fn defaults_are_swd_at_4_mhz() {
        let cli = Cli::parse_from(["haltd", "info"]);
        let Command::Info { connection, .. } = cli.command else {
            panic!("expected info");
        };
        let (config, _) = connection.resolve_in(None).unwrap();
        assert!(Connection::target_config(config.clone(), ProbeKind::ProbeRs).is_err());
        let config = Connection::target_config(config, ProbeKind::JLink).unwrap();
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
            "probe:\n  kind: xrdap\n  selector: \"tcp:xrdap-1a2b.local\"\n",
        )
        .unwrap();
        let (_, xrdap_opts) = connection.resolve_in(Some(&elf)).unwrap();
        assert_eq!(xrdap_opts.kind, ProbeKind::XrDap);
        assert_eq!(xrdap_opts.selector.as_deref(), Some("tcp:xrdap-1a2b.local"));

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
    fn devices_subcommand_accepts_global_json_before_or_after() {
        let a = Cli::parse_from(["haltd", "devices", "--json"]);
        assert!(a.json);
        let b = Cli::parse_from(["haltd", "--json", "devices"]);
        assert!(b.json);
        let c = Cli::parse_from(["haltd", "devices", "--describe", "STM32H723VG", "--json"]);
        assert!(matches!(
            c.command,
            Command::Devices {
                describe: Some(ref d),
                ..
            } if d == "STM32H723VG"
        ));
        let d = Cli::parse_from([
            "haltd",
            "symbols",
            "fw.elf",
            "--map",
            "--device",
            "STM32H723VG",
            "--json",
        ]);
        assert!(matches!(
            d.command,
            Command::Symbols {
                map: true,
                device: Some(ref dev),
                ..
            } if dev == "STM32H723VG"
        ));
    }

    #[test]
    fn cli_accepts_repeatable_visualizer_flags_and_discovers_haltd_dir() {
        let cli = Cli::parse_from([
            "haltd",
            "symbols",
            "fw.elf",
            "--visualizer",
            "a.yaml",
            "--visualizer",
            "b.yaml",
            "--inspect",
            "g_state",
        ]);
        assert_eq!(
            cli.visualizers,
            vec![PathBuf::from("a.yaml"), PathBuf::from("b.yaml")]
        );
        let cli_before = Cli::parse_from([
            "haltd",
            "--visualizer",
            "a.yaml",
            "--visualizer",
            "b.yaml",
            "symbols",
            "fw.elf",
        ]);
        assert_eq!(
            cli_before.visualizers,
            vec![PathBuf::from("a.yaml"), PathBuf::from("b.yaml")]
        );

        let dir = std::env::temp_dir().join(format!("haltd-cli-vis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let haltd_dir = dir.join(".haltd");
        let build_dir = dir.join("build");
        std::fs::create_dir_all(&haltd_dir).unwrap();
        std::fs::create_dir_all(&build_dir).unwrap();
        let elf = build_dir.join("fw.elf");
        std::fs::write(&elf, b"").unwrap();
        let default_yaml = haltd_dir.join("visualizers.yaml");
        let extra_yaml = dir.join("custom.yaml");
        std::fs::write(&default_yaml, "[]\n").unwrap();
        std::fs::write(&extra_yaml, "[]\n").unwrap();

        let files = discover_visualizer_files(Some(&elf), std::slice::from_ref(&extra_yaml));
        assert!(files.contains(&default_yaml));
        assert_eq!(files.last(), Some(&extra_yaml));

        assert!(load_visualizers(Some(&elf), &[dir.join("missing.yaml")]).is_err());
        assert!(load_visualizers(Some(&elf), &[extra_yaml]).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
