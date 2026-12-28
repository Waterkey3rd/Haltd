//! Fixed capability manifests and offline help verification for official controlled Tools (M4/P1-02).
//!
//! Single source of truth (SSOT) shared across `ControlBroker`, preview RPC, and offline CLI
//! (`haltd tool describe`). Tools never receive raw probe handles or arbitrary memory write capability.

use serde::{Deserialize, Serialize};

/// Schema version for official tool capability manifests.
pub const TOOL_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Canonical identifier of the first official controlled tool proving M4 transaction semantics.
pub const OFFICIAL_SAFE_PARAM_SWEEP_ID: &str = "official.safe_param_sweep";

/// Capability privilege tier cleanly separating read, bounded tuning, and exclusive transactions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolCapabilityTier {
    /// Read-only observation over published values or bounded plain RAM.
    Observe,
    /// Bounded numeric parameter tuning on a fixed aligned plain-RAM symbol.
    ParamTune,
    /// Exclusive multi-step hardware transaction requiring explicit controller approval.
    Exclusive,
}

impl ToolCapabilityTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Observe => "observe",
            Self::ParamTune => "paramTune",
            Self::Exclusive => "exclusive",
        }
    }
}

/// One fixed, explicitly scoped capability declared by an official tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCapabilityEntry {
    pub id: String,
    pub tier: ToolCapabilityTier,
    pub scope: String,
    pub requires_controller_approval: bool,
    pub max_ttl_ms: u64,
    pub forbidden_targets: Vec<String>,
}

/// Explicit visible feedback & recommended next step for key transaction outcomes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolFeedbackGuide {
    pub case_name: String,
    pub visible_feedback: String,
    pub next_step: String,
}

/// Immutable capability manifest for an official controlled tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCapabilityManifest {
    pub schema_version: u32,
    pub tool_id: String,
    pub version: String,
    pub title: String,
    pub summary: String,
    pub raw_memory_write_disabled: bool,
    pub controller_bypass_disabled: bool,
    pub capabilities: Vec<ToolCapabilityEntry>,
    pub non_guarantees: Vec<String>,
    pub feedback_guides: Vec<ToolFeedbackGuide>,
}

impl ToolCapabilityManifest {
    /// Render deterministic offline help text directly from the manifest (SSOT).
    pub fn render_help(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{} ({} v{})\n",
            self.title, self.tool_id, self.version
        ));
        out.push_str(&format!("{}\n\n", self.summary));

        out.push_str("Capabilities (Observe / ParamTune / Exclusive):\n");
        for cap in &self.capabilities {
            out.push_str(&format!(
                "  - [{}] {}: {} (approvalRequired={}, maxTtlMs={})\n",
                cap.tier.label(),
                cap.id,
                cap.scope,
                cap.requires_controller_approval,
                cap.max_ttl_ms
            ));
            if !cap.forbidden_targets.is_empty() {
                out.push_str(&format!(
                    "    forbidden: {}\n",
                    cap.forbidden_targets.join(", ")
                ));
            }
        }

        out.push_str("\nExplicit Non-Guarantees:\n");
        for ng in &self.non_guarantees {
            out.push_str(&format!("  - {ng}\n"));
        }

        out.push_str("\nVisible Feedback & Next Steps:\n");
        for guide in &self.feedback_guides {
            out.push_str(&format!(
                "  - {}: {} -> Next: {}\n",
                guide.case_name, guide.visible_feedback, guide.next_step
            ));
        }

        out.push_str("\nSecurity Policy:\n");
        out.push_str(&format!(
            "  - rawMemoryWriteDisabled: {}\n",
            self.raw_memory_write_disabled
        ));
        out.push_str(&format!(
            "  - controllerBypassDisabled: {}\n",
            self.controller_bypass_disabled
        ));
        out
    }

    /// Offline consistency verifier checking that rendered help matches manifest invariants
    /// and never advertises raw memory writes or controller bypasses.
    pub fn verify_help_text(&self, help_text: &str) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if !self.raw_memory_write_disabled || !self.controller_bypass_disabled {
            errors
                .push("manifest must permanently disable raw memory writes and bypass".to_owned());
        }
        if !help_text.contains(&self.tool_id) || !help_text.contains(&self.version) {
            errors.push("help text missing tool_id or version".to_owned());
        }
        for tier in ["observe", "paramTune", "exclusive"] {
            if !help_text.contains(tier) {
                errors.push(format!("help text missing capability tier {tier:?}"));
            }
        }
        for ng in &self.non_guarantees {
            if !help_text.contains(ng.as_str()) {
                errors.push(format!("help text missing non-guarantee {ng:?}"));
            }
        }
        for required_case in ["approved", "denied", "uncertain_recovery_required"] {
            if !help_text.contains(required_case) {
                errors.push(format!("help text missing feedback case {required_case:?}"));
            }
        }
        let lower = help_text.to_ascii_lowercase();
        for forbidden in [
            "write arbitrary address",
            "bypass controller",
            "auto-retry write",
        ] {
            if lower.contains(forbidden) {
                errors.push(format!(
                    "help text contains forbidden guidance {forbidden:?}"
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Canonical manifest for `official.safe_param_sweep` v1.0.0.
pub fn official_safe_param_sweep_manifest() -> ToolCapabilityManifest {
    ToolCapabilityManifest {
        schema_version: TOOL_MANIFEST_SCHEMA_VERSION,
        tool_id: OFFICIAL_SAFE_PARAM_SWEEP_ID.to_owned(),
        version: "1.0.0".to_owned(),
        title: "Official Controlled Safe Parameter Sweep Tool".to_owned(),
        summary: "Executes bounded numeric parameter steps inside a single-controller exclusive \
                  transaction with explicit approval, out-of-band cancel, and fail-closed recovery."
            .to_owned(),
        raw_memory_write_disabled: true,
        controller_bypass_disabled: true,
        capabilities: vec![
            ToolCapabilityEntry {
                id: "observe.published_and_ram".to_owned(),
                tier: ToolCapabilityTier::Observe,
                scope: "Read published telemetry values and budget-limited approved plain RAM"
                    .to_owned(),
                requires_controller_approval: false,
                max_ttl_ms: 60_000,
                forbidden_targets: vec!["mmio".to_owned(), "unmapped_region".to_owned()],
            },
            ToolCapabilityEntry {
                id: "tune.bounded_scalar_step".to_owned(),
                tier: ToolCapabilityTier::ParamTune,
                scope: "Write finite scalar values within [min, max] and rate limit to one fixed \
                        aligned plain-RAM symbol bound to device, UID, generation, and firmware digest"
                    .to_owned(),
                requires_controller_approval: true,
                max_ttl_ms: 30_000,
                forbidden_targets: vec![
                    "raw_hex_address".to_owned(),
                    "mmio".to_owned(),
                    "bitfield".to_owned(),
                    "dynamic_pointer".to_owned(),
                ],
            },
            ToolCapabilityEntry {
                id: "exclusive.sweep_transaction".to_owned(),
                tier: ToolCapabilityTier::Exclusive,
                scope: "Hold BrokerPhase::ToolTransaction while stepping and optionally restoring \
                        a declared safe value; rejects competing writes/handoffs without queueing"
                    .to_owned(),
                requires_controller_approval: true,
                max_ttl_ms: 30_000,
                forbidden_targets: vec![
                    "unapproved_flash_erase".to_owned(),
                    "detached_preemption".to_owned(),
                    "auto_resume_after_fault".to_owned(),
                ],
            },
        ],
        non_guarantees: vec![
            "cannot_undo_started_hardware_write: cancelling or revoking authority stops future \
             steps but cannot undo an SWD memory write already dispatched to hardware."
                .to_owned(),
            "process_exit_is_not_target_recovery: if the tool process crashes or disconnects after \
             a mutation started, target state is uncertain and enters RecoveryRequired."
                .to_owned(),
            "no_auto_retry_on_uncertain_outcome: link loss, timeout, or write error never retries \
             writes or resumes the core automatically."
                .to_owned(),
            "no_raw_memory_write_or_controller_bypass: raw hex addresses, MMIO, bitfields, \
             dynamic pointers, and controller bypasses are permanently rejected."
                .to_owned(),
        ],
        feedback_guides: vec![
            ToolFeedbackGuide {
                case_name: "approved".to_owned(),
                visible_feedback:
                    "transaction_started with opId, generation, target digest, and expiresAtNs."
                        .to_owned(),
                next_step:
                    "Issue bounded steps within TTL, or cancel out-of-band via cancel_tool_transaction."
                        .to_owned(),
            },
            ToolFeedbackGuide {
                case_name: "denied".to_owned(),
                visible_feedback:
                    "denied(code, detail) with zero hardware calls executed.".to_owned(),
                next_step:
                    "Inspect denial code (role_forbidden / unsupported_place / operator_denied) \
                     and do not bypass the primary controller."
                        .to_owned(),
            },
            ToolFeedbackGuide {
                case_name: "cancelled".to_owned(),
                visible_feedback:
                    "cancelled(opId, stepsExecuted); future steps blocked, already-started hardware \
                     writes are not claimed undone."
                        .to_owned(),
                next_step:
                    "Call finish_tool_transaction (optionally restoring safe value) or inspect target \
                     before starting a new operation."
                        .to_owned(),
            },
            ToolFeedbackGuide {
                case_name: "uncertain_recovery_required".to_owned(),
                visible_feedback:
                    "recovery_required(reason); all grants and tool leases revoked, further writes blocked."
                        .to_owned(),
                next_step:
                    "Do NOT retry writes blindly. Inspect hardware state and run explicit recovery \
                     re-verifying device, UID, and firmware digest."
                        .to_owned(),
            },
        ],
    }
}

/// Return all registered official controlled tool manifests.
pub fn official_tool_manifests() -> Vec<ToolCapabilityManifest> {
    vec![official_safe_param_sweep_manifest()]
}

/// Look up an official controlled tool by canonical ID or short slug.
pub fn lookup_official_tool(id_or_slug: &str) -> Option<ToolCapabilityManifest> {
    match id_or_slug.trim() {
        OFFICIAL_SAFE_PARAM_SWEEP_ID | "safe-param-sweep" | "safe_param_sweep" => {
            Some(official_safe_param_sweep_manifest())
        }
        _ => None,
    }
}
