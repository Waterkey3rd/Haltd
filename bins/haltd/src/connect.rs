use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use probe_api::{
    AccessWidth, ConnectCfg, Interface, Probe, ProbeConfig, ProbeKind, DEFAULT_SPEED_KHZ,
};
use serde_json::json;
use symbols::MemoryReader;

use crate::cli_error::CliError;
use crate::daemon_client::DaemonClient;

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

    #[cfg(test)]
    pub(crate) fn config(&self) -> ConnectCfg {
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

pub(crate) struct ProbeMemory<'a>(pub(crate) &'a mut dyn Probe);

impl MemoryReader for ProbeMemory<'_> {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        self.0
            .read_mem(addr, buf, AccessWidth::Auto)
            .map_err(|e| e.to_string())
    }
}

pub(crate) struct LocalFrameMemory<'a> {
    pub(crate) probe: &'a mut dyn Probe,
    pub(crate) synthetic: Vec<u8>,
}

pub(crate) const LOCAL_SYNTHETIC_BASE: u32 = 0xFFF0_0000;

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
