//! Probe kind, transport, and capability metadata (DESIGN §5.1).

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Probe backend selector used in configuration and runtime diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeKind {
    #[default]
    Auto,
    #[serde(rename = "jlink")]
    JLink,
    ProbeRs,
    #[serde(rename = "xrdap")]
    XrDap,
    Mock,
}

impl ProbeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::JLink => "jlink",
            Self::ProbeRs => "probe-rs",
            Self::XrDap => "xrdap",
            Self::Mock => "mock",
        }
    }
}

impl fmt::Display for ProbeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProbeKind {
    type Err = String;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "jlink" | "j-link" => Ok(Self::JLink),
            "probe-rs" | "probers" => Ok(Self::ProbeRs),
            "xrdap" | "xr-dap" => Ok(Self::XrDap),
            "mock" => Ok(Self::Mock),
            other => Err(format!("unknown probe kind {other:?}")),
        }
    }
}

/// Physical or virtual transport carrying the probe link.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    Usb,
    Serial,
    Tcp,
    Virtual,
    #[default]
    Unknown,
}

/// Latency and jitter profile for adaptive polling, timeouts, and heartbeat tuning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkProfile {
    #[default]
    WiredLowLatency,
    SerialMediumLatency,
    WirelessHighLatency,
}

/// Runtime capabilities advertised by a connected probe backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeCapabilities {
    pub max_sample_rate_hz: u32,
    pub supports_live_mem_read: bool,
    pub supports_flash_bp: bool,
    /// Opening or releasing the backend session may clear existing hardware breakpoints.
    #[serde(default)]
    pub clears_hw_breakpoints: bool,
    pub supports_hw_sampler: bool,
    pub supports_native_rtt: bool,
    pub supports_pin_reset: bool,
    pub link_profile: LinkProfile,
    pub hw_breakpoints_hint: Option<u32>,
}

impl Default for ProbeCapabilities {
    fn default() -> Self {
        Self {
            max_sample_rate_hz: 100,
            supports_live_mem_read: true,
            supports_flash_bp: false,
            clears_hw_breakpoints: false,
            supports_hw_sampler: false,
            supports_native_rtt: false,
            supports_pin_reset: true,
            link_profile: LinkProfile::WiredLowLatency,
            hw_breakpoints_hint: None,
        }
    }
}

/// Discovered probe entry returned by backend enumeration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeDescriptor {
    pub kind: ProbeKind,
    pub transport: TransportKind,
    pub product: String,
    pub selector: String,
    pub serial: Option<String>,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    /// None when a passive scan cannot determine ownership.
    pub busy: Option<bool>,
    #[serde(default)]
    pub permission_denied: bool,
}

/// Normalized probe selection options resolved from CLI or `.haltd/local.yaml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeConfig {
    pub kind: ProbeKind,
    pub selector: Option<String>,
    /// User-supplied XR-DAP TCP pin, never populated from network discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_serial: Option<String>,
    pub dll: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::value::{Error as DeError, StrDeserializer};

    #[test]
    fn probe_kind_round_trips_expected_names() {
        for (kind, text) in [
            (ProbeKind::Auto, "auto"),
            (ProbeKind::JLink, "jlink"),
            (ProbeKind::ProbeRs, "probe-rs"),
            (ProbeKind::XrDap, "xrdap"),
            (ProbeKind::Mock, "mock"),
        ] {
            assert_eq!(kind.as_str(), text);
            assert_eq!(kind.to_string(), text);
            assert_eq!(ProbeKind::from_str(text).unwrap(), kind);
            let decoded = ProbeKind::deserialize(StrDeserializer::<DeError>::new(text)).unwrap();
            assert_eq!(decoded, kind);
        }
        assert!(ProbeKind::from_str("unknown").is_err());
    }

    #[test]
    fn default_capabilities_match_baseline_probe() {
        let caps = ProbeCapabilities::default();
        assert_eq!(caps.max_sample_rate_hz, 100);
        assert!(caps.supports_live_mem_read);
        assert!(!caps.supports_flash_bp);
        assert!(!caps.supports_hw_sampler);
        assert!(!caps.supports_native_rtt);
        assert!(caps.supports_pin_reset);
        assert_eq!(caps.link_profile, LinkProfile::WiredLowLatency);
        assert_eq!(caps.hw_breakpoints_hint, None);
    }
}
