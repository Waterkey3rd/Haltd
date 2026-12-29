use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Args;
use probe_api::actor::ProbeActor;
use rtt::Rtt;
use sampler::{Binding, RttAuto, Sampler, SamplingConfig};
use serde_json::json;
use symbols::{LoadOptions, SymbolDb};
use tsdb::Tsdb;

use crate::capture::ensure_parent_dir;
use crate::cli_error::{parse_duration, CliError};
use crate::connect::Connection;
use crate::daemon_client::resolve_daemon;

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

    if let Some(daemon) = resolve_daemon(port, no_daemon, &args.connection)? {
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
        let resolved_elf = crate::resolve_project_elf(args.elf.as_deref())?;
        let elf = resolved_elf.as_deref().ok_or_else(|| {
            CliError::usage(
                "standalone `haltd rtt` requires --elf or target.elf in .haltd/project.yaml",
            )
        })?;
        let db = Arc::new(
            SymbolDb::load(elf, &LoadOptions::default())
                .map_err(|e| CliError::usage(format!("cannot load {}: {e}", elf.display())))?,
        );
        let (probe, cfg) = args.connection.connect_resolved(Some(elf))?;
        if !probe.capabilities().supports_native_rtt {
            return Err(CliError::target("not supported: native RTT"));
        }
        let probe_info = probe.info();
        let memory = targets::TargetRegistry::for_workspace(cfg.workspace.as_deref())
            .map(|reg| reg.memory_bounds_for(&cfg.device, None))
            .unwrap_or_else(|_| {
                targets::TargetRegistry::builtin().memory_bounds_for(&cfg.device, None)
            });

        let actor = ProbeActor::spawn(probe);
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
            if let Some((bytes, next)) = rtt
                .terminal_read(channel, cursor)
                .map_err(CliError::target)?
            {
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
