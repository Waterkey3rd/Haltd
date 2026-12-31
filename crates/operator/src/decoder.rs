//! One request per process. Execute exactly the script whose digest was approved.
use crate::{
    plugin::{PluginManifest, PluginRole},
    proc_io::build_readonly_command,
    schema::{OperatorError, OperatorResult},
};
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub struct Instruction {
    pub offset: usize,
    pub size: usize,
    pub mnemonic: String,
    pub operands: String,
}
#[derive(Deserialize)]
struct Response {
    contract: String,
    rows: Vec<Instruction>,
}

impl PluginManifest {
    pub(crate) fn decoder_source(&self, path: &Path) -> OperatorResult<(String, String)> {
        self.validate()?;
        if self.role != PluginRole::Decoder {
            return Err(OperatorError::ManifestInvalid("expected decoder".into()));
        }
        let entry = path.with_file_name(
            self.entry
                .as_ref()
                .ok_or_else(|| OperatorError::ManifestInvalid("missing decoder entry".into()))?,
        );
        let mut script = String::new();
        fs::File::open(entry)?
            .take(24001)
            .read_to_string(&mut script)?;
        if script.len() > 24000 {
            return Err(OperatorError::ManifestInvalid(
                "decoder script exceeds 24 KB".into(),
            ));
        }
        let mut digest = blake3::Hasher::new();
        digest.update(blake3::hash(&fs::read(path)?).as_bytes());
        digest.update(script.as_bytes());
        Ok((digest.finalize().to_hex().to_string(), script))
    }

    pub fn decode(
        &self,
        path: &Path,
        pin: &str,
        base: u32,
        bytes: &[u8],
    ) -> Result<Vec<Instruction>, String> {
        if !(2..=4096).contains(&bytes.len())
            || base & 1 != 0
            || base.checked_add(bytes.len() as u32 - 1).is_none()
        {
            return Err("invalid code window".into());
        }
        let (digest, script) = self.decoder_source(path).map_err(|e| e.to_string())?;
        if digest != pin {
            return Err("decoder changed; enable it again".into());
        }
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let request = serde_json::json!({"contract":self.contract,"arch":"arm-cortex-m","isa":"thumb","endian":"little","base":format!("{base:#x}"),"bytesHex":hex});
        let mut command = build_readonly_command(&[
            "python3".into(),
            "-I".into(),
            "-S".into(),
            "-c".into(),
            script,
        ]);
        command.env_clear();
        for key in [
            "PATH",
            "SystemRoot",
            "WINDIR",
            "PATHEXT",
            "TMP",
            "TEMP",
            "TMPDIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("decoder pipes unavailable".into());
        };
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut buf = Vec::new();
            let result = input
                .write_all(request.to_string().as_bytes())
                .and_then(|_| {
                    drop(input);
                    output.take(524289).read_to_end(&mut buf).map(|_| buf)
                });
            let _ = tx.send(result);
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let response = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let success = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("decoder timed out".into());
                }
            }
        };
        if !success {
            return Err("decoder exited unsuccessfully; check plugin dependencies".into());
        }
        let raw = response
            .map_err(|_| "decoder timed out")?
            .map_err(|e| e.to_string())?;
        validate(&raw, bytes.len())
    }
}

fn validate(raw: &[u8], len: usize) -> Result<Vec<Instruction>, String> {
    if raw.len() > 524288 {
        return Err("oversized decoder response".into());
    }
    let response: Response = serde_json::from_slice(raw)
        .map_err(|_| "invalid decoder output; check plugin dependencies")?;
    if response.contract != "disassembly.v1" || response.rows.is_empty() {
        return Err("missing decoder contract or rows".into());
    }
    let mut next = 0;
    for row in &response.rows {
        if row.offset != next
            || !matches!(row.size, 2 | 4)
            || next + row.size > len
            || row.mnemonic.is_empty()
            || row.mnemonic.len() > 48
            || row.operands.len() > 256
            || row
                .mnemonic
                .chars()
                .chain(row.operands.chars())
                .any(char::is_control)
        {
            return Err("invalid decoder row".into());
        }
        next += row.size;
    }
    Ok(response.rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_out_of_bounds_or_noncontiguous_output() {
        let row = serde_json::json!({"offset":0,"size":2,"mnemonic":"nop","operands":""});
        for (rows, len, valid) in [
            (vec![&row], 2, true),
            (vec![&row], 1, false),
            (vec![&row, &row], 4, false),
        ] {
            let raw = serde_json::json!({"contract":"disassembly.v1","rows":rows}).to_string();
            assert_eq!(validate(raw.as_bytes(), len).is_ok(), valid);
        }
    }
}
