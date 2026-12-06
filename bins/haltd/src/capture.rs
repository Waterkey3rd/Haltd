//! CLI `capture`, `export`, and `rtt` commands.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::Args;
use engine::project::family_for_device;
use engine::session::HaltedMemory;
use probe_api::{DeviceProfile, Probe};
use probe_jlink::actor::{Priority, ProbeActor};
use rtt::Rtt;
use sampler::{BatchSignal, Binding, Mode, RttAuto, Sampler, SamplingConfig};
use serde_json::{json, Value};
use symbols::{LoadOptions, SymbolDb};
use tsdb::{export_recording_csv, read_recording, CsvOptions, Recorder, Tsdb};

use crate::cli_error::{parse_duration, CliError};
use crate::daemon_client::{resolve_daemon, DaemonClient};
use crate::Connection;

#[derive(Args)]
pub struct CaptureArgs {
    /// ELF file providing DWARF symbols (optional when using --addr with a running daemon).
    #[arg(long)]
    pub elf: Option<PathBuf>,
    /// Expression(s) to sample (repeatable).
    #[arg(long = "expr")]
    pub exprs: Vec<String>,
    /// Explicit address+type spec(s) to sample (repeatable, e.g. 0x2000e040:f32 or 0x2000e040:f32[6]).
    #[arg(long = "addr")]
    pub addrs: Vec<String>,
    /// Sampling mode: auto, hss, or poll.
    #[arg(long, default_value = "auto")]
    pub mode: String,
    /// Target sampling rate in Hz (default: backend/1000 Hz).
    #[arg(long)]
    pub rate: Option<u32>,
    /// Capture duration, e.g. 2s or 500ms.
    #[arg(long)]
    pub duration: String,
    /// Optional C condition expression waited on before recording starts.
    #[arg(long)]
    pub trigger: Option<String>,
    /// Maximum wait time for --trigger before failing with exit code 5.
    #[arg(long, default_value = "5s")]
    pub trigger_timeout: String,
    /// Output file (.csv default, .hlrec, or .jsonl).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Also save raw .hlrec archive at this path.
    #[arg(long)]
    pub also_hlrec: Option<PathBuf>,
    /// Apply zero-order hold across mixed-rate columns when exporting CSV.
    #[arg(long)]
    pub zoh: bool,
    #[command(flatten)]
    pub connection: Connection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputFormat {
    Csv,
    Hlrec,
    Jsonl,
}

impl OutputFormat {
    fn from_path(path: &Path) -> Result<Self, CliError> {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("csv") => Ok(Self::Csv),
            Some("hlrec") => Ok(Self::Hlrec),
            Some("jsonl") | Some("ndjson") => Ok(Self::Jsonl),
            Some(other) => Err(CliError::usage(format!(
                "unsupported capture output extension .{other} (expected .csv, .hlrec, or .jsonl)"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Hlrec => "hlrec",
            Self::Jsonl => "jsonl",
        }
    }
}

fn ensure_parent_dir(path: &Path) -> Result<(), CliError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| CliError::usage(format!("cannot create {}: {e}", parent.display())))?;
    }
    Ok(())
}

fn default_capture_csv() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    PathBuf::from(".haltd").join(format!("capture-{stamp}.csv"))
}

fn scratch_hlrec() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("haltd-cap-{}-{stamp}.hlrec", std::process::id()))
}

fn write_jsonl_from_hlrec(hlrec: &Path, out_path: &Path) -> Result<u64, CliError> {
    let rec = read_recording(hlrec).map_err(|e| CliError::target(e.to_string()))?;
    let mut name_by_id = std::collections::BTreeMap::new();
    for s in &rec.series {
        name_by_id.insert(s.id, s.name.clone());
    }
    let origin = rec
        .samples
        .values()
        .filter_map(|pts| pts.first().map(|(t, _)| *t))
        .min()
        .unwrap_or(0);

    let file = File::create(out_path)
        .map_err(|e| CliError::usage(format!("cannot write {}: {e}", out_path.display())))?;
    let mut writer = BufWriter::new(file);
    let mut rows = 0u64;
    for (id, pts) in rec.samples {
        let name = name_by_id
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("series_{id}"));
        for (t_ns, value) in pts {
            let line = serde_json::to_string(&json!({
                "t_s": (t_ns - origin) as f64 / 1e9,
                "series": name,
                "value": value,
            }))
            .map_err(|e| CliError::target(e.to_string()))?;
            writeln!(writer, "{line}").map_err(|e| CliError::target(e.to_string()))?;
            rows += 1;
        }
    }
    writer
        .flush()
        .map_err(|e| CliError::target(e.to_string()))?;
    Ok(rows)
}

fn finalize_capture_output(
    hlrec_path: &Path,
    out_path: &Path,
    format: OutputFormat,
    also_hlrec: Option<&Path>,
    zoh: bool,
) -> Result<u64, CliError> {
    ensure_parent_dir(out_path)?;
    let rows = match format {
        OutputFormat::Hlrec => {
            if hlrec_path != out_path {
                fs::copy(hlrec_path, out_path)
                    .map_err(|e| CliError::target(format!("cannot copy hlrec: {e}")))?;
            }
            let rec = read_recording(out_path).map_err(|e| CliError::target(e.to_string()))?;
            rec.samples.values().map(|v| v.len() as u64).sum()
        }
        OutputFormat::Csv => export_recording_csv(
            hlrec_path,
            out_path,
            None,
            CsvOptions {
                zero_order_hold: zoh,
                relative_time: true,
                session_origin_ns: 0,
            },
        )
        .map_err(|e| CliError::target(format!("CSV export failed: {e}")))?,
        OutputFormat::Jsonl => write_jsonl_from_hlrec(hlrec_path, out_path)?,
    };

    if let Some(archive) = also_hlrec {
        if archive != hlrec_path && archive != out_path {
            ensure_parent_dir(archive)?;
            fs::copy(hlrec_path, archive)
                .map_err(|e| CliError::target(format!("cannot save {}: {e}", archive.display())))?;
        }
    }
    Ok(rows)
}

fn parse_addr_spec(spec: &str) -> Result<Vec<String>, CliError> {
    let trimmed = spec.trim();
    let (addr_raw, type_raw) = trimmed.split_once(':').ok_or_else(|| {
        CliError::usage(format!(
            "invalid --addr spec {spec:?}: expected <0xADDR:TYPE> or <0xADDR:TYPE[N]>"
        ))
    })?;
    let addr_str = addr_raw.trim();
    let addr = if let Some(hex) = addr_str
        .strip_prefix("0x")
        .or_else(|| addr_str.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16)
    } else {
        addr_str.parse::<u32>()
    }
    .map_err(|_| CliError::usage(format!("invalid address {addr_str:?} in --addr {spec:?}")))?;

    let type_part = type_raw.trim();
    let (base_type, array_count) = if let Some(rest) = type_part.strip_suffix(']') {
        let (ty, count_str) = rest
            .split_once('[')
            .ok_or_else(|| CliError::usage(format!("invalid array spec in --addr {spec:?}")))?;
        let count: u32 = count_str.trim().parse().map_err(|_| {
            CliError::usage(format!(
                "invalid element count {count_str:?} in --addr {spec:?}"
            ))
        })?;
        if !(1..=64).contains(&count) {
            return Err(CliError::usage(format!(
                "element count {count} in --addr {spec:?} must be between 1 and 64"
            )));
        }
        (ty.trim(), Some(count))
    } else {
        (type_part, None)
    };

    let (c_type, stride) = match base_type {
        "f32" | "float" => ("float", 4u32),
        "f64" | "double" => ("double", 8u32),
        "u8" | "uint8_t" => ("uint8_t", 1u32),
        "i8" | "int8_t" => ("int8_t", 1u32),
        "u16" | "uint16_t" => ("uint16_t", 2u32),
        "i16" | "int16_t" => ("int16_t", 2u32),
        "u32" | "uint32_t" => ("uint32_t", 4u32),
        "i32" | "int32_t" => ("int32_t", 4u32),
        "u64" | "uint64_t" => ("uint64_t", 8u32),
        "i64" | "int64_t" => ("int64_t", 8u32),
        "bool" => ("bool", 1u32),
        other => {
            return Err(CliError::usage(format!(
                "unsupported type {other:?} in --addr {spec:?}"
            )));
        }
    };

    let count = array_count.unwrap_or(1);
    let end = u64::from(addr) + u64::from(count) * u64::from(stride);
    if end > u64::from(u32::MAX) + 1 {
        return Err(CliError::usage(format!(
            "address range in --addr {spec:?} exceeds 32-bit address space"
        )));
    }

    Ok(match array_count {
        None => vec![format!("*({c_type}*){addr:#010x}")],
        Some(n) => (0..n)
            .map(|i| format!("(({c_type}*){addr:#010x})[{i}]"))
            .collect(),
    })
}

pub fn run_capture(
    args: &CaptureArgs,
    extra_visualizers: &[PathBuf],
    port: u16,
    no_daemon: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let mode = Mode::parse(Some(&args.mode)).map_err(CliError::usage)?;
    let duration = parse_duration(&args.duration)?;
    let trigger_timeout = parse_duration(&args.trigger_timeout)?;
    let out_path = args.out.clone().unwrap_or_else(default_capture_csv);
    let format = OutputFormat::from_path(&out_path)?;

    let mut all_exprs = args.exprs.clone();
    for spec in &args.addrs {
        all_exprs.extend(parse_addr_spec(spec)?);
    }
    if all_exprs.is_empty() {
        return Err(CliError::usage("provide at least one --expr or --addr"));
    }

    if let Some(trigger_expr) = &args.trigger {
        symbols::parse(trigger_expr)?;
    }

    // Offline symbol validation catches typos before touching hardware when --elf is provided.
    let (db, rules) = match &args.elf {
        Some(elf) => {
            let rules = crate::load_visualizers(Some(elf), extra_visualizers)?;
            let db = Arc::new(
                SymbolDb::load(elf, &LoadOptions::default())
                    .map_err(|e| CliError::usage(format!("cannot load {}: {e}", elf.display())))?,
            );
            for expr in &all_exprs {
                db.inspect_leaves_virtual(expr, Some(&rules))?;
            }
            (Some(db), Some(rules))
        }
        None => {
            if !args.exprs.is_empty() {
                return Err(CliError::usage("capture with --expr requires --elf"));
            }
            (None, None)
        }
    };

    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        crate::reload_daemon_visualizers(&daemon, extra_visualizers)?;
        return capture_via_daemon(
            &daemon,
            &all_exprs,
            args,
            &out_path,
            format,
            duration,
            trigger_timeout,
            json_out,
        );
    }

    let (Some(db), Some(elf_path)) = (db, args.elf.as_ref()) else {
        return Err(CliError::usage("standalone capture requires --elf"));
    };

    let probe = args.connection.connect()?;
    let probe_info = probe.info();
    let cfg = args.connection.config();
    let memory = family_for_device(&cfg.device)
        .and_then(|family| DeviceProfile::builtin(family).ok())
        .map(|profile| {
            profile
                .memory
                .iter()
                .map(|r| (r.start, r.start.saturating_add(r.size), r.kind == "ram"))
                .collect()
        })
        .unwrap_or_default();

    let actor = ProbeActor::spawn(Box::new(probe));

    if let Some(trigger_expr) = &args.trigger {
        let parsed = symbols::parse(trigger_expr)?;
        let mut mem = HaltedMemory::with_priority(actor.handle(), Priority::P3);
        let start = Instant::now();
        let virtuals = rules.as_ref().map(|r| r as &dyn symbols::VirtualMembers);
        loop {
            let val = db.evaluate_number_virtual(&parsed, &mut mem, &[], virtuals)?;
            if val.is_true() {
                break;
            }
            if start.elapsed() >= trigger_timeout {
                let _ = actor.shutdown();
                return Err(CliError::assertion(
                    "TRIGGER_TIMEOUT",
                    format!(
                        "trigger {trigger_expr:?} did not become true within {trigger_timeout:?}"
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb.clone());
    let mut sampling_cfg = SamplingConfig::default();
    if let Some(hz) = args.rate.filter(|hz| *hz > 0) {
        sampling_cfg.hss_period_us = 1_000_000 / hz;
    }
    sampler.bind(Binding {
        handle: actor.handle(),
        db: db.clone(),
        device: cfg.device,
        elf: elf_path.clone(),
        speed_khz: cfg.speed_khz,
        probe: probe_info,
        memory,
        visualizer_files: crate::discover_visualizer_files(Some(elf_path), extra_visualizers),
        config: sampling_cfg,
        rtt_config: None,
        rtt_auto: RttAuto::default(),
        workspace: None,
    });

    let signals: Vec<BatchSignal> = all_exprs
        .iter()
        .map(|expr| BatchSignal {
            expr: expr.clone(),
            mode,
            group: None,
            color: None,
            priority: 0,
        })
        .collect();
    let statuses = sampler
        .timeline_apply_batch(true, args.rate, &signals)
        .map_err(CliError::target)?;
    if let Some(err) = statuses.iter().find_map(|s| s.error.clone()) {
        sampler.unbind();
        let _ = actor.shutdown();
        return Err(CliError::target(err));
    }

    let temp_hlrec = scratch_hlrec();
    let hlrec_target = if format == OutputFormat::Hlrec {
        out_path.clone()
    } else if let Some(also) = &args.also_hlrec {
        ensure_parent_dir(also)?;
        also.clone()
    } else {
        temp_hlrec.clone()
    };
    ensure_parent_dir(&hlrec_target)?;

    let recorder =
        Recorder::start(tsdb, &hlrec_target).map_err(|e| CliError::target(e.to_string()))?;
    std::thread::sleep(duration);
    let stats = recorder
        .stop()
        .map_err(|e| CliError::target(e.to_string()))?;
    let series_list = sampler.timeline_list();
    let rate_info = sampler.rate();
    sampler.unbind();
    let _ = actor.shutdown();

    let rows = finalize_capture_output(
        &hlrec_target,
        &out_path,
        format,
        args.also_hlrec.as_deref(),
        args.zoh,
    )?;
    if hlrec_target == temp_hlrec {
        let _ = fs::remove_file(&temp_hlrec);
    }

    emit_capture_report(
        &out_path,
        format,
        args.also_hlrec.as_deref(),
        duration,
        rate_info.rate_hz,
        stats.samples,
        stats.dropped,
        rows,
        &series_list,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_via_daemon(
    daemon: &DaemonClient,
    exprs: &[String],
    args: &CaptureArgs,
    out_path: &Path,
    format: OutputFormat,
    duration: Duration,
    trigger_timeout: Duration,
    json_out: bool,
) -> Result<(), CliError> {
    if let Some(trigger_expr) = &args.trigger {
        let start = Instant::now();
        loop {
            let reply = daemon.call(
                "eval.read",
                json!({ "target": trigger_expr }),
                Duration::from_secs(5),
            )?;
            let truthy = match reply["value"].as_str() {
                Some("true") => true,
                Some("false") | Some("0") | Some("0.0") => false,
                Some(s) => s.parse::<f64>().is_ok_and(|n| n != 0.0),
                None => false,
            };
            if truthy {
                break;
            }
            if start.elapsed() >= trigger_timeout {
                return Err(CliError::assertion(
                    "TRIGGER_TIMEOUT",
                    format!(
                        "trigger {trigger_expr:?} did not become true within {trigger_timeout:?}"
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    let signals: Vec<Value> = exprs
        .iter()
        .map(|expr| {
            json!({
                "kind": "expr",
                "expr": expr,
                "mode": args.mode,
            })
        })
        .collect();
    let batch = daemon.call(
        "timeline.applyBatch",
        json!({
            "replace": true,
            "rateHz": args.rate,
            "signals": signals,
        }),
        Duration::from_secs(10),
    )?;
    if let Some(err) = batch["series"]
        .as_array()
        .and_then(|arr| arr.iter().find_map(|s| s["error"].as_str()))
    {
        return Err(CliError::target(err));
    }

    let temp_hlrec = scratch_hlrec();
    let rec_start = daemon.call(
        "record.start",
        json!({ "path": temp_hlrec }),
        Duration::from_secs(5),
    )?;
    let hlrec_path = rec_start["path"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| temp_hlrec.clone());

    std::thread::sleep(duration);
    let rec_stop = daemon.call("record.stop", json!({}), Duration::from_secs(10))?;
    let series_json = daemon.call("timeline.list", json!({}), Duration::from_secs(5))?;
    let rate_json = daemon.call("timeline.rate", json!({}), Duration::from_secs(5))?;

    let rows = finalize_capture_output(
        &hlrec_path,
        out_path,
        format,
        args.also_hlrec.as_deref(),
        args.zoh,
    )?;
    if hlrec_path == temp_hlrec {
        let _ = fs::remove_file(&temp_hlrec);
    }

    let samples = rec_stop["samples"].as_u64().unwrap_or(0);
    let dropped = rec_stop["dropped"].as_u64().unwrap_or(0);
    let req_rate = args
        .rate
        .unwrap_or_else(|| rate_json["rateHz"].as_u64().unwrap_or(1000) as u32);
    let series_arr = series_json["series"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let actual_rate = series_arr
        .first()
        .and_then(|s| s["rateHz"].as_f64())
        .unwrap_or(f64::from(req_rate));

    let report = json!({
        "ok": true,
        "out": out_path,
        "format": format.as_str(),
        "alsoHlrec": args.also_hlrec,
        "durationMs": duration.as_millis() as u64,
        "requestedRateHz": req_rate,
        "actualRateHz": actual_rate,
        "samples": samples,
        "dropped": dropped,
        "rows": rows,
        "series": series_arr,
    });
    if json_out {
        println!("{report}");
    } else {
        println!(
            "Captured {samples} samples ({dropped} dropped) -> {} ({rows} rows)",
            out_path.display()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_capture_report(
    out_path: &Path,
    format: OutputFormat,
    also_hlrec: Option<&Path>,
    duration: Duration,
    req_rate: u32,
    samples: u64,
    dropped: u64,
    rows: u64,
    series: &[sampler::SeriesStatus],
    json_out: bool,
) -> Result<(), CliError> {
    let actual_rate = series
        .first()
        .map(|s| s.rate_hz)
        .unwrap_or(f64::from(req_rate));
    let report = json!({
        "ok": true,
        "out": out_path,
        "format": format.as_str(),
        "alsoHlrec": also_hlrec,
        "durationMs": duration.as_millis() as u64,
        "requestedRateHz": req_rate,
        "actualRateHz": actual_rate,
        "samples": samples,
        "dropped": dropped,
        "rows": rows,
        "series": series,
    });
    if json_out {
        println!("{report}");
    } else {
        println!(
            "Captured {samples} samples ({dropped} dropped, {actual_rate:.1} Hz) -> {} ({rows} rows)",
            out_path.display()
        );
    }
    Ok(())
}

pub fn run_export(
    hlrec: &Path,
    csv: &Path,
    zoh: bool,
    series: &[String],
    absolute_time: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if !hlrec.is_file() {
        return Err(CliError::usage(format!(
            "{} is not a file",
            hlrec.display()
        )));
    }
    ensure_parent_dir(csv)?;
    let filter = (!series.is_empty()).then_some(series);
    let rows = export_recording_csv(
        hlrec,
        csv,
        filter,
        CsvOptions {
            zero_order_hold: zoh,
            relative_time: !absolute_time,
            session_origin_ns: 0,
        },
    )
    .map_err(|e| CliError::target(format!("cannot export {}: {e}", hlrec.display())))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "hlrec": hlrec,
                "csv": csv,
                "rows": rows,
            })
        );
    } else {
        println!("Exported {rows} rows to {}", csv.display());
    }
    Ok(())
}

#[derive(Args)]
pub struct RttArgs {
    /// ELF file providing `_SEGGER_RTT` (required when standalone).
    #[arg(long)]
    pub elf: Option<PathBuf>,
    /// RTT up-channel index.
    #[arg(long, default_value_t = 0)]
    pub channel: u32,
    /// Capture duration, e.g. 2s.
    #[arg(long, default_value = "2s")]
    pub duration: String,
    /// Optional output file path; otherwise prints to stdout (unless --json).
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[command(flatten)]
    pub connection: Connection,
}

pub fn run_rtt(args: &RttArgs, port: u16, no_daemon: bool, json_out: bool) -> Result<(), CliError> {
    let duration = parse_duration(&args.duration)?;
    let channel = args.channel;
    let mut collected = Vec::new();

    if let Some(daemon) = resolve_daemon(port, no_daemon)? {
        let initial = daemon.call(
            "rtt.read",
            json!({ "ch": channel, "fromTail": true }),
            Duration::from_secs(5),
        )?;
        let mut cursor = initial["cursor"].as_u64().unwrap_or(0);
        let started = Instant::now();
        while started.elapsed() < duration {
            std::thread::sleep(Duration::from_millis(20));
            let reply = daemon.call(
                "rtt.read",
                json!({ "ch": channel, "cursor": cursor }),
                Duration::from_secs(5),
            )?;
            if let Some(b64) = reply["base64"].as_str().filter(|s| !s.is_empty()) {
                use base64::Engine as _;
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                    collected.extend_from_slice(&bytes);
                }
            }
            if let Some(next) = reply["cursor"].as_u64() {
                cursor = next;
            }
        }
    } else {
        let elf = args.elf.as_deref().ok_or_else(|| {
            CliError::usage("standalone `haltd rtt` requires --elf to locate the RTT control block")
        })?;
        let db = Arc::new(
            SymbolDb::load(elf, &LoadOptions::default())
                .map_err(|e| CliError::usage(format!("cannot load {}: {e}", elf.display())))?,
        );
        let probe = args.connection.connect()?;
        let probe_info = probe.info();
        let cfg = args.connection.config();
        let memory = family_for_device(&cfg.device)
            .and_then(|family| DeviceProfile::builtin(family).ok())
            .map(|profile| {
                profile
                    .memory
                    .iter()
                    .map(|r| (r.start, r.start.saturating_add(r.size), r.kind == "ram"))
                    .collect()
            })
            .unwrap_or_default();

        let actor = ProbeActor::spawn(Box::new(probe));
        let tsdb = Arc::new(Tsdb::default());
        let sampler = Sampler::new(tsdb.clone());
        let rtt = Rtt::new(tsdb);
        sampler.add_listener(rtt.clone());
        sampler.bind(Binding {
            handle: actor.handle(),
            db,
            device: cfg.device,
            elf: elf.to_path_buf(),
            speed_khz: cfg.speed_khz,
            probe: probe_info,
            memory,
            visualizer_files: Vec::new(),
            config: SamplingConfig::default(),
            rtt_config: None,
            rtt_auto: RttAuto::default(),
            workspace: None,
        });

        let mut cursor = rtt.terminal_tail(channel);
        let started = Instant::now();
        while started.elapsed() < duration {
            std::thread::sleep(Duration::from_millis(20));
            if let Some((bytes, next)) = rtt.terminal_read(channel, cursor) {
                collected.extend_from_slice(&bytes);
                cursor = next;
            }
        }
        sampler.unbind();
        let _ = actor.shutdown();
    }

    if let Some(path) = args.out.as_deref() {
        ensure_parent_dir(path)?;
        fs::write(path, &collected)
            .map_err(|e| CliError::usage(format!("cannot write {}: {e}", path.display())))?;
    }

    let text = String::from_utf8_lossy(&collected).into_owned();
    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "channel": channel,
                "bytes": collected.len(),
                "out": args.out,
                "data": text,
            })
        );
    } else if args.out.is_none() {
        print!("{text}");
    } else {
        println!(
            "Captured {} RTT bytes on channel {channel} -> {}",
            collected.len(),
            args.out
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_format_defaults_to_csv_and_respects_extensions() {
        assert!(OutputFormat::from_path(Path::new("a.csv")) == Ok(OutputFormat::Csv));
        assert!(OutputFormat::from_path(Path::new("a.hlrec")) == Ok(OutputFormat::Hlrec));
        assert!(OutputFormat::from_path(Path::new("a.jsonl")) == Ok(OutputFormat::Jsonl));
        assert!(OutputFormat::from_path(Path::new("a.txt")).is_err());
    }

    #[test]
    fn export_converts_hlrec_to_csv_and_jsonl() {
        let dir = std::env::temp_dir().join(format!("haltd-cap-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let tsdb = Arc::new(Tsdb::default());
        let s = tsdb.create_series("sig".to_owned(), None, None);
        let hlrec = dir.join("rec.hlrec");
        let rec = Recorder::start(tsdb, &hlrec).unwrap();
        s.push(1_000_000_000, 3.25);
        std::thread::sleep(Duration::from_millis(250));
        rec.stop().unwrap();

        let csv_out = dir.join("out.csv");
        run_export(&hlrec, &csv_out, true, &[], false, false).unwrap();
        let csv_text = fs::read_to_string(&csv_out).unwrap();
        assert!(csv_text.contains("t_s,sig"));
        assert!(csv_text.contains("3.25"));

        let jsonl_out = dir.join("out.jsonl");
        let rows =
            finalize_capture_output(&hlrec, &jsonl_out, OutputFormat::Jsonl, None, false).unwrap();
        assert_eq!(rows, 1);
        let line = fs::read_to_string(&jsonl_out).unwrap();
        assert!(line.contains("\"series\":\"sig\""));
        assert!(line.contains("3.25"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn addr_specs_parse_scalars_arrays_and_reject_invalid() {
        assert_eq!(
            parse_addr_spec("0x2000e040:f32").unwrap(),
            vec!["*(float*)0x2000e040"]
        );
        assert_eq!(
            parse_addr_spec("0x2000e040:f32[3]").unwrap(),
            vec![
                "((float*)0x2000e040)[0]",
                "((float*)0x2000e040)[1]",
                "((float*)0x2000e040)[2]",
            ]
        );
        assert_eq!(
            parse_addr_spec("536870912:u16[2]").unwrap(),
            vec!["((uint16_t*)0x20000000)[0]", "((uint16_t*)0x20000000)[1]",]
        );
        for (spec, expected) in [
            ("0x20000000:float", "*(float*)0x20000000"),
            ("0x20000000:f64", "*(double*)0x20000000"),
            ("0x20000000:double", "*(double*)0x20000000"),
            ("0x20000000:u8", "*(uint8_t*)0x20000000"),
            ("0x20000000:uint8_t", "*(uint8_t*)0x20000000"),
            ("0x20000000:i8", "*(int8_t*)0x20000000"),
            ("0x20000000:int8_t", "*(int8_t*)0x20000000"),
            ("0x20000000:u16", "*(uint16_t*)0x20000000"),
            ("0x20000000:i16", "*(int16_t*)0x20000000"),
            ("0x20000000:u32", "*(uint32_t*)0x20000000"),
            ("0x20000000:i32", "*(int32_t*)0x20000000"),
            ("0x20000000:u64", "*(uint64_t*)0x20000000"),
            ("0x20000000:i64", "*(int64_t*)0x20000000"),
            ("0x20000000:bool", "*(bool*)0x20000000"),
        ] {
            assert_eq!(parse_addr_spec(spec).unwrap(), vec![expected]);
        }

        for bad in [
            "0x20000000",
            "notanaddr:f32",
            "0x20000000:badtype",
            "0x20000000:f32[0]",
            "0x20000000:f32[65]",
            "0x20000000:f32[abc]",
            "0x20000000:f32]",
            "0xfffffffc:u64",
            "0xffffffff:u32[2]",
        ] {
            assert!(parse_addr_spec(bad).is_err(), "{bad:?} should fail");
        }
    }
}
