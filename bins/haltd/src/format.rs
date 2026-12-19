use engine::rtos::freertos::{FreeRtos, TaskState};
use probe_api::{Probe, ProbeInfo, TargetInfo};
use serde_json::{json, Value};
use symbols::{FrameKind, StackFrame, SymbolDb};

use crate::cli_error::CliError;
use crate::commands::info::current_registers;
use crate::connect::ProbeMemory;

pub(crate) fn print_probe(info: &ProbeInfo) {
    println!("Probe");
    println!("  backend      {} ({:?})", info.kind, info.transport);
    println!("  product      {}", info.product);
    println!("  serial       {}", info.serial.as_deref().unwrap_or("-"));
    println!("  firmware     {}", info.firmware);
    println!("  hardware     {}", info.hardware_version);
    if !info.dll_version.is_empty() {
        println!("  DLL          V{}", info.dll_version);
    }
    if info.caps != 0 || !info.cap_names.is_empty() {
        println!("  caps         {:#010x}", info.caps);
        println!("  capabilities {}", info.cap_names.join(" "));
    }
    if !info.missing_symbols.is_empty() {
        println!("  missing      {}", info.missing_symbols.join(" "));
    }
}

pub(crate) fn print_target(target: &TargetInfo) {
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

pub(crate) fn print_break_at_reply(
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

pub(crate) fn print_backtrace(frames: &[StackFrame]) {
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

pub(crate) fn print_tasks(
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

pub(crate) fn print_tasks_reply(
    reply: &Value,
    backtrace: bool,
    json_out: bool,
) -> Result<(), CliError> {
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
