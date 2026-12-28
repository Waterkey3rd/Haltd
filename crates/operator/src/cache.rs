//! Deterministic sidecar derived cache and non-evictable annotation store.
//!
//! Raw run segments and `run_manifest.json` are NEVER modified. Evictable derived
//! outputs live in `<cache_root>/derived/<run_id>/<cache_key>.json` and can be
//! deleted at any time and transparently recomputed to identical bytes. Human
//! annotations / non-recomputable witnesses live in `<cache_root>/protected/<run_id>/`
//! and are never touched by derived cache eviction.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use haltd_run::OpenedRun;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schema::{DerivedOutput, EvidenceRef, OperatorError, OperatorManifest, OperatorResult};

/// Full set of deterministic inputs hashed into a sidecar cache key (roadmap §5.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheKeyInput {
    pub run_id: String,
    pub input_segment_digests: Vec<String>,
    pub time_range_ns: Option<(i64, i64)>,
    pub upstream_graph_digest: String,
    pub operator_id: String,
    pub operator_version: String,
    pub operator_impl_digest: String,
    pub canonical_config_json: String,
    pub time_policy: String,
    pub knowledge_version: String,
    pub output_schema_version: u32,
}

impl CacheKeyInput {
    /// Build a cache key input for running `manifest` over `run`.
    pub fn for_run(
        run: &OpenedRun,
        manifest: &OperatorManifest,
        operator_impl_digest: String,
        config: &Value,
        time_policy: impl Into<String>,
        upstream_graph_digest: impl Into<String>,
        time_range_ns: Option<(i64, i64)>,
    ) -> OperatorResult<Self> {
        let input_segment_digests = run
            .summary()
            .segments
            .iter()
            .map(|s| s.blake3_hex.clone())
            .collect();
        Ok(Self {
            run_id: run.summary().run_id.clone(),
            input_segment_digests,
            time_range_ns,
            upstream_graph_digest: upstream_graph_digest.into(),
            operator_id: manifest.id.clone(),
            operator_version: manifest.version.clone(),
            operator_impl_digest,
            canonical_config_json: canonicalize_json(config)?,
            time_policy: time_policy.into(),
            knowledge_version: manifest.knowledge_version.clone(),
            output_schema_version: manifest.schema_version,
        })
    }

    /// Compute deterministic `blake3` digest over the raw input segment digests.
    pub fn input_digest(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(self.run_id.as_bytes());
        hasher.update(&[0u8]);
        for d in &self.input_segment_digests {
            hasher.update(d.as_bytes());
            hasher.update(&[0u8]);
        }
        hasher.finalize().to_hex().to_string()
    }

    /// Compute the deterministic `blake3` sidecar cache key hex string.
    pub fn cache_key(&self) -> OperatorResult<String> {
        let bytes = serde_json::to_vec(self)?;
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }
}

/// Non-evictable human annotation or witness persisted separately from derived cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectedAnnotation {
    pub id: String,
    pub run_id: String,
    pub author: String,
    pub t_ns: Option<i64>,
    pub text: String,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
}

/// Disk-backed sidecar store keeping evictable derived outputs separate from protected annotations.
#[derive(Clone, Debug)]
pub struct SidecarCache {
    root: PathBuf,
    refresh: bool,
}

impl SidecarCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            refresh: false,
        }
    }

    /// Ignore hits for this request only. A successful execution replaces just
    /// its derived cache entry; protected annotations are never invalidated.
    pub fn with_refresh(mut self, refresh: bool) -> Self {
        self.refresh = refresh;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn derived_dir(&self) -> PathBuf {
        self.root.join("derived")
    }

    pub fn protected_dir(&self) -> PathBuf {
        self.root.join("protected")
    }

    fn derived_path(&self, run_id: &str, cache_key: &str) -> PathBuf {
        self.derived_dir()
            .join(sanitize_segment(run_id))
            .join(format!("{cache_key}.derived.json"))
    }

    /// Load a cached derived output if present and matching `cache_key`.
    pub fn get_derived(
        &self,
        run_id: &str,
        cache_key: &str,
    ) -> OperatorResult<Option<DerivedOutput>> {
        if self.refresh {
            return Ok(None);
        }
        let path = self.derived_path(run_id, cache_key);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        let out: DerivedOutput = serde_json::from_str(&raw).map_err(|e| {
            OperatorError::CacheError(format!("corrupt derived cache {}: {e}", path.display()))
        })?;
        if out.cache_key != cache_key || out.run_id != run_id {
            return Err(OperatorError::CacheError(format!(
                "cache key mismatch in {}",
                path.display()
            )));
        }
        Ok(Some(out))
    }

    /// Atomically write an evictable derived output into the sidecar cache.
    pub fn put_derived(&self, output: &DerivedOutput) -> OperatorResult<PathBuf> {
        let path = self.derived_path(&output.run_id, &output.cache_key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let payload = serde_json::to_string_pretty(output)?;
        fs::write(&tmp, payload)?;
        fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// Evict ALL derived outputs (recomputable artifacts) without touching protected annotations.
    pub fn clear_derived(&self) -> OperatorResult<()> {
        let dir = self.derived_dir();
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// Persist a non-evictable human annotation or witness.
    pub fn save_annotation(&self, annotation: &ProtectedAnnotation) -> OperatorResult<PathBuf> {
        let dir = self
            .protected_dir()
            .join(sanitize_segment(&annotation.run_id));
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!(
            "{}.annotation.json",
            sanitize_segment(&annotation.id)
        ));
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(annotation)?)?;
        fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// List all protected annotations for `run_id`.
    pub fn list_annotations(&self, run_id: &str) -> OperatorResult<Vec<ProtectedAnnotation>> {
        let dir = self.protected_dir().join(sanitize_segment(run_id));
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let raw = fs::read_to_string(&path)?;
                out.push(serde_json::from_str(&raw)?);
            }
        }
        out.sort_by(|a: &ProtectedAnnotation, b| a.id.cmp(&b.id));
        Ok(out)
    }
}

/// Canonical JSON string with recursively sorted object keys for stable cache keys.
pub fn canonicalize_json(value: &Value) -> OperatorResult<String> {
    fn sort_value(v: &Value) -> Value {
        match v {
            Value::Object(map) => {
                let sorted: BTreeMap<String, Value> = map
                    .iter()
                    .map(|(k, val)| (k.clone(), sort_value(val)))
                    .collect();
                let mut out = serde_json::Map::with_capacity(sorted.len());
                for (k, val) in sorted {
                    out.insert(k, val);
                }
                Value::Object(out)
            }
            Value::Array(arr) => Value::Array(arr.iter().map(sort_value).collect()),
            other => other.clone(),
        }
    }
    Ok(serde_json::to_string(&sort_value(value))?)
}

fn sanitize_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
