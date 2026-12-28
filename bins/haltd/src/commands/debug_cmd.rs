use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use probe_api::{BpKind, ResetKind};
use serde_json::{json, Value};
use symbols::{FormatOptions, FrameRegisters, LoadOptions, Located, Place, SymbolDb};

use crate::cli_error::{parse_duration, CliError};
use crate::commands::info::current_registers;
use crate::connect::{
    load_visualizers, reload_daemon_visualizers, resolve_project_elf, Connection, LocalFrameMemory,
    ProbeMemory, LOCAL_SYNTHETIC_BASE,
};
use crate::daemon_client::{resolve_daemon, DaemonClient};
use crate::format::{print_backtrace, print_break_at_reply};

pub(crate) const BREAKPOINT_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn run_control(
    intent: haltd_session::broker::ControlIntentKind,
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    use haltd_session::broker::ControlIntentKind::*;
    let (action, halt) = match intent {
        Halt => ("halt", None),
        Go => ("go", None),
        Reset { halt } => ("reset", Some(halt)),
    };
    let method = format!("target.{action}");
    let daemon = resolve_daemon(port, no_daemon, connection)?;
    let mut res = if let Some(daemon) = &daemon {
        if let Some(mut params) = daemon.preview_binding() {
            params["intent"] = json!(action);
            params["halt"] = json!(halt);
            let reply = daemon.call("preview.control.request", params, Duration::from_secs(5))?;
            let outcome = &reply["outcome"];
            if outcome["kind"] != "pending_approval" {
                return Err(CliError::target(format!(
                    "{method} not executed: {outcome}"
                )));
            }
            if json_out {
                println!(
                    "{}",
                    json!({"ok": true, "viaDaemon": true, "executed": false,
                    "action": method, "outcome": outcome, "sessionId":reply["sessionId"], "generation":reply["generation"]})
                );
            } else {
                println!(
                    "{method}: awaiting controller approval #{} (not executed)",
                    outcome["approvalId"]
                );
            }
            return Ok(());
        }
        let args = halt.map_or_else(|| json!({}), |h| json!({"halt": h}));
        daemon.call(
            &method,
            args,
            Duration::from_secs(if halt.is_some() { 10 } else { 5 }),
        )?
    } else {
        let mut probe = connection.connect()?;
        match intent {
            Halt => probe.halt()?,
            Go => probe.resume()?,
            Reset { halt } => probe.reset(ResetKind::Normal, halt)?,
        }
        json!({})
    };
    let via = if daemon.is_some() { " via daemon" } else { "" };
    if json_out {
        res["ok"] = json!(true);
        res["viaDaemon"] = json!(daemon.is_some());
        if let Some(halt) = halt {
            if daemon.is_none() {
                res["halted"] = json!(halt);
            }
        } else {
            res["action"] = json!(method);
        }
        println!("{res}");
    } else if let Some(halt) = halt {
        println!(
            "reset completed{via} ({})",
            if halt { "halted" } else { "running" }
        );
    } else {
        println!("{method} completed{via}");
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
pub(crate) fn break_at_cmd(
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
    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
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
pub(crate) fn wait_for_cmd(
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

    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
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

pub(crate) fn assert_cmd(
    expr: &str,
    elf: Option<&Path>,
    extra_visualizers: &[PathBuf],
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let parsed = symbols::parse(expr)?;
    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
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

pub(crate) fn rpc_cmd(
    port: u16,
    method: &str,
    params_raw: &str,
    json_out: bool,
) -> Result<(), CliError> {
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
