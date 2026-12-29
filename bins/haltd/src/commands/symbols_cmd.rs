use std::path::{Path, PathBuf};

use anyhow::Context;
use engine::rtos::freertos::FreeRtos;
use serde_json::{json, Value};
use symbols::{LoadOptions, SymbolDb};

use crate::cli_error::CliError;
use crate::connect::{load_visualizers, resolve_project_elf};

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
pub(crate) fn symbols_report(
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
    map: bool,
    device: Option<&str>,
    max_symbols: usize,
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

    if map {
        let effective_device = device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let cwd = std::env::current_dir().ok()?;
                engine::project::discover_project(&cwd).ok()?.device
            });
        let cwd = std::env::current_dir().ok();
        let workspace = crate::connect::find_workspace_from_hint(Some(elf)).or(cwd);
        let specs = effective_device
            .as_deref()
            .map(|dev| server::memory_region_specs_for_workspace(dev, workspace.as_deref()))
            .unwrap_or_default();
        let report = db.memory_map(&specs, max_symbols)?;
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "elf": elf,
                    "device": effective_device,
                    "flashBytes": report.flash_bytes,
                    "ramBytes": report.ram_bytes,
                    "regions": report.regions,
                    "sections": report.sections,
                    "symbols": report.symbols,
                })
            );
        } else {
            println!(
                "{}: Flash {} B, RAM {} B ({} symbols)",
                elf.display(),
                report.flash_bytes,
                report.ram_bytes,
                report.symbols.len()
            );
            for r in &report.regions {
                let cap = if r.size > 0 {
                    format!("/ {} B", r.size)
                } else {
                    String::new()
                };
                println!(
                    "  {:<16} {:<6} {:>10} B {}",
                    r.name, r.kind, r.used_bytes, cap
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
