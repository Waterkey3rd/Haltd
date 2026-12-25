import * as fs from "node:fs";
import { isIP } from "node:net";
import * as path from "node:path";
import {
  loadWorkspaceHaltdConfig,
  parseHaltdProjectYaml,
  upsertHaltdLocalYaml,
} from "./projectConfigCore";

export interface Selection {
  kind: "auto" | "xrdap" | "jlink" | "probe-rs";
  selector: string;
}

export interface ProbeRow extends Selection {
  transport: string;
  product: string;
  serial?: string | null;
  address?: string;
  permissionDenied?: boolean;
  busy?: boolean | null;
  ambiguous?: boolean;
}

export interface ProbeList {
  probes: ProbeRow[];
  warnings?: string[];
}

export interface Choice {
  label: string;
  description?: string;
  detail?: string;
  action?: "scan" | "manual";
  selection?: Selection;
}

export interface ProbePickerStrings {
  autoLocalUsb: string;
  ambiguousSerial: string;
  permissionDenied: string;
  probeBusy: string;
  missingSelector: string;
  scanLan: string;
  enterManually: string;
  localUsb: string;
  dllOverrideSuffix: string;
  invalidScheme: string;
  invalidTcpHost: string;
  invalidMdnsSerial: string;
}

export const DEFAULT_PROBE_PICKER_STRINGS: ProbePickerStrings = {
  autoLocalUsb: "$(plug) Automatic — local USB",
  ambiguousSerial: "Ambiguous serial — verify the address and enter it manually",
  permissionDenied: "Permission denied",
  probeBusy: "Probe busy",
  missingSelector: "Missing selector",
  scanLan: "$(search) Scan LAN for XR-DAP…",
  enterManually: "$(edit) Enter XR-DAP endpoint manually…",
  localUsb: "local USB",
  dllOverrideSuffix: " (J-Link DLL override)",
  invalidScheme: "Use tcp:<host[:port]>, mdns:<full serial>, usb:<serial> or serial:<port>",
  invalidTcpHost: "Expected a TCP hostname or IP and optional port 1–65535",
  invalidMdnsSerial: "Enter the full mDNS serial number",
};

export function endpointError(
  input: string,
  strings: ProbePickerStrings = DEFAULT_PROBE_PICKER_STRINGS,
): string | undefined {
  const raw = input.trim();
  const match = /^(tcp|mdns|serial|usb):(.+)$/.exec(raw);
  if (!match || match[2] !== match[2].trim() || /[\p{Cc}]/u.test(raw)) return strings.invalidScheme;
  const [, scheme, value] = match;
  if (scheme === "tcp" && !isIP(value)) {
    const parts = /^(\[[^\]]+\]|[a-zA-Z0-9_.-]+)(?::(\d+))?$/.exec(value);
    if (
      !parts ||
      (parts[1].startsWith("[") && isIP(parts[1].slice(1, -1)) !== 6) ||
      (parts[2] && (+parts[2] < 1 || +parts[2] > 65535))
    )
      return strings.invalidTcpHost;
  }
  if (scheme === "mdns" && /[\s:]/.test(value)) return strings.invalidMdnsSerial;
  return undefined;
}

export function probeChoices(
  rows: ProbeRow[],
  strings: ProbePickerStrings = DEFAULT_PROBE_PICKER_STRINGS,
): Choice[] {
  const choices: Choice[] = [
    { label: strings.autoLocalUsb, selection: { kind: "auto", selector: "" } },
  ];
  const groups = new Map<string, ProbeRow[]>();
  for (const [i, row] of rows.entries()) {
    const key = row.serial ? `${row.kind}:${row.serial}` : `anonymous:${i}`;
    const group = groups.get(key) ?? [];
    group.push(row);
    groups.set(key, group);
  }
  for (const group of groups.values()) {
    group.sort((a, b) => Number(a.transport === "tcp") - Number(b.transport === "tcp"));
    for (const row of group) {
      const { kind, selector } = row;
      const issue = row.ambiguous
        ? strings.ambiguousSerial
        : row.permissionDenied
          ? strings.permissionDenied
          : row.busy
            ? strings.probeBusy
            : !selector
              ? strings.missingSelector
              : undefined;
      const lan = row.transport === "tcp";
      choices.push({
        label: `${lan ? "$(radio-tower) Wi-Fi" : "$(plug) USB"} · ${row.product}`,
        description: selector || row.serial || kind,
        detail: [row.address, issue].filter(Boolean).join(" · "),
        selection: issue ? undefined : { kind, selector },
      });
    }
  }
  choices.push(
    { label: strings.scanLan, action: "scan" },
    { label: strings.enterManually, action: "manual" },
  );
  return choices;
}

function scalar(value: unknown): string | undefined {
  if (typeof value === "number" && Number.isSafeInteger(value) && value >= 0) return String(value);
  return typeof value === "string" ? value.trim() || undefined : undefined;
}

// Match launch_options in crates/server/src/dap/config.rs, including legacy serial.
export function launchOverrides(
  configs: Record<string, unknown>[],
  selected: Selection,
  strings: ProbePickerStrings = DEFAULT_PROBE_PICKER_STRINGS,
): string[] {
  const notes: string[] = [];
  for (const cfg of configs) {
    if (cfg.type !== "haltd") continue;
    const obj =
      cfg.probe && typeof cfg.probe === "object" ? (cfg.probe as Record<string, unknown>) : {};
    const kind = scalar(cfg.probeKind) ?? scalar(obj.kind) ?? scalar(cfg.probe);
    const selector =
      scalar(cfg.probeSelector) ?? scalar(cfg.serial) ?? scalar(obj.selector) ?? scalar(obj.serial);
    const dll = scalar(cfg.dll) ?? scalar(obj.dll);
    if (!kind && !selector && !dll) continue;
    notes.push(
      `${cfg.name ?? cfg.request}: ${kind ?? selected.kind} · ${(selector ?? selected.selector) || strings.localUsb}${dll ? strings.dllOverrideSuffix : ""}`,
    );
  }
  return notes;
}

export function planProbeEdit(root: string, selected: Selection) {
  const { kind, selector } = selected;
  if (
    !["auto", "jlink", "probe-rs", "xrdap"].includes(kind) ||
    (kind === "auto" ? selector !== "" : !selector.trim()) ||
    /[\p{Cc}]/u.test(selector) ||
    (kind === "xrdap" && endpointError(selector))
  ) {
    throw new Error("Invalid debug probe selection");
  }
  const file = path.join(root, ".haltd", "local.yaml");
  const read = () => (fs.existsSync(file) ? fs.readFileSync(file, "utf8") : undefined);
  const original = read();
  const current = loadWorkspaceHaltdConfig(root);
  const clearDll = kind !== "jlink" && !!current.dll;
  const edit = upsertHaltdLocalYaml(original, {
    probeKind: kind,
    probeSelector: selector,
    dll: clearDll ? "" : undefined,
  });
  const parsed = parseHaltdProjectYaml(edit.text);
  if (
    parsed.probeKind !== kind ||
    parsed.probeSelector !== selector ||
    (clearDll && parsed.dll !== "")
  ) {
    throw new Error("Cannot verify probe selection in .haltd/local.yaml");
  }
  return {
    file,
    clearDll,
    save() {
      if (read() !== original) throw new Error("local.yaml changed; select the probe again");
      if (!edit.changed) return;
      fs.mkdirSync(path.dirname(file), { recursive: true });
      const text = original?.includes("\r\n") ? edit.text.replaceAll("\n", "\r\n") : edit.text;
      fs.writeFileSync(file, text, "utf8");
    },
  };
}
