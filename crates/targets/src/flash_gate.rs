//! External target Flash algorithm provenance, digest pinning, and confirmation gate.
//!
//! Pure target descriptors, memory maps, and debug overlays load zero-code from
//! user/workspace directories. External target YAMLs carrying executable
//! `flash_algorithms` MUST declare provenance (`sourceOrigin` + `blake3Hex`) and
//! be explicitly confirmed before Flash programming is allowed.

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

use probe_rs_target::ChipFamily;
use serde::{Deserialize, Serialize};

/// Provenance and confirmation status of one external target's Flash algorithm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalFlashAlgoInfo {
    pub name: String,
    pub source_origin: String,
    pub blake3_hex: String,
    pub confirmed: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ExternalFamilyEntry {
    pub family: ChipFamily,
    pub source_origin: String,
    pub blake3_hex: String,
}

impl ExternalFamilyEntry {
    pub(crate) fn new(family: ChipFamily, source_origin: String, raw_yaml: &str) -> Self {
        let blake3_hex = blake3::hash(raw_yaml.as_bytes()).to_hex().to_string();
        Self {
            family,
            source_origin,
            blake3_hex,
        }
    }
}

fn global_confirmed_digests() -> &'static Mutex<BTreeSet<String>> {
    static STORE: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn normalize_digest(digest: &str) -> String {
    digest.trim().to_ascii_lowercase()
}

/// Explicitly confirm an external target YAML's `blake3` digest for Flash execution
/// in the current daemon/CLI process.
pub fn confirm_external_flash_digest(blake3_hex: &str) {
    let norm = normalize_digest(blake3_hex);
    if !norm.is_empty() {
        global_confirmed_digests()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(norm);
    }
}

/// True if `blake3_hex` was confirmed in-process or via `HALTD_CONFIRMED_FLASH_DIGESTS`.
pub fn is_external_flash_digest_confirmed(blake3_hex: &str) -> bool {
    let norm = normalize_digest(blake3_hex);
    if norm.is_empty() {
        return false;
    }
    if global_confirmed_digests()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&norm)
    {
        return true;
    }
    std::env::var("HALTD_CONFIRMED_FLASH_DIGESTS")
        .ok()
        .is_some_and(|raw| raw.split(',').any(|item| normalize_digest(item) == norm))
}
