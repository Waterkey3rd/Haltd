//! Starter manifest and source templates for `haltd plugin init`.

pub(super) const RUST_CARGO_TOML: &str = r#"[workspace]

[package]
name = "haltd-plugin-bin"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "haltd-plugin-bin"
path = "main.rs"

[dependencies]
serde_json = "1"
"#;

pub(super) fn render_template(
    id: &str,
    name: &str,
    role: &str,
    lang: &str,
) -> (String, Option<&'static str>, Option<&'static str>) {
    match (role, lang) {
        ("operator", "python") => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: operator
archs: [any]
description: Read-only streaming & offline operator
entry: main.py
permissions: [read, subscribe, pushDerived]
inputs:
  - kind: scalarTrack
    name: iq
outputs:
  - id: derived.abs_iq
    kind: waveform
    unit: A
"#
            ),
            Some("main.py"),
            Some(
                r#"#!/usr/bin/env python3
"""Starter Haltd read-only operator (runs identically on live streams and HLREC v3 Runs)."""

from __future__ import annotations

import json
import sys


def main() -> None:
    streaming = False
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        kind = msg.get("type")
        if kind == "init":
            if not msg.get("readOnly", False):
                raise RuntimeError("operator requires readOnly=true")
            streaming = bool(msg.get("streaming", False))
        elif kind == "batch":
            for ev in msg.get("events", []):
                if ev.get("kind") == "sample" and ev.get("value") is not None:
                    out = {
                        "type": "waveformPoint",
                        "trackId": "derived.abs_iq",
                        "trackName": "|iq|",
                        "unit": ev.get("unit"),
                        "point": {
                            "tNs": int(ev["hostCaptureNs"]),
                            "value": abs(float(ev["value"])),
                            "invalid": False,
                            "tentative": streaming,
                            "clockEpoch": int(ev.get("clockEpoch", 0)),
                            "timeQuality": ev.get("timeQuality", {"kind": "hostCaptureOnly"}),
                            "evidence": {
                                "sourceId": ev.get("sourceId"),
                                "sourceSeq": ev.get("sourceSeq"),
                                "hostCaptureNs": int(ev["hostCaptureNs"]),
                                "timeQuality": ev.get("timeQuality", {"kind": "hostCaptureOnly"}),
                            },
                        },
                    }
                    sys.stdout.write(json.dumps(out, separators=(",", ":")) + "\n")
            if streaming:
                sys.stdout.write('{"type":"batchDone"}\n')
            sys.stdout.flush()
        elif kind == "finish":
            sys.stdout.write('{"type":"done"}\n')
            sys.stdout.flush()
            return


if __name__ == "__main__":
    main()
"#,
            ),
        ),
        ("source", "python") => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: source
archs: [any]
description: Probe-free external live data source (simulator / CAN / UART)
entry: source.py
permissions: [read, push]
"#
            ),
            Some("source.py"),
            Some(
                r#"#!/usr/bin/env python3
"""Starter Haltd probe-free live data source using stdlib HTTP JSON-RPC."""

from __future__ import annotations

import json
import math
import os
import time
import urllib.request


def rpc(url: str, token: str, method: str, params: dict) -> dict:
    payload = dict(params)
    if token:
        payload["_pluginToken"] = token
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": payload}).encode()
    req = urllib.request.Request(
        f"{url}/api/rpc", data=body, headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        return json.loads(resp.read().decode())


def main() -> None:
    url = os.environ.get("HALTD_DAEMON_URL", "http://127.0.0.1:47210")
    token = os.environ.get("HALTD_PLUGIN_TOKEN", "")
    owner = os.environ.get("HALTD_PLUGIN_ID", "com.local.source")
    reg = rpc(
        url,
        token,
        "source.register",
        {"name": "signal", "role": "source", "sourceGroup": "sim", "unit": "V", "ownerId": owner},
    )
    sid = reg["result"]["seriesId"]
    t0 = time.monotonic_ns()
    while True:
        dt_ns = time.monotonic_ns() - t0
        val = math.sin(2.0 * math.pi * 1.0 * (dt_ns / 1e9))
        rpc(
            url,
            token,
            "timeline.push",
            {"seriesId": sid, "timeMode": "serverNow", "samples": [[0, val]]},
        )
        time.sleep(0.02)


if __name__ == "__main__":
    main()
"#,
            ),
        ),
        ("tool", "python") => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: tool
archs: [any]
description: Controlled hardware tool gated by ControlBroker
entry: tool.py
permissions: [read, lease]
haltsTarget: false
"#
            ),
            Some("tool.py"),
            Some(
                r#"#!/usr/bin/env python3
"""Starter controlled tool (runs via ControlBroker tool.* RPCs)."""

from __future__ import annotations

import json
import os
import time
import urllib.request


def main() -> None:
    url = os.environ.get("HALTD_DAEMON_URL")
    token = os.environ.get("HALTD_PLUGIN_TOKEN", "")
    if url:
        body = json.dumps(
            {"jsonrpc": "2.0", "id": 1, "method": "session.status", "params": {"_pluginToken": token}}
        ).encode()
        req = urllib.request.Request(
            f"{url}/api/rpc", data=body, headers={"Content-Type": "application/json"}
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            reply = json.loads(resp.read().decode())
            if reply.get("error"):
                raise RuntimeError(str(reply["error"]))
    print("ready", flush=True)
    while True:
        time.sleep(0.2)


if __name__ == "__main__":
    main()
"#,
            ),
        ),
        ("pack", _) => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: pack
archs: [arm-cortex-m]
description: Passive declarative chip pack / overlay / SVD data bundle
permissions: []
"#
            ),
            None,
            None,
        ),
        (_, "rust") => {
            let (permissions, extra, source) = match role {
                "operator" => (
                    "read, subscribe, pushDerived",
                    "inputs: [{kind: scalarTrack, name: iq}]\noutputs: [{id: derived.abs_iq, kind: waveform, unit: A}]",
                    include_str!("../templates/operator.rs"),
                ),
                "source" => ("read, push", "", include_str!("../templates/source.rs")),
                "tool" => (
                    "read, lease",
                    "haltsTarget: false",
                    include_str!("../templates/tool.rs"),
                ),
                _ => unreachable!("validated role"),
            };
            let suffix = std::env::consts::EXE_SUFFIX;
            (
                format!(
                    r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: {role}
archs: [any]
entry: ./target/debug/haltd-plugin-bin{suffix}
permissions: [{permissions}]
{extra}
"#
                ),
                Some("main.rs"),
                Some(source),
            )
        }
        _ => unreachable!("validated role and language"),
    }
}
