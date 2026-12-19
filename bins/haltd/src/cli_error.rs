//! Structured CLI errors, exit codes, and duration parsing.

use std::fmt;
use std::time::Duration;

use probe_api::ProbeError;
use serde::Serialize;
use symbols::SymbolError;

pub use haltd_protocol::exit_code;
use haltd_protocol::{diagnostic_cli_code, diagnostic_exit_code, DiagnosticDto};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEnvelope<'a> {
    pub ok: bool,
    pub exit_code: i32,
    pub code: &'a str,
    pub message: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CliError {
    pub exit_code: i32,
    pub code: &'static str,
    pub message: String,
    pub already_emitted: bool,
}

impl CliError {
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::USAGE,
            code: "INVALID_ARGUMENT",
            message: message.into(),
            already_emitted: false,
        }
    }

    pub fn write_gate(message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::USAGE,
            code: "WRITE_NOT_CONFIRMED",
            message: message.into(),
            already_emitted: false,
        }
    }

    pub fn no_probe(message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::NO_PROBE,
            code: "PROBE_CONNECTION_FAILED",
            message: message.into(),
            already_emitted: false,
        }
    }

    pub fn target(message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::TARGET_ERROR,
            code: "TARGET_ERROR",
            message: message.into(),
            already_emitted: false,
        }
    }

    pub fn symbol(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::SYMBOL_ERROR,
            code,
            message: message.into(),
            already_emitted: false,
        }
    }

    pub fn assertion(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::ASSERTION_FAILED,
            code,
            message: message.into(),
            already_emitted: false,
        }
    }

    pub fn probe_busy(message: impl Into<String>) -> Self {
        Self {
            exit_code: exit_code::PROBE_BUSY,
            code: "PROBE_BUSY",
            message: message.into(),
            already_emitted: false,
        }
    }

    /// Exit with `exit_code` after stdout JSON/summary has already been printed.
    pub fn silent(exit_code: i32) -> Self {
        Self {
            exit_code,
            code: "PROBE_DISCONNECTED",
            message: String::new(),
            already_emitted: true,
        }
    }

    pub fn from_diagnostic(diag: &DiagnosticDto) -> Self {
        Self {
            exit_code: diagnostic_exit_code(&diag.code),
            code: diagnostic_cli_code(&diag.code, &diag.message),
            message: diag.message.clone(),
            already_emitted: false,
        }
    }

    pub fn from_anyhow(err: anyhow::Error) -> Self {
        for cause in err.chain() {
            if let Some(sym) = cause.downcast_ref::<SymbolError>() {
                return match sym {
                    SymbolError::NotFound(_) => Self::symbol("SYMBOL_NOT_FOUND", err.to_string()),
                    SymbolError::Ambiguous { .. } => {
                        Self::symbol("SYMBOL_AMBIGUOUS", err.to_string())
                    }
                    SymbolError::Type(_) => Self::symbol("SYMBOL_TYPE_ERROR", err.to_string()),
                    SymbolError::Parse(_) => Self::usage(err.to_string()),
                    SymbolError::Memory(_) => Self::target(err.to_string()),
                    SymbolError::Io { .. } | SymbolError::Object(_) | SymbolError::Dwarf(_) => {
                        Self::usage(err.to_string())
                    }
                };
            }
            if let Some(probe) = cause.downcast_ref::<ProbeError>() {
                return classify_probe_error(probe, format!("{err:#}"));
            }
        }
        let msg = err.to_string();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("busy") || lower.contains("already in use") {
            return Self::probe_busy(msg);
        }
        if lower.contains("cannot open the j-link")
            || lower.contains("cannot open probe")
            || lower.contains("cannot connect to")
            || lower.contains("no probe")
        {
            return Self::no_probe(msg);
        }
        Self::target(msg)
    }

    pub fn emit_and_exit(self, json: bool) -> ! {
        if !self.already_emitted {
            if json {
                let envelope = ErrorEnvelope {
                    ok: false,
                    exit_code: self.exit_code,
                    code: self.code,
                    message: &self.message,
                };
                if let Ok(line) = serde_json::to_string(&envelope) {
                    println!("{line}");
                }
            } else {
                eprintln!("error [{}]: {}", self.code, self.message);
            }
        }
        std::process::exit(self.exit_code);
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for CliError {}

impl From<anyhow::Error> for CliError {
    fn from(value: anyhow::Error) -> Self {
        Self::from_anyhow(value)
    }
}

impl From<SymbolError> for CliError {
    fn from(value: SymbolError) -> Self {
        Self::from_anyhow(anyhow::Error::new(value))
    }
}

impl From<ProbeError> for CliError {
    fn from(value: ProbeError) -> Self {
        Self::from_anyhow(anyhow::Error::new(value))
    }
}

fn classify_probe_error(probe: &ProbeError, full_msg: String) -> CliError {
    match probe {
        ProbeError::ProbeBusy { .. } => CliError::probe_busy(full_msg),
        ProbeError::PermissionDenied { .. } => CliError {
            code: "PROBE_PERMISSION_DENIED",
            ..CliError::no_probe(full_msg)
        },
        ProbeError::LibraryLoad { .. }
        | ProbeError::ProbeNotFound { .. }
        | ProbeError::ConnectFailed { .. }
        | ProbeError::NotConnected => CliError::no_probe(full_msg),
        ProbeError::Timeout { .. } => CliError::assertion("TIMEOUT", full_msg),
        ProbeError::FlashFailed { .. }
        | ProbeError::BreakpointLimit { .. }
        | ProbeError::Memory { .. }
        | ProbeError::Unsupported(_)
        | ProbeError::ActorStopped => CliError::target(full_msg),
        ProbeError::Call { func, .. } => {
            let lower = full_msg.to_ascii_lowercase();
            if lower.contains("busy") || lower.contains("already in use") {
                CliError::probe_busy(full_msg)
            } else if func.contains("Open") || func.contains("Connect") || func.contains("EMU") {
                CliError::no_probe(full_msg)
            } else {
                CliError::target(full_msg)
            }
        }
        ProbeError::Other(_) => {
            let lower = full_msg.to_ascii_lowercase();
            if lower.contains("busy") || lower.contains("already in use") {
                CliError::probe_busy(full_msg)
            } else if lower.contains("cannot open") || lower.contains("cannot connect") {
                CliError::no_probe(full_msg)
            } else {
                CliError::target(full_msg)
            }
        }
    }
}

/// Parse durations like `"2s"`, `"500ms"`, `"250us"`, `"1.5"`, or `"2m"`.
pub fn parse_duration(raw: &str) -> Result<Duration, CliError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(CliError::usage("duration cannot be empty"));
    }
    let (num_str, mult_secs) = if let Some(v) = s.strip_suffix("ms") {
        (v.trim(), 1e-3)
    } else if let Some(v) = s.strip_suffix("us") {
        (v.trim(), 1e-6)
    } else if let Some(v) = s.strip_suffix('s') {
        (v.trim(), 1.0)
    } else if let Some(v) = s.strip_suffix('m') {
        (v.trim(), 60.0)
    } else {
        (s, 1.0)
    };
    let val: f64 = num_str
        .parse()
        .map_err(|_| CliError::usage(format!("invalid duration {raw:?}")))?;
    if !val.is_finite() || val < 0.0 {
        return Err(CliError::usage(format!(
            "duration must be non-negative: {raw:?}"
        )));
    }
    Ok(Duration::from_secs_f64(val * mult_secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_parses_units_and_rejects_bad_input() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("2s").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_duration("1.5").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse_duration("1m").unwrap(), Duration::from_secs(60));
        assert!(parse_duration("").is_err());
        assert!(parse_duration("-1s").is_err());
        assert!(parse_duration("abc").is_err());
    }

    #[test]
    fn error_classification_maps_expected_exit_codes() {
        let sym = CliError::from_anyhow(anyhow::Error::new(SymbolError::NotFound("foo".into())));
        assert_eq!(sym.exit_code, exit_code::SYMBOL_ERROR);
        assert_eq!(sym.code, "SYMBOL_NOT_FOUND");

        let parse = CliError::from_anyhow(anyhow::Error::new(SymbolError::Parse("bad".into())));
        assert_eq!(parse.exit_code, exit_code::USAGE);

        let load = CliError::from_anyhow(anyhow::Error::new(ProbeError::LibraryLoad {
            backend: "J-Link",
            path: None,
            detail: "missing".into(),
        }));
        assert_eq!(load.exit_code, exit_code::NO_PROBE);

        let missing = anyhow::Error::new(ProbeError::ProbeNotFound {
            selector: Some("12345".into()),
            detail: "absent".into(),
        });
        let not_found = CliError::from_anyhow(missing.context("cannot open probe"));
        assert_eq!(not_found.exit_code, exit_code::NO_PROBE);
        assert!(not_found.message.contains("cannot open probe"));
        assert!(not_found.message.contains("12345"));
        assert!(not_found.message.contains("absent"));

        let busy = CliError::from_anyhow(anyhow::Error::new(ProbeError::ProbeBusy {
            detail: "claimed".into(),
        }));
        assert_eq!(busy.exit_code, exit_code::PROBE_BUSY);

        let connect = CliError::from_anyhow(anyhow::Error::new(ProbeError::ConnectFailed {
            target: "STM32H723VG".into(),
            detail: "swd fail".into(),
        }));
        assert_eq!(connect.exit_code, exit_code::NO_PROBE);

        let flash = CliError::from_anyhow(anyhow::Error::new(ProbeError::FlashFailed {
            detail: "protected".into(),
        }));
        assert_eq!(flash.exit_code, exit_code::TARGET_ERROR);

        // Display message contains "in use"; must still classify as TARGET_ERROR, not PROBE_BUSY.
        let bp_limit = CliError::from_anyhow(anyhow::Error::new(ProbeError::BreakpointLimit {
            kind: "hardware breakpoints",
        }));
        assert_eq!(bp_limit.exit_code, exit_code::TARGET_ERROR);

        let timeout = CliError::from_anyhow(anyhow::Error::new(ProbeError::Timeout {
            op: "read_mem".into(),
            detail: "timed out".into(),
        }));
        assert_eq!(timeout.exit_code, exit_code::ASSERTION_FAILED);
    }
}
