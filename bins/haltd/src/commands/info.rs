use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use engine::fault;
use engine::rtos::freertos::FreeRtos;
use probe_api::{BpKind, Probe, ProbeExt, Reg};
use serde_json::{json, Value};
use symbols::{CoreRegisters, FrameKind, LoadOptions, StackFrame, SymbolDb, UnwindStopReason};

use crate::cli_error::CliError;
use crate::commands::debug_cmd::BREAKPOINT_TIMEOUT;
use crate::connect::{resolve_project_elf, Connection, ProbeMemory};
use crate::daemon_client::{resolve_daemon, DaemonClient};
use crate::format::{print_probe, print_target, print_tasks};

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

fn diag_read_error(label: &str, outcome: &Value) -> CliError {
    let msg = format!("{label} rejected: {outcome}");
    if outcome["kind"] == "busy" {
        CliError::probe_busy(msg)
    } else {
        CliError::target(msg)
    }
}

pub(crate) fn tasks_via_daemon(daemon: &DaemonClient, json_out: bool) -> Result<(), CliError> {
    let reply = daemon.call("read.tasks", daemon.binding(), Duration::from_secs(10))?;
    if reply["outcome"]["kind"] != "tasks_read" {
        return Err(diag_read_error("read.tasks", &reply["outcome"]));
    }
    if json_out {
        let mut out = reply;
        out["ok"] = json!(true);
        out["viaDaemon"] = json!(true);
        println!("{out}");
        return Ok(());
    }
    if reply["rtos"].is_null() {
        println!("No FreeRTOS symbols in the bound firmware.");
        return Ok(());
    }
    let stale = if reply["stale"] == true {
        ", stale"
    } else {
        ""
    };
    println!(
        "[{}{stale}, age {} ns]",
        reply["origin"].as_str().unwrap_or("target_live"),
        reply["ageNs"]
    );
    println!(
        "{:<16} {:<10} {:>5} {:>10} {:>10} {:>11}",
        "NAME", "STATE", "PRIO", "TCB", "STACK", "FREE BYTES"
    );
    for task in reply["tasks"].as_array().into_iter().flatten() {
        println!(
            "{:<16} {:<10} {:>5} {:>10} {:>10} {:>11}",
            task["name"].as_str().unwrap_or("?"),
            task["state"].as_str().unwrap_or("?"),
            task["priority"].as_u64().unwrap_or(0),
            task["tcb"].as_str().unwrap_or("?"),
            task["stackBase"].as_str().unwrap_or("?"),
            task["stackFreeBytes"].as_u64().unwrap_or(0)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn info(
    connection: &Connection,
    no_target: bool,
    fault_mode: bool,
    elf: Option<&Path>,
    dump_stack: Option<&Path>,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
        if dump_stack.is_some() {
            return Err(CliError::probe_busy(
                daemon.busy_hint("dump stack in the active DAP session"),
            ));
        }
        let mut status = daemon.status().clone();
        if fault_mode {
            let reply = daemon.call("read.fault", daemon.binding(), Duration::from_secs(5))?;
            if reply["outcome"]["kind"] != "fault_read" {
                return Err(diag_read_error("read.fault", &reply["outcome"]));
            }
            status["fault"] = reply["fault"].clone();
            for field in ["origin", "ageNs", "capturedAtNs", "stale", "halted"] {
                status[field] = reply[field].clone();
            }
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
            println!(
                "  backend      {}  serial={}",
                status["probe"]["kind"].as_str().unwrap_or("unknown"),
                status["probe"]["serial"].as_str().unwrap_or("unknown")
            );
            if let Some(f) = status.get("fault") {
                println!(
                    "Fault [{}, age {} ns]\n  {}",
                    status["origin"].as_str().unwrap_or("target_live"),
                    status["ageNs"],
                    f["summary"].as_str().unwrap_or("unknown")
                );
            }
        }
        return Ok(());
    }

    let (cfg, opts) = connection.resolve_in(elf)?;
    let mut probe = server::probe_factory::open_probe(&opts)
        .context("cannot open probe")
        .map_err(CliError::from_anyhow)?;
    let pinfo = probe.info();
    if !json_out {
        print_probe(&pinfo);
    }
    if no_target {
        if json_out {
            println!(
                "{}",
                json!({"ok": true, "probe": pinfo, "capabilities":probe.capabilities(), "target": Value::Null})
            );
        }
        return Ok(());
    }

    let cfg = Connection::target_config(cfg, pinfo.kind)?;
    let target = probe
        .connect(&cfg)
        .context("cannot connect to target")
        .map_err(CliError::from_anyhow)?;
    let mut fault_json_val = None;
    if !json_out {
        print_target(&target);
    }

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
    if json_out {
        let mut out = json!({
            "ok": true,
            "probe": pinfo,
            "capabilities": probe.capabilities(),
            "target": target,
            "targetError": Value::Null,
            "dumpStack": dump_stack,
        });
        if let Some(f) = fault_json_val {
            out["fault"] = f;
        }
        println!("{out}");
    }
    Ok(())
}

pub(crate) fn current_registers(probe: &mut dyn Probe) -> Result<CoreRegisters> {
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

pub(crate) fn write_stack_dump(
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

pub(crate) fn tasks(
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

pub(crate) fn probes_report(
    json_out: bool,
    lan: bool,
    timeout_ms: Option<u64>,
) -> Result<(), CliError> {
    let list = server::probe_factory::list_probes(lan, timeout_ms).map_err(CliError::usage)?;
    for warning in list.warnings {
        eprintln!("warning: {warning}");
    }
    let probes = list.probes;
    if json_out {
        println!("{}", json!(probes));
    } else if probes.is_empty() {
        if lan {
            println!("No debug probes found.");
        } else {
            println!("No local debug probes found.");
        }
    } else {
        for row in probes {
            let p = row.probe;
            let busy = match p.busy {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            };
            println!(
                "{} {:?} {} serial={} selector={} busy={}{}{}{}",
                p.kind,
                p.transport,
                p.product,
                p.serial.as_deref().unwrap_or("unknown"),
                if p.selector.is_empty() {
                    "unknown"
                } else {
                    &p.selector
                },
                busy,
                if p.permission_denied {
                    " (permission denied)"
                } else {
                    ""
                },
                row.address
                    .map(|a| format!(" address={a}"))
                    .unwrap_or_default(),
                if row.ambiguous { " (ambiguous)" } else { "" }
            );
        }
    }
    Ok(())
}

pub(crate) fn devices_report(
    filter: Option<&str>,
    describe: Option<&str>,
    json_out: bool,
    dll: Option<PathBuf>,
    source: server::probe_factory::CatalogSource,
) -> Result<(), CliError> {
    let workspace = std::env::current_dir().map_err(|e| CliError::usage(e.to_string()))?;
    if let Some(device) = describe {
        let desc = targets::TargetRegistry::for_workspace(Some(&workspace))
            .map_err(|e| CliError::usage(e.to_string()))?
            .describe(device.trim(), None)
            .map_err(|e| CliError::usage(e.to_string()))?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string(&desc).map_err(|e| CliError::target(e.to_string()))?
            );
        } else {
            println!(
                "{} ({}, {})  flash={} KiB  ram={} KiB",
                desc.name,
                desc.core,
                desc.manufacturer,
                desc.flash_size / 1024,
                desc.ram_size / 1024
            );
            for region in &desc.memory_regions {
                println!(
                    "  {:<16} {:<7} {:#010x}..{:#010x} ({} KiB)",
                    region.name,
                    region.kind,
                    region.start,
                    region.end,
                    region.size / 1024
                );
            }
            if let Some(overlay) = &desc.overlay {
                println!(
                    "  overlay={} postConnect={} freeze={}",
                    overlay.family,
                    overlay.post_connect.len(),
                    overlay.freeze.len()
                );
            }
        }
        return Ok(());
    }
    let devices = server::probe_factory::list_workspace_devices(
        dll.as_deref(),
        filter,
        source,
        Some(&workspace),
    )
    .context("cannot list device metadata")?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string(&devices).map_err(|e| CliError::target(e.to_string()))?
        );
    } else {
        for entry in &devices {
            println!(
                "{:<22} {:<16} flash={} KiB ram={} KiB ({}) [{}] match={}{}{}",
                entry.name,
                entry.core,
                entry.flash_size / 1024,
                entry.ram_size / 1024,
                entry.manufacturer,
                entry.sources.join(", "),
                entry.match_kind,
                entry
                    .family_name
                    .as_ref()
                    .map(|s| format!(" family={s}"))
                    .unwrap_or_default(),
                entry
                    .matched_package
                    .as_ref()
                    .map(|s| format!(" package={s}"))
                    .unwrap_or_default()
            );
        }
    }
    Ok(())
}
