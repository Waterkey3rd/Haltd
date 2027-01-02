use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use probe_api::{AccessWidth, Probe, ProbeError, Progress};
use serde_json::{json, Value};
use symbols::{FormatOptions, LoadOptions, SymbolDb};

use crate::cli_error::{parse_duration, CliError};
use crate::connect::{load_visualizers, resolve_project_elf, Connection, ProbeMemory};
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
    wait: Option<&str>,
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
    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
        if !daemon.has_controller() {
            return Err(CliError::probe_busy(
                daemon.busy_hint("use Build & Reload (F6) in the active DAP session"),
            ));
        }
        let abs = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        let wait_dur = wait.map(parse_duration).transpose()?;
        let Some(done) = daemon.submit_action(
            json!({"kind": "flash", "elf": abs, "halt": no_run, "reason": format!("flash {}", abs.display())}),
            wait_dur,
            json_out,
        )?
        else {
            return Ok(());
        };
        if json_out {
            println!(
                "{}",
                json!({"ok": true, "viaDaemon": true, "executed": true, "file": abs, "result": done["result"]})
            );
        } else {
            println!(
                "download finished via daemon; target {}",
                if done["result"]["halted"] == true {
                    "halted"
                } else {
                    "running"
                }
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
    probe_api::flash::reset_and_halt(&mut *probe)?;
    if !no_run {
        probe.resume()?;
    }
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "viaDaemon": false,
                "file": file,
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
    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
        let mut res = {
            let mut params = daemon.binding();
            let address = symbols::parse_hex_addr(target);
            if let Some(addr) = address {
                params["addr"] = json!(addr);
                params["len"] = json!(count
                    .checked_mul(width)
                    .ok_or_else(|| CliError::usage("invalid read length"))?);
            } else {
                params["symbol"] = json!(target);
            }
            let reply = daemon.call("read.ram", params, Duration::from_secs(5))?;
            let outcome = &reply["outcome"];
            let mut snapshot = match outcome["kind"].as_str() {
                Some("ram_read") => outcome.clone(),
                Some("busy") if outcome["staleRead"].is_object() => {
                    let mut cached = outcome["staleRead"].clone();
                    cached["origin"] = json!("ram_cache");
                    cached["stale"] = json!(true);
                    cached
                }
                _ => return Err(CliError::target(format!("RAM read rejected: {outcome}"))),
            };
            let mut result = if let Some(addr) = address {
                let bytes: Vec<u8> = serde_json::from_value(snapshot["bytes"].take())
                    .map_err(|e| CliError::target(e.to_string()))?;
                sampler::format_hex_read(target, addr, width, count, &bytes)
            } else {
                json!({"target":target, "value":reply["value"], "type":reply["type"], "address":snapshot["addr"]})
            };
            for field in ["origin", "ageNs", "capturedAtNs", "stale"] {
                result[field] = snapshot[field].take();
            }
            result
        };
        if json_out {
            res["ok"] = json!(true);
            res["viaDaemon"] = json!(true);
            println!("{res}");
        } else {
            if let Some(origin) = res["origin"].as_str() {
                let stale = if res["stale"] == true { ", stale" } else { "" };
                println!("[{origin}{stale}, age {} ns]", res["ageNs"]);
            }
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

    if let Some(address) = symbols::parse_hex_addr(target) {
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_cmd(
    target: &str,
    value: &str,
    elf: Option<&Path>,
    width: usize,
    yes: bool,
    wait: Option<&str>,
    extra_visualizers: &[PathBuf],
    connection: &Connection,
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    write_gate_confirmed(yes)?;

    if let Some(daemon) = resolve_daemon(port, no_daemon, connection)? {
        let wait_timeout = wait.map(parse_duration).transpose()?;
        let mut params = daemon.binding();
        let number = value
            .parse::<f64>()
            .map_err(|_| CliError::usage("expected a finite parameter value"))?;
        if !number.is_finite() {
            return Err(CliError::usage("expected a finite parameter value"));
        }
        params["symbol"] = json!(target);
        params["value"] = json!(number);
        let status = daemon.call("broker.status", json!({}), Duration::from_secs(3))?;
        if status["sessionId"] != params["sessionId"]
            || status["generation"] != params["generation"]
        {
            return Err(CliError::target("session changed before parameter request"));
        }
        let grant = match daemon.find_cli_grant(&status, target).cloned() {
            Some(grant) => grant,
            None => {
                let mut reply =
                    daemon.call("param.request", params.clone(), Duration::from_secs(5))?;
                let Some(timeout) = wait_timeout else {
                    if json_out {
                        reply["ok"] = json!(true);
                        reply["viaDaemon"] = json!(true);
                        println!("{reply}");
                    } else {
                        println!(
                            "awaiting controller approval #{}; not written, pass --wait or submit again after approval",
                            reply["ticket"]
                        );
                    }
                    return Ok(());
                };
                let ticket = reply["ticket"]
                    .as_u64()
                    .ok_or_else(|| CliError::target("missing parameter request ticket"))?;
                daemon.wait_for_param_grant(target, ticket, timeout)?
            }
        };
        params["grantId"] = grant["grantId"].clone();
        params["expectedVersion"] = grant["version"].clone();
        let mut reply = daemon.call("param.write", params, Duration::from_secs(5))?;
        if reply["outcome"]["kind"] != "param_confirmed" {
            return Err(CliError::target(format!(
                "parameter not confirmed: {}",
                reply["outcome"]
            )));
        }
        if json_out {
            reply["ok"] = json!(true);
            reply["viaDaemon"] = json!(true);
            println!("{reply}");
        } else {
            println!("wrote {target} = {}", reply["outcome"]["value"]);
        }
        return Ok(());
    }

    if let Some(address) = symbols::parse_hex_addr(target) {
        let encoded = symbols::parse_raw_int(value, width).map_err(CliError::usage)?;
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
    let bits = scalar.bits.map(|b| probe_api::memory::BitFieldSpec {
        bit_offset: b.bit_offset,
        bit_size: b.bit_size,
    });
    probe_api::memory::write_bits_direct(
        probe.as_mut(),
        place.addr,
        scalar.size as usize,
        bits,
        encoded,
    )?;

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
        let target = format!("{address:#010x}");
        let mut result = sampler::format_hex_read(&target, address, width, count, &buffer);
        result["ok"] = Value::Bool(true);
        println!("{result}");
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
    fn write_gate_rejects_unconfirmed_writes() {
        let err = write_gate_confirmed(false).unwrap_err();
        assert_eq!(err.exit_code, exit_code::USAGE);
        assert_eq!(err.code, "WRITE_NOT_CONFIRMED");
        assert!(write_gate_confirmed(true).is_ok());
    }
}
