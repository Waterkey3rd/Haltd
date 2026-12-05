//! Project context discovery (`haltd project`).

use std::fs;
use std::path::{Path, PathBuf};

use engine::project::{family_for_device, ProjectConfig};
use serde::Serialize;
use serde_json::Value;

use crate::cli_error::CliError;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub ok: bool,
    pub root: String,
    pub device: Option<String>,
    pub family: Option<String>,
    pub interface: Option<String>,
    pub speed_khz: Option<u64>,
    pub elf: Option<String>,
    pub elf_exists: bool,
    pub svd: Option<String>,
    pub pre_launch_task: Option<String>,
    pub build_command: Option<String>,
    pub project_yaml: Option<String>,
    pub freeze_on_halt: Vec<String>,
    pub active_preset: Option<String>,
    pub preset_signals: usize,
}

/// Strip `//` and `/* ... */` comments outside strings so `.vscode/*.json` parses reliably.
pub fn strip_jsonc_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i]);
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn expand_ws_var(raw: &str, root: &Path) -> String {
    let root_str = root.to_string_lossy();
    raw.replace("${workspaceFolder}", &root_str)
}

fn parse_jsonc(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let stripped = strip_jsonc_comments(&text);
    serde_json::from_str(&stripped).ok()
}

fn find_build_command(root: &Path, task_label: Option<&str>) -> Option<String> {
    let tasks_val = parse_jsonc(&root.join(".vscode/tasks.json"));
    if let (Some(label), Some(tasks_json)) = (task_label, tasks_val.as_ref()) {
        if let Some(tasks) = tasks_json["tasks"].as_array() {
            if let Some(found) = tasks.iter().find(|t| t["label"].as_str() == Some(label)) {
                if let Some(cmd) = found["command"].as_str() {
                    let args: Vec<&str> = found["args"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let raw_cmd = if args.is_empty() {
                        cmd.to_owned()
                    } else {
                        format!("{cmd} {}", args.join(" "))
                    };
                    return Some(expand_ws_var(&raw_cmd, root));
                }
            }
        }
    }
    if root.join("CMakePresets.json").is_file() {
        if let Ok(text) = fs::read_to_string(root.join("CMakePresets.json")) {
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                if let Some(preset) = val["buildPresets"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|p| p["name"].as_str())
                {
                    return Some(format!("cmake --build --preset {preset}"));
                }
                if let Some(dir) = val["configurePresets"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|p| p["binaryDir"].as_str())
                {
                    let clean = dir
                        .replace("${sourceDir}/", "")
                        .replace("${sourceDir}", ".");
                    return Some(format!("cmake --build {clean}"));
                }
            }
        }
        return Some("cmake --build build".to_owned());
    }
    if root.join("CMakeLists.txt").is_file() {
        return Some("cmake --build build".to_owned());
    }
    if root.join("Makefile").is_file() {
        return Some("make -j".to_owned());
    }
    None
}

fn detect_device_from_ioc(root: &Path) -> Option<String> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("ioc") {
            if let Ok(text) = fs::read_to_string(&path) {
                for line in text.lines() {
                    if let Some(val) = line
                        .strip_prefix("Mcu.UserName=")
                        .or_else(|| line.strip_prefix("Mcu.Name="))
                    {
                        let clean = val.trim().trim_end_matches('x').trim_end_matches('X');
                        if !clean.is_empty() {
                            return Some(clean.to_owned());
                        }
                    }
                }
            }
        }
    }
    None
}

fn find_fallback_elf(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut candidates = Vec::new();
    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(
                    name,
                    ".git"
                        | "node_modules"
                        | "target"
                        | ".cache"
                        | ".vscode"
                        | "Drivers"
                        | "Middlewares"
                ) {
                    continue;
                }
                stack.push((path, depth + 1));
            } else if path.extension().and_then(|e| e.to_str()) == Some("elf") {
                candidates.push(path);
            }
        }
    }
    candidates.sort();
    candidates.into_iter().next()
}

pub fn discover_project(dir: &Path) -> Result<ProjectSummary, CliError> {
    let root = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let launch = parse_jsonc(&root.join(".vscode/launch.json"));
    let haltd_cfg = launch.as_ref().and_then(|val| {
        val["configurations"]
            .as_array()?
            .iter()
            .find(|cfg| cfg["type"].as_str() == Some("haltd"))
            .cloned()
    });

    let mut device = haltd_cfg
        .as_ref()
        .and_then(|c| c["device"].as_str().map(str::to_owned));
    if device.is_none() {
        device = detect_device_from_ioc(&root);
    }

    let interface = haltd_cfg
        .as_ref()
        .and_then(|c| c["interface"].as_str().map(str::to_owned));
    let speed_khz = haltd_cfg.as_ref().and_then(|c| c["speed"].as_u64());
    let pre_launch_task = haltd_cfg
        .as_ref()
        .and_then(|c| c["preLaunchTask"].as_str().map(str::to_owned));

    let elf_raw = haltd_cfg
        .as_ref()
        .and_then(|c| c["elf"].as_str().map(|s| expand_ws_var(s, &root)));
    let elf_path = elf_raw
        .map(PathBuf::from)
        .or_else(|| find_fallback_elf(&root));
    let elf_exists = elf_path.as_ref().is_some_and(|p| p.is_file());
    let elf = elf_path.map(|p| p.to_string_lossy().into_owned());

    let project_yaml_path = haltd_cfg
        .as_ref()
        .and_then(|c| {
            c["project"]
                .as_str()
                .map(|s| PathBuf::from(expand_ws_var(s, &root)))
        })
        .unwrap_or_else(|| root.join(".haltd/project.yaml"));
    let project_cfg = if project_yaml_path.is_file() {
        ProjectConfig::load(&project_yaml_path).ok()
    } else {
        None
    };

    let svd = haltd_cfg
        .as_ref()
        .and_then(|c| c["svd"].as_str().map(|s| expand_ws_var(s, &root)))
        .or_else(|| {
            project_cfg.as_ref().and_then(|p| {
                p.svd
                    .as_ref()
                    .map(|s| root.join(s).to_string_lossy().into_owned())
            })
        });

    let family = project_cfg
        .as_ref()
        .and_then(|p| p.target.family.clone())
        .or_else(|| {
            device
                .as_deref()
                .and_then(family_for_device)
                .map(str::to_owned)
        });

    let freeze_on_halt = project_cfg
        .as_ref()
        .map(|p| p.debug.freeze_on_halt.clone())
        .unwrap_or_default();

    let (active_preset, preset_signals) = parse_jsonc(&root.join(".haltd/timeline-presets.json"))
        .map(|val| {
            let active = val["activePreset"].as_str().map(str::to_owned);
            let count = active
                .as_deref()
                .and_then(|name| {
                    val["presets"]
                        .as_array()?
                        .iter()
                        .find(|p| p["name"].as_str() == Some(name))
                        .and_then(|p| p["signals"].as_array().map(Vec::len))
                })
                .unwrap_or(0);
            (active, count)
        })
        .unwrap_or((None, 0));

    let build_command = find_build_command(&root, pre_launch_task.as_deref());

    Ok(ProjectSummary {
        ok: true,
        root: root.to_string_lossy().into_owned(),
        device,
        family,
        interface,
        speed_khz,
        elf,
        elf_exists,
        svd,
        pre_launch_task,
        build_command,
        project_yaml: project_yaml_path
            .is_file()
            .then(|| project_yaml_path.to_string_lossy().into_owned()),
        freeze_on_halt,
        active_preset,
        preset_signals,
    })
}

pub fn print_project(summary: &ProjectSummary, json: bool) -> Result<(), CliError> {
    if json {
        let out = serde_json::to_string(summary).map_err(|e| CliError::target(e.to_string()))?;
        println!("{out}");
        return Ok(());
    }
    println!("Project {}", summary.root);
    println!(
        "  device         {}",
        summary.device.as_deref().unwrap_or("<unknown>")
    );
    if let Some(family) = &summary.family {
        println!("  family         {family}");
    }
    println!(
        "  elf            {} ({})",
        summary.elf.as_deref().unwrap_or("<none>"),
        if summary.elf_exists {
            "present"
        } else {
            "missing"
        }
    );
    if let Some(cmd) = &summary.build_command {
        println!("  build          {cmd}");
    }
    if let Some(preset) = &summary.active_preset {
        println!(
            "  activePreset   {preset} ({} signals)",
            summary.preset_signals
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_jsonc_comments_without_corrupting_urls() {
        let src = r#"{
            // comment
            "url": "http://127.0.0.1:47110/ws", /* inline */
            "device": "STM32F103C8"
        }"#;
        let val: Value = serde_json::from_str(&strip_jsonc_comments(src)).unwrap();
        assert_eq!(val["url"], "http://127.0.0.1:47110/ws");
        assert_eq!(val["device"], "STM32F103C8");
    }

    #[test]
    fn discovers_launch_tasks_and_presets_in_temp_workspace() {
        let dir = std::env::temp_dir().join(format!("haltd-proj-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".vscode")).unwrap();
        fs::create_dir_all(dir.join(".haltd")).unwrap();
        fs::write(
            dir.join(".vscode/launch.json"),
            r#"{
              "configurations": [{
                "name": "Haltd: Build & Debug",
                "type": "haltd",
                "request": "launch",
                "device": "STM32F103C8",
                "elf": "${workspaceFolder}/build/fw.elf",
                "preLaunchTask": "Build FW"
              }]
            }"#,
        )
        .unwrap();
        fs::write(
            dir.join(".vscode/tasks.json"),
            r#"{
              "tasks": [{
                "label": "Build FW",
                "command": "cmake",
                "args": ["--build", "build"]
              }]
            }"#,
        )
        .unwrap();
        fs::write(
            dir.join(".haltd/timeline-presets.json"),
            r#"{"version":1,"activePreset":"Default","presets":[{"name":"Default","signals":[{"kind":"expr","expr":"g_x","mode":"hss"}]}]}"#,
        )
        .unwrap();

        let summary = discover_project(&dir).unwrap();
        assert_eq!(summary.device.as_deref(), Some("STM32F103C8"));
        assert_eq!(summary.family.as_deref(), Some("stm32f1"));
        assert_eq!(
            summary.build_command.as_deref(),
            Some("cmake --build build")
        );
        assert_eq!(summary.active_preset.as_deref(), Some("Default"));
        assert_eq!(summary.preset_signals, 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
