use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use probe_api::{AccessWidth, Probe, ProbeError, Progress, ResetKind};
use serde_json::json;
use symbols::{FormatOptions, LoadOptions, Place, SymbolDb};

use crate::cli_error::CliError;
use crate::connect::{
    load_visualizers, reload_daemon_visualizers, resolve_project_elf, Connection, ProbeMemory,
};
use crate::daemon_client::resolve_daemon;

fn write_gate_confirmed(yes: bool) -> Result<(), CliError> {
    if yes || std::env::var("HALTD_ALLOW_WRITE").as_deref() == Ok("1") {
        return Ok(());
    }
    Err(CliError::write_gate(
        "refusing to write target memory without --yes or HALTD_ALLOW_WRITE=1",
    ))
}

pub(crate) fn flash(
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

fn parse_address(text: &str) -> Option<u32> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    u32::from_str_radix(digits, 16).ok()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read(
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
pub(crate) fn write_cmd(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_error::exit_code;

    #[test]
    fn only_hex_is_treated_as_an_address() {
        assert_eq!(parse_address("0x20000000"), Some(0x2000_0000));
        assert_eq!(parse_address("0X10"), Some(0x10));
        assert_eq!(parse_address("g_state"), None);
        assert_eq!(parse_address("123"), None);
        assert_eq!(parse_address("0xZZ"), None);
    }

    #[test]
    fn write_gate_rejects_unconfirmed_writes() {
        let err = write_gate_confirmed(false).unwrap_err();
        assert_eq!(err.exit_code, exit_code::USAGE);
        assert_eq!(err.code, "WRITE_NOT_CONFIRMED");
        assert!(write_gate_confirmed(true).is_ok());
    }
}
