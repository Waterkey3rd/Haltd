//! Unified architecture-neutral plugin manifest (`haltd-plugin.yaml`), role/permission
//! validation, discovery, and content-addressed trust pinning.
//!
//! Converges plugins into four executable roles (`source`, `operator`, `decoder`, `tool`) plus
//! passive declarative data packs (`pack`). Strictly architecture-neutral: never exposes
//! Cortex-M register enums or probe handles in the manifest contract.

use std::fs;
use std::path::{Path, PathBuf};

use haltd_run::hash_file_blake3;
use serde::{Deserialize, Serialize};

use crate::schema::{
    OperatorError, OperatorInputDecl, OperatorManifest, OperatorOutputDecl, OperatorResult,
    OperatorRuntime, OPERATOR_SCHEMA_VERSION,
};

pub const PLUGIN_MANIFEST_FILE: &str = "haltd-plugin.yaml";
pub const PLUGIN_SCHEMA_VERSION: u32 = 1;

/// Canonical plugin role separating data producers, read-only analyzers, controlled hardware tools,
/// and zero-code declarative packs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginRole {
    /// Probe-free external data producer (simulator, CAN box, UART, HIL generator).
    Source,
    /// Read-only decoder/analyzer running identically on live streams and sealed HLREC v3 Runs.
    Operator,
    /// Controlled stateful hardware tool gated by `ControlBroker` and `BrokerPhase::ToolTransaction`.
    Tool,
    /// Passive declarative data pack (Chip Pack / overlay / SVD / type rules; executes no code).
    Pack,
    Decoder,
}

impl PluginRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Operator => "operator",
            Self::Tool => "tool",
            Self::Pack => "pack",
            Self::Decoder => "decoder",
        }
    }
}

/// Fine-grained capability permission enforced by the plugin host & token gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginPermission {
    Read,
    Subscribe,
    Push,
    PushDerived,
    Control,
    Flash,
    Lease,
}

/// Where a plugin's sandboxed UI iframe should mount inside the WebUI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginUiSlot {
    /// Modal dialog opened from the Derived drawer (default for backward compatibility).
    #[default]
    Dialog,
    /// Docked tab inside the main Timeline bottom inspector drawer (e.g. FFT, Spectrogram).
    Drawer,
    /// Standalone panel/view launched from the plugin host.
    Panel,
}

/// Optional UI panel, stylesheet, or ES-module frontend extension declaration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUiDecl {
    pub title: String,
    /// Relative directory or HTML file served under `/plugins/<id>/ui/` (or `builtin://<id>`).
    /// May be empty when the plugin only provides `extension` and/or `styles`.
    #[serde(default)]
    pub entry: String,
    /// Mounting slot inside the WebUI (`dialog`, `drawer`, or `panel`).
    #[serde(default)]
    pub slot: PluginUiSlot,
    /// Explicit subset of RPC methods this plugin UI may invoke via the bridge.
    #[serde(default)]
    pub allowed_rpcs: Vec<String>,
    /// Optional ES Module entrypoint (relative to the UI root) dynamically imported into
    /// the host WebUI once this plugin is trusted.
    #[serde(default)]
    pub extension: Option<String>,
    /// Optional CSS stylesheet paths (relative to the UI root) injected into the host WebUI
    /// once this plugin is trusted (e.g. themes, wallpapers, typography overrides).
    #[serde(default)]
    pub styles: Vec<String>,
}

fn is_safe_rel_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let p = Path::new(trimmed);
    !p.is_absolute()
        && !p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
}

fn default_plugin_schema() -> u32 {
    PLUGIN_SCHEMA_VERSION
}

fn default_archs() -> Vec<String> {
    vec!["any".to_owned()]
}

fn default_knowledge_version() -> String {
    "v1".to_owned()
}

/// One declarative configuration field exposed by a plugin in `haltd-plugin.yaml`
/// (e.g. UART serial port & baud rate, CAN interface, alert threshold).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginConfigField {
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(rename = "type", default = "default_config_field_type")]
    pub kind: String,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// Optional environment variable injected into supervised `source`/`tool` processes.
    #[serde(default)]
    pub env: Option<String>,
}

fn default_config_field_type() -> String {
    "string".to_owned()
}

/// Unified `haltd-plugin.yaml` manifest shared across daemon host, offline analyzer, and CLI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    #[serde(default = "default_plugin_schema")]
    pub schema_version: u32,
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub version: String,
    pub role: PluginRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// Target architectures supported (default `["any"]`; e.g. `["arm-cortex-m", "riscv32"]`).
    #[serde(default = "default_archs")]
    pub archs: Vec<String>,
    #[serde(default)]
    pub description: String,
    /// Relative script/executable path for `source`/`operator`/`tool` plugins.
    #[serde(default)]
    pub entry: Option<String>,
    /// Optional explicit runtime override (auto-inferred from `entry` when omitted).
    #[serde(default)]
    pub runtime: Option<OperatorRuntime>,
    #[serde(default)]
    pub permissions: Vec<PluginPermission>,
    /// Must be `true` if a `tool` plugin can halt, reset, or reprogram a target.
    #[serde(default)]
    pub halts_target: bool,
    #[serde(default)]
    pub inputs: Vec<OperatorInputDecl>,
    #[serde(default)]
    pub outputs: Vec<OperatorOutputDecl>,
    #[serde(default)]
    pub config_schema: Vec<PluginConfigField>,
    #[serde(default = "default_knowledge_version")]
    pub knowledge_version: String,
    #[serde(default)]
    pub ui: Option<PluginUiDecl>,
}

impl PluginManifest {
    /// Load and validate a `haltd-plugin.yaml` (or legacy `.manifest.json` operator file).
    pub fn load(path: &Path) -> OperatorResult<Self> {
        let raw = fs::read_to_string(path)?;
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        let manifest: Self = if is_json {
            // Backward-compatible loader for existing JSON `OperatorManifest` files.
            match serde_json::from_str::<Self>(&raw) {
                Ok(m) => m,
                Err(_) => {
                    let legacy: OperatorManifest = serde_json::from_str(&raw)?;
                    legacy.validate()?;
                    Self::from_operator_manifest(legacy)
                }
            }
        } else {
            serde_yaml::from_str(&raw)
                .map_err(|e| OperatorError::ManifestInvalid(format!("invalid YAML: {e}")))?
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Upgrade a legacy `OperatorManifest` into the unified `PluginManifest` representation.
    pub fn from_operator_manifest(op: OperatorManifest) -> Self {
        Self {
            schema_version: PLUGIN_SCHEMA_VERSION,
            contract: None,
            id: op.id.clone(),
            name: op.id,
            version: op.version,
            role: PluginRole::Operator,
            archs: default_archs(),
            description: op.description,
            entry: None,
            runtime: Some(op.runtime),
            permissions: vec![
                PluginPermission::Read,
                PluginPermission::Subscribe,
                PluginPermission::PushDerived,
            ],
            halts_target: false,
            inputs: op.inputs,
            outputs: op.outputs,
            config_schema: Vec::new(),
            knowledge_version: op.knowledge_version,
            ui: None,
        }
    }

    /// Enforce strict role-to-permission boundaries and schema invariants.
    pub fn validate(&self) -> OperatorResult<()> {
        if self.schema_version != PLUGIN_SCHEMA_VERSION {
            return Err(OperatorError::ManifestInvalid(format!(
                "unsupported plugin schemaVersion {} (expected {PLUGIN_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.id.trim().is_empty()
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(OperatorError::ManifestInvalid(format!(
                "invalid plugin id {:?}",
                self.id
            )));
        }
        if self.version.trim().is_empty() {
            return Err(OperatorError::ManifestInvalid(
                "plugin version must be non-empty".to_owned(),
            ));
        }
        if self.archs.is_empty() || self.archs.iter().any(|a| a.trim().is_empty()) {
            return Err(OperatorError::ManifestInvalid(
                "plugin archs must contain at least one non-empty architecture".to_owned(),
            ));
        }

        if self.role == PluginRole::Decoder {
            if self.contract.as_deref() != Some("disassembly.v1")
                || self.archs != ["arm-cortex-m"]
                || self.ui.is_some()
                || self.runtime.is_some()
                || !self.inputs.is_empty()
                || !self.outputs.is_empty()
                || !self.config_schema.is_empty()
                || !self
                    .entry
                    .as_deref()
                    .is_some_and(|s| is_safe_rel_path(s) && s.ends_with(".py"))
            {
                return Err(OperatorError::ManifestInvalid("expected disassembly.v1 Cortex-M decoder with a relative Python entry and no UI or streams".into()));
            }
        } else if self.contract.is_some() {
            return Err(OperatorError::ManifestInvalid(
                "unexpected decoder contract".into(),
            ));
        }
        // Enforce strict privilege separation per role.
        for &perm in &self.permissions {
            let allowed = match self.role {
                PluginRole::Source => {
                    matches!(perm, PluginPermission::Read | PluginPermission::Push)
                }
                PluginRole::Operator => matches!(
                    perm,
                    PluginPermission::Read
                        | PluginPermission::Subscribe
                        | PluginPermission::PushDerived
                ),
                PluginRole::Tool => true,
                PluginRole::Pack | PluginRole::Decoder => false,
            };
            if !allowed {
                return Err(OperatorError::ManifestInvalid(format!(
                    "role {:?} is not allowed to request permission {:?}",
                    self.role, perm
                )));
            }
        }
        if self.halts_target && self.role != PluginRole::Tool {
            return Err(OperatorError::ManifestInvalid(format!(
                "only tool plugins may declare haltsTarget=true (got {:?})",
                self.role
            )));
        }
        if self.role == PluginRole::Pack && (self.entry.is_some() || self.runtime.is_some()) {
            return Err(OperatorError::ManifestInvalid(
                "pack plugins are passive data and cannot declare entry or runtime".to_owned(),
            ));
        }
        if self.role != PluginRole::Pack && self.resolved_runtime().is_none() {
            return Err(OperatorError::ManifestInvalid(format!(
                "{} plugin {:?} requires an entry or runtime",
                self.role.as_str(),
                self.id
            )));
        }
        if let Some(ui) = &self.ui {
            let has_entry = !ui.entry.trim().is_empty();
            let has_ext = ui
                .extension
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let has_styles = !ui.styles.is_empty();
            if !has_entry && !has_ext && !has_styles {
                return Err(OperatorError::ManifestInvalid(
                    "plugin UI must declare at least one of entry, extension, or styles".to_owned(),
                ));
            }
            if has_entry && !ui.entry.starts_with("builtin://") && !is_safe_rel_path(&ui.entry) {
                return Err(OperatorError::ManifestInvalid(format!(
                    "plugin UI entry {:?} must be a safe relative path",
                    ui.entry
                )));
            }
            if let Some(ext) = &ui.extension {
                if !is_safe_rel_path(ext) {
                    return Err(OperatorError::ManifestInvalid(format!(
                        "plugin UI extension {:?} must be a safe relative path",
                        ext
                    )));
                }
            }
            for style in &ui.styles {
                if !is_safe_rel_path(style) {
                    return Err(OperatorError::ManifestInvalid(format!(
                        "plugin UI style {:?} must be a safe relative path",
                        style
                    )));
                }
            }
        }
        Ok(())
    }

    /// Resolve effective execution runtime from explicit `runtime` or `entry` path.
    pub fn resolved_runtime(&self) -> Option<OperatorRuntime> {
        if let Some(rt) = &self.runtime {
            return Some(rt.clone());
        }
        let entry = self
            .entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if entry.ends_with(".py") {
            Some(OperatorRuntime::PythonSubprocess {
                script: entry.to_owned(),
                python: None,
            })
        } else {
            Some(OperatorRuntime::CommandSubprocess {
                command: vec![entry.to_owned()],
            })
        }
    }

    /// Project an `Operator` plugin manifest into the canonical [`OperatorManifest`].
    pub fn to_operator_manifest(&self) -> OperatorResult<OperatorManifest> {
        if self.role != PluginRole::Operator {
            return Err(OperatorError::ManifestInvalid(format!(
                "plugin {:?} has role {:?}, expected operator",
                self.id, self.role
            )));
        }
        let runtime = self.resolved_runtime().ok_or_else(|| {
            OperatorError::ManifestInvalid(format!("operator {:?} missing runtime/entry", self.id))
        })?;
        let manifest = OperatorManifest {
            schema_version: OPERATOR_SCHEMA_VERSION,
            id: self.id.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            runtime,
            read_only: true,
            inputs: self.inputs.clone(),
            outputs: self.outputs.clone(),
            knowledge_version: self.knowledge_version.clone(),
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Compute content-addressed `blake3` trust digest pinning manifest + entry artifact.
    pub fn trust_digest(&self, manifest_path: &Path) -> OperatorResult<String> {
        if self.role == PluginRole::Decoder {
            return self.decoder_source(manifest_path).map(|(digest, _)| digest);
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update(&fs::read(manifest_path)?);
        let base_dir = manifest_path.parent();
        if let Some(ui) = &self.ui {
            let ui_root = if !ui.entry.trim().is_empty() && !ui.entry.starts_with("builtin://") {
                let entry = resolve_entry(&ui.entry, base_dir);
                if entry.is_dir() {
                    hash_dir_blake3(&entry, &entry, &mut hasher)?;
                    Some(entry)
                } else if entry.is_file() {
                    hasher.update(hash_file_blake3(&entry)?.as_bytes());
                    entry.parent().map(Path::to_path_buf)
                } else {
                    Some(entry)
                }
            } else {
                base_dir.map(Path::to_path_buf)
            };
            if let Some(root) = ui_root {
                if let Some(ext) = &ui.extension {
                    let ext_path = root.join(ext.trim());
                    if ext_path.is_file() {
                        hasher.update(hash_file_blake3(&ext_path)?.as_bytes());
                    }
                }
                for style in &ui.styles {
                    let style_path = root.join(style.trim());
                    if style_path.is_file() {
                        hasher.update(hash_file_blake3(&style_path)?.as_bytes());
                    }
                }
            }
        }
        if let Some(rt) = self.resolved_runtime() {
            match rt {
                OperatorRuntime::BuiltinRust { name } => {
                    hasher.update(format!("builtin:{name}:{}", self.version).as_bytes());
                }
                OperatorRuntime::PythonSubprocess { script, .. } => {
                    let p = resolve_entry(&script, base_dir);
                    if p.is_file() {
                        hasher.update(hash_file_blake3(&p)?.as_bytes());
                    }
                }
                OperatorRuntime::CommandSubprocess { command } => {
                    if let Some(first) = command.first() {
                        let p = resolve_entry(first, base_dir);
                        if p.is_file() {
                            hasher.update(hash_file_blake3(&p)?.as_bytes());
                        } else {
                            hasher.update(command.join("\0").as_bytes());
                        }
                    }
                }
            }
        }
        Ok(hasher.finalize().to_hex().to_string())
    }
}

/// Origin scope of a discovered plugin (workspace plugins require explicit trust confirmation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginOrigin {
    Builtin,
    User,
    Workspace,
    Explicit,
}

/// One discovered plugin directory with its parsed manifest and trust digest.
#[derive(Clone, Debug)]
pub struct DiscoveredPlugin {
    pub manifest: PluginManifest,
    pub manifest_path: PathBuf,
    pub dir: PathBuf,
    pub origin: PluginOrigin,
    pub trust_digest: String,
}

/// Scan plugin roots for `<root>/*/haltd-plugin.yaml` or `<root>/haltd-plugin.yaml`.
pub fn discover_plugins(roots: &[(PathBuf, PluginOrigin)]) -> Vec<DiscoveredPlugin> {
    let mut found = Vec::new();
    for (root, origin) in roots {
        if !root.is_dir() {
            continue;
        }
        let direct = root.join(PLUGIN_MANIFEST_FILE);
        if direct.is_file() {
            if let Ok(item) = load_discovered(&direct, *origin) {
                found.push(item);
            }
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            let candidate = sub.join(PLUGIN_MANIFEST_FILE);
            if candidate.is_file() {
                if let Ok(item) = load_discovered(&candidate, *origin) {
                    found.push(item);
                }
            }
        }
    }
    found
}

pub fn load_discovered(
    manifest_path: &Path,
    origin: PluginOrigin,
) -> OperatorResult<DiscoveredPlugin> {
    let manifest = PluginManifest::load(manifest_path)?;
    let trust_digest = manifest.trust_digest(manifest_path)?;
    let dir = manifest_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(DiscoveredPlugin {
        manifest,
        manifest_path: manifest_path.to_path_buf(),
        dir,
        origin,
        trust_digest,
    })
}

fn resolve_entry(raw: &str, base: Option<&Path>) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(dir) = base {
        dir.join(p)
    } else {
        p.to_path_buf()
    }
}

fn hash_dir_blake3(root: &Path, dir: &Path, hasher: &mut blake3::Hasher) -> OperatorResult<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?.path());
    }
    entries.sort();
    for path in entries {
        if path.is_dir() {
            hash_dir_blake3(root, &path, hasher)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            hasher.update(rel.to_string_lossy().as_bytes());
            hasher.update(&[0]);
            hasher.update(hash_file_blake3(&path)?.as_bytes());
            hasher.update(&[0]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_manifest_enforces_role_permissions_and_arch_neutrality() {
        let dir = std::env::temp_dir().join(format!("haltd-plugin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("decode.py"), "# decoder\n").unwrap();
        let yaml = r#"
schemaVersion: 1
id: com.example.can-live
name: CAN Live Decoder
version: 0.1.0
role: operator
archs: [any]
entry: decode.py
permissions: [read, subscribe, pushDerived]
inputs:
  - kind: rawRtt
    channel: 2
outputs:
  - id: can.torque_nm
    kind: waveform
    unit: Nm
"#;
        let path = dir.join(PLUGIN_MANIFEST_FILE);
        fs::write(&path, yaml).unwrap();

        let manifest = PluginManifest::load(&path).unwrap();
        assert_eq!(manifest.role, PluginRole::Operator);
        assert_eq!(manifest.archs, vec!["any"]);
        let op = manifest.to_operator_manifest().unwrap();
        assert!(op.read_only);
        assert!(matches!(
            op.runtime,
            OperatorRuntime::PythonSubprocess { ref script, .. } if script == "decode.py"
        ));

        // Operator requesting `control` permission must be rejected.
        let mut bad = manifest.clone();
        bad.permissions.push(PluginPermission::Control);
        assert!(bad.validate().is_err());

        // Source requesting `haltsTarget` must be rejected.
        let bad_src = PluginManifest {
            role: PluginRole::Source,
            permissions: vec![PluginPermission::Push],
            halts_target: true,
            ..manifest
        };
        assert!(bad_src.validate().is_err());

        // Modifying a sibling JS file under `ui.entry` must change the trust digest.
        fs::create_dir_all(dir.join("ui")).unwrap();
        fs::write(dir.join("ui/index.html"), "<html></html>").unwrap();
        fs::write(dir.join("ui/app.js"), "console.log(1);\n").unwrap();
        let ui_yaml =
            format!("{yaml}ui:\n  title: Demo\n  entry: ui\n  allowedRpcs: [timeline.list]\n");
        fs::write(&path, ui_yaml).unwrap();
        let ui_manifest = PluginManifest::load(&path).unwrap();
        let digest_before = ui_manifest.trust_digest(&path).unwrap();
        fs::write(dir.join("ui/app.js"), "console.log(2);\n").unwrap();
        let digest_after = ui_manifest.trust_digest(&path).unwrap();
        assert_ne!(digest_before, digest_after);

        // Pure frontend theme/extension pack (no iframe entry) validates and pins styles/extension in trust_digest.
        let theme_dir = dir.join("theme-pack");
        fs::create_dir_all(&theme_dir).unwrap();
        fs::write(
            theme_dir.join("theme.css"),
            ":root { --accent: #ff00aa; }\n",
        )
        .unwrap();
        fs::write(theme_dir.join("ext.mjs"), "export function activate() {}\n").unwrap();
        let theme_path = theme_dir.join(PLUGIN_MANIFEST_FILE);
        fs::write(
            &theme_path,
            "schemaVersion: 1\nid: com.example.theme\nname: Theme\nversion: 0.1.0\nrole: pack\nui:\n  title: Theme\n  styles: [theme.css]\n  extension: ext.mjs\n",
        )
        .unwrap();
        let theme_manifest = PluginManifest::load(&theme_path).unwrap();
        let theme_d1 = theme_manifest.trust_digest(&theme_path).unwrap();
        fs::write(
            theme_dir.join("theme.css"),
            ":root { --accent: #00ffaa; }\n",
        )
        .unwrap();
        assert_ne!(theme_d1, theme_manifest.trust_digest(&theme_path).unwrap());

        // Path traversal in ui.extension or ui.styles must be rejected.
        let mut bad_ext = theme_manifest.clone();
        bad_ext.ui.as_mut().unwrap().extension = Some("../escape.js".to_owned());
        assert!(bad_ext.validate().is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
