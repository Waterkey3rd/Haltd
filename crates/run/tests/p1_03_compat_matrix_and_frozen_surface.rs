//! M5 / P1-03 integration tests for cross-version read-only compatibility corpus,
//! unknown required vs optional features, missing index / truncated tail / missing ELF
//! bundles without in-place mutation, and frozen minimal public surface descriptor.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use haltd_run::{
    frozen_public_surface, generate_compat_corpus, hash_file_blake3, inspect_artifact_readonly,
    render_compat_matrix_markdown, verify_compat_corpus, FrozenSurfaceTier, MissingResource,
    ReadabilityClass, BUNDLE_FORMAT_VERSION, HLREC_V3_VERSION, MANIFEST_VERSION_V3,
    SUPPORTED_REQUIRED_FEATURES,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("haltd-run-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, hash_file_blake3(&p).unwrap());
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

#[test]
fn p1_03_compat_corpus_verifies_all_nine_cross_version_cases_with_zero_in_place_writes() {
    let tmp = Scratch::new("p1-03-corpus");
    let manifest = generate_compat_corpus(tmp.path()).unwrap();
    assert_eq!(manifest.cases.len(), 9);

    let before = snapshot_tree(tmp.path());
    let report = verify_compat_corpus(tmp.path()).unwrap();
    let after = snapshot_tree(tmp.path());

    // Strict zero-in-place-mutation guarantee across the entire corpus.
    assert_eq!(before, after);
    assert!(report.all_passed, "{report:#?}");
    assert_eq!(report.rows.len(), 9);

    // Check optional unknown Tag 6 + optional header feature bit skipped & recorded cleanly.
    let opt_row = report
        .rows
        .iter()
        .find(|r| r.case.name == "v3_optional_unknown_tag6")
        .unwrap();
    assert_eq!(opt_row.actual_readability, "fullRecomputable");
    assert_eq!(opt_row.skipped_optional_tags, vec![6]);
    assert_eq!(opt_row.exit_code, 0);

    // Check missing-ELF bundle lists MissingElf explicitly without mutating bundle.
    let bundle_rep = inspect_artifact_readonly(&tmp.path().join("05_v3_bundle_missing_elf"));
    assert!(bundle_rep.input_untouched);
    assert!(bundle_rep
        .missing_resources
        .contains(&MissingResource::MissingElf));
    assert!(matches!(
        bundle_rep.readability,
        ReadabilityClass::PartiallyReadable { .. }
    ));

    // Check future HLREC v4 reports detected_format_version=4 and fails cleanly.
    let v4_rep = inspect_artifact_readonly(&tmp.path().join("08_v4_future_format.hlrec3"));
    assert_eq!(v4_rep.detected_format_version, Some(4));
    assert_eq!(v4_rep.exit_code_hint, 1);
    assert!(matches!(
        v4_rep.readability,
        ReadabilityClass::Unreadable { ref error_kind, .. } if error_kind == "UnknownVersion"
    ));

    // Check unknown required header feature reports detected_required_features=1 and fails cleanly.
    let req_rep =
        inspect_artifact_readonly(&tmp.path().join("06_v3_unknown_required_header.hlrec3"));
    assert_eq!(req_rep.detected_required_features, Some(1));
    assert!(matches!(
        req_rep.readability,
        ReadabilityClass::Unreadable { ref error_kind, .. }
            if error_kind == "UnsupportedRequiredFeatures"
    ));

    // Markdown table renders cleanly with all 9 cases.
    let md = render_compat_matrix_markdown(&report);
    assert!(md.contains("v3_sealed_clean"));
    assert!(md.contains("v4_future_format_version"));
    assert!(md.contains("PASS"));
}

#[test]
fn p1_03_frozen_public_surface_snapshot_is_deterministic_and_complete() {
    let s1 = frozen_public_surface();
    let s2 = frozen_public_surface();
    assert_eq!(s1, s2);
    assert_eq!(s1.hlrec_format_version, HLREC_V3_VERSION);
    assert_eq!(s1.manifest_version, MANIFEST_VERSION_V3);
    assert_eq!(s1.bundle_format_version, BUNDLE_FORMAT_VERSION);
    assert_eq!(s1.supported_required_features, SUPPORTED_REQUIRED_FEATURES);
    assert_eq!(s1.surface_digest_blake3.len(), 64);

    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "hlrec.segment" && c.tier == FrozenSurfaceTier::FrozenV2Candidate));
    assert!(s1.contracts.iter().any(
        |c| c.name == "operator.readonly_sdk" && c.tier == FrozenSurfaceTier::FrozenV2Candidate
    ));
    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "tool.controlled_manifest"
            && c.tier == FrozenSurfaceTier::FrozenV2Candidate));
    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "catalog.declarative_pack"
            && c.tier == FrozenSurfaceTier::FrozenV2Candidate));
    assert!(s1.contracts.iter().any(
        |c| c.name == "visualizer.lua_legacy" && c.tier == FrozenSurfaceTier::DeprecatedLegacy
    ));
}
