//! Comment-preserving editor for `.haltd/project.yaml` and `.haltd/local.yaml`.
//!
//! Used as the single canonical implementation by `project.patch` JSON-RPC,
//! `haltd project set` CLI, standalone `/info` WebUI, and VS Code extension.

mod yaml_ops;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use probe_api::ProbeKind;
use serde::{Deserialize, Serialize};

use crate::project::{
    ensure_haltd_gitignore, family_for_device, LocalOverride, ProjectConfig, SpeedSetting,
};

use self::yaml_ops::{
    check_probe_section, find_probe_selector_alias, patch_yaml_document, quote_yaml, SectionSpec,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectPatch {
    pub device: Option<String>,
    pub family: Option<String>,
    pub elf: Option<String>,
    pub interface: Option<String>,
    pub speed: Option<SpeedSetting>,
    pub flash: Option<String>,
    pub run_to_main: Option<bool>,
    pub stop_on_entry: Option<bool>,
    pub mask_interrupts_on_step: Option<bool>,
    pub vector_catch: Option<bool>,
    pub freeze_on_halt: Option<Vec<String>>,
    pub build_command: Option<String>,
    pub svd: Option<String>,
    pub rtt_auto_decode: Option<bool>,
    pub rtt_auto_timeline: Option<bool>,
    pub overwrite_existing: Option<bool>,
}

impl ProjectPatch {
    pub fn is_empty(&self) -> bool {
        self.device.is_none()
            && self.family.is_none()
            && self.elf.is_none()
            && self.interface.is_none()
            && self.speed.is_none()
            && self.flash.is_none()
            && self.run_to_main.is_none()
            && self.stop_on_entry.is_none()
            && self.mask_interrupts_on_step.is_none()
            && self.vector_catch.is_none()
            && self.freeze_on_halt.is_none()
            && self.build_command.is_none()
            && self.svd.is_none()
            && self.rtt_auto_decode.is_none()
            && self.rtt_auto_timeline.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalPatch {
    pub probe_kind: Option<String>,
    pub probe_selector: Option<String>,
    pub serial: Option<String>,
    pub dll: Option<String>,
    pub elf: Option<String>,
    pub speed: Option<SpeedSetting>,
    pub flash: Option<String>,
    pub run_to_main: Option<bool>,
    pub svd: Option<String>,
    pub overwrite_existing: Option<bool>,
}

impl LocalPatch {
    pub fn is_empty(&self) -> bool {
        self.probe_kind.is_none()
            && self.probe_selector.is_none()
            && self.serial.is_none()
            && self.dll.is_none()
            && self.elf.is_none()
            && self.speed.is_none()
            && self.flash.is_none()
            && self.run_to_main.is_none()
            && self.svd.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YamlPatchOutcome {
    pub text: String,
    pub changed: bool,
    pub updated_fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePatchResult {
    pub ok: bool,
    pub changed: bool,
    pub wrote_file: Option<String>,
    pub project_yaml: Option<String>,
    pub local_yaml: Option<String>,
    pub updated_fields: Vec<String>,
    pub previous_project_content: Option<String>,
    pub previous_local_content: Option<String>,
}

fn format_speed(speed: &SpeedSetting) -> String {
    match speed {
        SpeedSetting::KHz(khz) => khz.to_string(),
        SpeedSetting::Mode(mode) => quote_yaml(mode),
    }
}

fn dedup_non_empty(items: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let t = item.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            out.push(t.to_owned());
        }
    }
    out
}

pub fn upsert_project_yaml(existing_text: Option<&str>, patch: &ProjectPatch) -> YamlPatchOutcome {
    let mut target_entries = Vec::new();
    if let Some(ref dev) = patch.device {
        target_entries.push(("device".to_owned(), quote_yaml(dev)));
    }
    let fam = patch.family.clone().or_else(|| {
        patch
            .device
            .as_deref()
            .and_then(family_for_device)
            .map(str::to_owned)
    });
    if let Some(f) = fam {
        target_entries.push(("family".to_owned(), f));
    }
    if let Some(ref elf) = patch.elf {
        target_entries.push(("elf".to_owned(), quote_yaml(elf)));
    }
    if let Some(ref iface) = patch.interface {
        target_entries.push(("interface".to_owned(), iface.clone()));
    }
    if let Some(ref speed) = patch.speed {
        target_entries.push(("speed".to_owned(), format_speed(speed)));
    }
    if let Some(ref flash) = patch.flash {
        target_entries.push(("flash".to_owned(), flash.clone()));
    }
    if let Some(v) = patch.run_to_main {
        target_entries.push(("runToMain".to_owned(), v.to_string()));
    }
    if let Some(v) = patch.stop_on_entry {
        target_entries.push(("stopOnEntry".to_owned(), v.to_string()));
    }

    let build_entries = patch
        .build_command
        .as_ref()
        .map(|cmd| vec![("command".to_owned(), quote_yaml(cmd))])
        .unwrap_or_default();

    let mut debug_entries = Vec::new();
    if let Some(v) = patch.mask_interrupts_on_step {
        debug_entries.push(("maskInterruptsOnStep".to_owned(), v.to_string()));
    }
    if let Some(v) = patch.vector_catch {
        debug_entries.push(("vectorCatch".to_owned(), v.to_string()));
    }
    if let Some(ref freeze) = patch.freeze_on_halt {
        let clean = dedup_non_empty(freeze);
        debug_entries.push(("freezeOnHalt".to_owned(), format!("[{}]", clean.join(", "))));
    }

    let mut rtt_entries = Vec::new();
    if let Some(v) = patch.rtt_auto_decode {
        rtt_entries.push(("autoDecode".to_owned(), v.to_string()));
    }
    if let Some(v) = patch.rtt_auto_timeline {
        rtt_entries.push(("autoTimeline".to_owned(), v.to_string()));
    }

    let fresh = existing_text.is_none_or(|s| s.trim().is_empty());
    let mut sections = vec![
        SectionSpec {
            name: "target",
            entries: target_entries,
            emit_blank_before_fresh: false,
        },
        SectionSpec {
            name: "build",
            entries: build_entries,
            emit_blank_before_fresh: true,
        },
    ];
    if !fresh {
        sections.push(SectionSpec {
            name: "debug",
            entries: debug_entries,
            emit_blank_before_fresh: false,
        });
        sections.push(SectionSpec {
            name: "rtt",
            entries: rtt_entries,
            emit_blank_before_fresh: false,
        });
    }

    let init_mask = patch.mask_interrupts_on_step.unwrap_or(true);
    let init_vector = patch.vector_catch.unwrap_or(true);
    let init_freeze = patch
        .freeze_on_halt
        .as_ref()
        .map(|v| format!("[{}]", dedup_non_empty(v).join(", ")))
        .unwrap_or_else(|| "[]".to_owned());
    let fresh_tail = vec![
        String::new(),
        "debug:".to_owned(),
        format!("  maskInterruptsOnStep: {init_mask}"),
        format!("  vectorCatch: {init_vector}"),
        "  flashBreakpoints: auto".to_owned(),
        format!("  freezeOnHalt: {init_freeze}"),
        String::new(),
        "sampling:".to_owned(),
        "  periodUs: 1000".to_owned(),
        "  watchRateHz: 5".to_owned(),
        String::new(),
        "rtt:".to_owned(),
        format!("  autoDecode: {}", patch.rtt_auto_decode.unwrap_or(true)),
        format!(
            "  autoTimeline: {}",
            patch.rtt_auto_timeline.unwrap_or(true)
        ),
        String::new(),
        "recording:".to_owned(),
        "  autoRolling: true".to_owned(),
        "  retentionSecs: 300".to_owned(),
        "  maxSizeMb: 512".to_owned(),
    ];

    patch_yaml_document(
        existing_text,
        &[
            "# Haltd official project configuration (team-shared)",
            "# Machine-local probe selection belongs in .haltd/local.yaml (gitignored).",
        ],
        &sections,
        &fresh_tail,
        patch.svd.as_deref(),
        patch.overwrite_existing.unwrap_or(true),
        "",
    )
}

pub fn upsert_local_yaml(
    existing_text: Option<&str>,
    patch: &LocalPatch,
) -> Result<YamlPatchOutcome, String> {
    if patch.probe_kind.is_some() {
        if let Some(text) = existing_text {
            check_probe_section(text)?;
        }
    }
    let mut probe_entries = Vec::new();
    if let Some(ref kind) = patch.probe_kind {
        let parsed: ProbeKind = kind
            .parse()
            .map_err(|_| format!("Invalid debug probe kind {kind:?}"))?;
        probe_entries.push(("kind".to_owned(), parsed.as_str().to_owned()));
    }
    if let Some(selector) = patch.probe_selector.as_deref().or(patch.serial.as_deref()) {
        if selector.chars().any(char::is_control) {
            return Err("Invalid debug probe selector (control characters disallowed)".to_owned());
        }
        let alias = find_probe_selector_alias(existing_text.unwrap_or(""))?;
        probe_entries.push((alias.to_owned(), quote_yaml(selector)));
    }
    if let Some(ref dll) = patch.dll {
        probe_entries.push(("dll".to_owned(), quote_yaml(dll)));
    }

    let mut target_entries = Vec::new();
    if let Some(ref elf) = patch.elf {
        target_entries.push(("elf".to_owned(), quote_yaml(elf)));
    }
    if let Some(ref speed) = patch.speed {
        target_entries.push(("speed".to_owned(), format_speed(speed)));
    }
    if let Some(ref flash) = patch.flash {
        target_entries.push(("flash".to_owned(), flash.clone()));
    }
    if let Some(v) = patch.run_to_main {
        target_entries.push(("runToMain".to_owned(), v.to_string()));
    }

    let mut sections = Vec::new();
    if !probe_entries.is_empty() {
        sections.push(SectionSpec {
            name: "probe",
            entries: probe_entries,
            emit_blank_before_fresh: false,
        });
    }
    if !target_entries.is_empty() {
        sections.push(SectionSpec {
            name: "target",
            entries: target_entries,
            emit_blank_before_fresh: !sections.is_empty(),
        });
    }
    if sections.is_empty() && patch.svd.is_none() {
        return Ok(YamlPatchOutcome {
            text: existing_text.unwrap_or("").to_owned(),
            changed: false,
            updated_fields: Vec::new(),
        });
    }

    Ok(patch_yaml_document(
        existing_text,
        &["# Machine-local Haltd overrides (automatically gitignored)"],
        &sections,
        &[],
        patch.svd.as_deref(),
        patch.overwrite_existing.unwrap_or(true),
        "local.",
    ))
}

fn preserve_crlf(original: Option<&str>, text: String) -> String {
    if original.is_some_and(|s| s.contains("\r\n")) {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

/// Apply shared project and/or machine-local patches to `<root>/.haltd/{project,local}.yaml`.
///
/// Automatically routes `speed`/`elf`/`flash`/`runToMain` into `local.yaml` when `local.yaml`
/// already overrides them so machine-local overrides do not silently shadow UI edits.
pub fn patch_workspace(
    root: &Path,
    project: Option<&ProjectPatch>,
    local: Option<&LocalPatch>,
) -> Result<WorkspacePatchResult, String> {
    let haltd_dir = root.join(".haltd");
    fs::create_dir_all(&haltd_dir)
        .map_err(|e| format!("cannot create {}: {e}", haltd_dir.display()))?;
    ensure_haltd_gitignore(root).map_err(|e| format!("cannot update .haltd/.gitignore: {e}"))?;

    let project_path = haltd_dir.join("project.yaml");
    let local_path = haltd_dir.join("local.yaml");
    let prev_project = fs::read_to_string(&project_path).ok();
    let prev_local = fs::read_to_string(&local_path).ok();
    let existing_local_cfg = prev_local
        .as_deref()
        .and_then(|s| serde_yaml::from_str::<LocalOverride>(s).ok())
        .unwrap_or_default();

    let mut project_patch = project.cloned().unwrap_or_default();
    let mut local_patch = local.cloned().unwrap_or_default();

    // Prevent existing local.yaml overrides from silently shadowing edited project fields.
    if project_patch.speed.is_some() && existing_local_cfg.target.speed.is_some() {
        local_patch.speed = project_patch.speed.take();
    }
    if project_patch.elf.is_some() && existing_local_cfg.target.elf.is_some() {
        local_patch.elf = project_patch.elf.take();
    }
    if project_patch.flash.is_some() && existing_local_cfg.target.flash.is_some() {
        local_patch.flash = project_patch.flash.take();
    }
    if project_patch.run_to_main.is_some() && existing_local_cfg.target.run_to_main.is_some() {
        local_patch.run_to_main = project_patch.run_to_main.take();
    }

    // Clear inherited J-Link DLL when switching to a non-J-Link probe.
    if let Some(ref kind) = local_patch.probe_kind {
        if kind != "jlink" && local_patch.dll.is_none() {
            let effective = ProjectConfig::load_workspace(root).unwrap_or_default();
            if effective.effective_probe_config().dll.is_some() {
                local_patch.dll = Some(String::new());
            }
        }
    }

    let mut updated_fields = Vec::new();
    let mut wrote_local = false;
    let mut wrote_project = false;

    if !local_patch.is_empty() {
        let outcome = upsert_local_yaml(prev_local.as_deref(), &local_patch)?;
        serde_yaml::from_str::<LocalOverride>(&outcome.text)
            .map_err(|e| format!("generated invalid local.yaml: {e}"))?;
        if outcome.changed || prev_local.is_none() {
            let final_text = preserve_crlf(prev_local.as_deref(), outcome.text);
            fs::write(&local_path, final_text)
                .map_err(|e| format!("cannot write {}: {e}", local_path.display()))?;
            wrote_local = true;
            updated_fields.extend(outcome.updated_fields);
        }
    }

    if !project_patch.is_empty() {
        let outcome = upsert_project_yaml(prev_project.as_deref(), &project_patch);
        serde_yaml::from_str::<ProjectConfig>(&outcome.text)
            .map_err(|e| format!("generated invalid project.yaml: {e}"))?;
        if outcome.changed || prev_project.is_none() {
            let final_text = preserve_crlf(prev_project.as_deref(), outcome.text);
            fs::write(&project_path, final_text)
                .map_err(|e| format!("cannot write {}: {e}", project_path.display()))?;
            wrote_project = true;
            updated_fields.extend(outcome.updated_fields);
        }
    }

    let wrote_file = match (wrote_project, wrote_local) {
        (true, true) => Some("both".to_owned()),
        (true, false) => Some("project".to_owned()),
        (false, true) => Some("local".to_owned()),
        (false, false) => None,
    };

    Ok(WorkspacePatchResult {
        ok: true,
        changed: wrote_file.is_some(),
        wrote_file,
        project_yaml: project_path
            .is_file()
            .then(|| project_path.to_string_lossy().into_owned()),
        local_yaml: local_path
            .is_file()
            .then(|| local_path.to_string_lossy().into_owned()),
        updated_fields,
        previous_project_content: prev_project,
        previous_local_content: prev_local,
    })
}

#[cfg(test)]
mod tests;
