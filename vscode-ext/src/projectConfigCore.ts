import * as fs from "fs";
import * as path from "path";
import { stripJsonComments } from "./projectSetupCore";

export interface EffectiveHaltdConfig {
  device?: string;
  family?: string;
  elf?: string;
  interface?: string;
  speed?: number | string;
  probeKind?: string;
  probeSelector?: string;
  serial?: string;
  dll?: string;
  flash?: string;
  runToMain?: boolean;
  stopOnEntry?: boolean;
  buildCommand?: string;
  svd?: string;
  projectYamlPath?: string;
  localYamlPath?: string;
}

export interface HaltdProjectPatch {
  device?: string;
  family?: string;
  elf?: string;
  interface?: string;
  speed?: number | string;
  flash?: string;
  runToMain?: boolean;
  stopOnEntry?: boolean;
  buildCommand?: string;
  svd?: string;
  rttAutoDecode?: boolean;
  rttAutoTimeline?: boolean;
  overwriteExisting?: boolean;
}

export interface HaltdLocalPatch {
  probeKind?: string;
  probeSelector?: string;
  serial?: string;
  dll?: string;
  speed?: number | string;
  svd?: string;
  overwriteExisting?: boolean;
}

export interface LegacySyncResult {
  synced: boolean;
  createdProjectYaml: boolean;
  updatedProjectYaml: boolean;
  createdLocalYaml: boolean;
  updatedLocalYaml: boolean;
  addedFields: string[];
}

export interface YamlDeviceSpan {
  value: string;
  line: number;
  valueStartCol: number;
  valueEndCol: number;
}

const REQUIRED_GITIGNORE_ENTRIES: Array<[canonical: string, aliases: string[]]> = [
  ["recordings/", ["recordings/", "recordings", "/recordings/"]],
  ["runs/", ["runs/", "runs", "/runs/"]],
  ["state.json", ["state.json", "/state.json"]],
  ["local.yaml", ["local.yaml", "/local.yaml"]],
];

const NOOP_SYNC = (): LegacySyncResult => ({
  synced: false,
  createdProjectYaml: false,
  updatedProjectYaml: false,
  createdLocalYaml: false,
  updatedLocalYaml: false,
  addedFields: [],
});

export function familyForDeviceName(device: string): string | undefined {
  const upper = device.trim().toUpperCase();
  if (upper.startsWith("STM32H74") || upper.startsWith("STM32H75")) return "stm32h74";
  if (upper.startsWith("STM32H7")) return "stm32h7";
  if (upper.startsWith("STM32G4")) return "stm32g4";
  if (upper.startsWith("STM32F1")) return "stm32f1";
  return undefined;
}

function stripYamlComment(line: string): string {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === "'" && !inDouble) inSingle = !inSingle;
    else if (ch === '"' && !inSingle && (i === 0 || line[i - 1] !== "\\")) inDouble = !inDouble;
    else if (ch === "#" && !inSingle && !inDouble && (i === 0 || /\s/.test(line[i - 1]))) {
      return line.slice(0, i);
    }
  }
  return line;
}

function unquoteYaml(raw: string): string {
  const s = raw.trim();
  if (
    s.length >= 2 &&
    ((s.startsWith('"') && s.endsWith('"')) || (s.startsWith("'") && s.endsWith("'")))
  ) {
    return s.slice(1, -1).replace(/\\"/g, '"').replace(/\\\\/g, "\\");
  }
  return s;
}

const quoteYaml = (value: string): string =>
  `"${value.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;

function parseBool(raw: string): boolean | undefined {
  const clean = unquoteYaml(raw).toLowerCase();
  return clean === "true" ? true : clean === "false" ? false : undefined;
}

function parsePosInt(raw: string): number | undefined {
  const clean = unquoteYaml(raw);
  if (!/^\d+$/.test(clean)) return undefined;
  const n = Number(clean);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
}

function splitTopFlowEntries(flowInner: string): Array<[string, string]> {
  const items: string[] = [];
  let cur = "";
  let inSingle = false;
  let inDouble = false;
  let depth = 0;
  for (let i = 0; i < flowInner.length; i++) {
    const ch = flowInner[i];
    if (ch === "'" && !inDouble) inSingle = !inSingle;
    else if (ch === '"' && !inSingle && (i === 0 || flowInner[i - 1] !== "\\"))
      inDouble = !inDouble;
    else if (!inSingle && !inDouble && (ch === "[" || ch === "{")) depth++;
    else if (!inSingle && !inDouble && (ch === "]" || ch === "}")) depth = Math.max(0, depth - 1);
    else if (!inSingle && !inDouble && depth === 0 && ch === ",") {
      if (cur.trim()) items.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) items.push(cur.trim());

  const out: Array<[string, string]> = [];
  for (const item of items) {
    const colon = item.indexOf(":");
    if (colon > 0) out.push([item.slice(0, colon).trim(), item.slice(colon + 1).trim()]);
  }
  return out;
}

interface ScannedScalar {
  section: string;
  key: string;
  rawVal: string;
  line: number;
  valueStartCol: number;
  valueEndCol: number;
  inFlow: boolean;
}

function scanYamlScalars(text: string): ScannedScalar[] {
  const out: ScannedScalar[] = [];
  const lines = text.split(/\r?\n/);
  const stack: Array<{ indent: number; key: string }> = [];

  for (let lineIdx = 0; lineIdx < lines.length; lineIdx++) {
    const rawLine = lines[lineIdx];
    const clean = stripYamlComment(rawLine).replace(/\s+$/, "");
    if (!clean.trim()) continue;
    const indent = clean.match(/^(\s*)/)?.[1].length ?? 0;
    const trimmed = clean.trim();
    if (trimmed.startsWith("-")) continue;

    while (stack.length > 0 && stack[stack.length - 1].indent >= indent) stack.pop();
    const kv = trimmed.match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (!kv) continue;
    const [, key, restRaw] = kv;
    const rest = restRaw.trim();

    if (rest === "") {
      stack.push({ indent, key });
      continue;
    }
    if (rest.startsWith("{") && rest.endsWith("}")) {
      const section = stack.length === 0 ? key : stack.map((s) => s.key).join(".");
      for (const [subKey, subVal] of splitTopFlowEntries(rest.slice(1, -1))) {
        out.push({
          section,
          key: subKey,
          rawVal: subVal,
          line: lineIdx,
          valueStartCol: 0,
          valueEndCol: 0,
          inFlow: true,
        });
      }
      continue;
    }
    let startCol = rawLine.indexOf(":") + 1;
    while (startCol < rawLine.length && (rawLine[startCol] === " " || rawLine[startCol] === "\t"))
      startCol++;
    out.push({
      section: stack.map((s) => s.key).join("."),
      key,
      rawVal: rest,
      line: lineIdx,
      valueStartCol: startCol,
      valueEndCol: clean.length,
      inFlow: false,
    });
  }
  return out;
}

const SCALAR_SETTERS: Record<
  string,
  (out: EffectiveHaltdConfig, raw: string, val: string) => void
> = {
  "probe.kind": (o, _, v) => {
    o.probeKind = v;
  },
  "probe.selector": (o, _, v) => {
    o.probeSelector = v;
    o.serial = v;
  },
  "probe.serial": (o, _, v) => {
    o.probeSelector = v;
    o.serial = v;
  },
  "probe.dll": (o, _, v) => {
    o.dll = v;
  },
  "target.device": (o, _, v) => {
    o.device = v;
  },
  "target.family": (o, _, v) => {
    o.family = v;
  },
  "target.elf": (o, _, v) => {
    o.elf = v;
  },
  "target.interface": (o, _, v) => {
    o.interface = v;
  },
  "target.dll": (o, _, v) => {
    if (!o.dll) o.dll = v;
  },
  "target.flash": (o, _, v) => {
    o.flash = v;
  },
  "target.speed": (o, r, v) => {
    o.speed = parsePosInt(r) ?? v;
  },
  "target.serial": (o, _, v) => {
    if (!o.probeSelector) {
      o.probeSelector = v;
      o.serial = v;
    }
  },
  "target.runToMain": (o, r) => {
    const b = parseBool(r);
    if (b !== undefined) o.runToMain = b;
  },
  "target.stopOnEntry": (o, r) => {
    const b = parseBool(r);
    if (b !== undefined) o.stopOnEntry = b;
  },
  "build.command": (o, _, v) => {
    o.buildCommand = v;
  },
  svd: (o, _, v) => {
    o.svd = v;
  },
};

/** Parse the subsets of `.haltd/project.yaml` or `.haltd/local.yaml` used across clients. */
export function parseHaltdProjectYaml(text: string): EffectiveHaltdConfig {
  const out: EffectiveHaltdConfig = {};
  const fields = scanYamlScalars(text);
  for (const s of fields) {
    const val = unquoteYaml(s.rawVal);
    if (!val || val === "null" || val === "~") continue;
    const fullKey = s.section ? `${s.section}.${s.key}` : s.key;
    SCALAR_SETTERS[fullKey]?.(out, s.rawVal, val);
  }
  // Explicit empty probe fields mask legacy target.* and shared project defaults.
  if (out.probeKind) {
    for (const { section, key, rawVal } of fields) {
      if (section !== "probe" || unquoteYaml(rawVal) !== "") continue;
      if (key === "selector" || key === "serial") out.probeSelector = out.serial = "";
      if (key === "dll") out.dll = "";
    }
  }
  return out;
}

/** Find every `target:` -> `device:` scalar in `.haltd/*.yaml` for VS Code diagnostics/hover. */
export function findYamlDeviceMatches(text: string): YamlDeviceSpan[] {
  return scanYamlScalars(text)
    .filter(
      (s) =>
        !s.inFlow &&
        s.section === "target" &&
        s.key === "device" &&
        s.valueEndCol >= s.valueStartCol,
    )
    .map((s) => ({
      value: unquoteYaml(s.rawVal),
      line: s.line,
      valueStartCol: s.valueStartCol,
      valueEndCol: s.valueEndCol,
    }));
}

export function resolveWorkspacePath(workspaceRoot: string, rawPath: string): string {
  const expanded = rawPath.trim().replace(/\$\{workspaceFolder\}/g, workspaceRoot);
  return path.isAbsolute(expanded)
    ? path.normalize(expanded)
    : path.resolve(workspaceRoot, expanded);
}

export function toWorkspaceRelativePath(workspaceRoot: string, rawPath: string): string {
  const rel = path.relative(
    path.resolve(workspaceRoot),
    resolveWorkspacePath(workspaceRoot, rawPath),
  );
  return rel && !rel.startsWith("..") && !path.isAbsolute(rel)
    ? rel.replace(/\\/g, "/")
    : rawPath.trim();
}

/** Load effective Haltd configuration by reading `.haltd/project.yaml` and overlaying `.haltd/local.yaml`. */
export function loadWorkspaceHaltdConfig(workspaceRoot: string): EffectiveHaltdConfig {
  const haltdDir = path.join(workspaceRoot, ".haltd");
  const projectPath = path.join(haltdDir, "project.yaml");
  const localPath = path.join(haltdDir, "local.yaml");
  const merged: EffectiveHaltdConfig = {};

  for (const [filePath, tag] of [
    [projectPath, "projectYamlPath"],
    [localPath, "localYamlPath"],
  ] as const) {
    if (!fs.existsSync(filePath)) continue;
    try {
      const parsed = parseHaltdProjectYaml(fs.readFileSync(filePath, "utf8"));
      for (const [k, v] of Object.entries(parsed) as Array<[keyof EffectiveHaltdConfig, unknown]>) {
        if (v !== undefined) (merged as Record<string, unknown>)[k] = v;
      }
      merged[tag] = filePath;
    } catch {
      // Ignore unreadable YAML
    }
  }
  if (merged.probeSelector === "") {
    delete merged.probeSelector;
    delete merged.serial;
  }
  if (merged.dll === "") delete merged.dll;
  if (merged.elf) merged.elf = resolveWorkspacePath(workspaceRoot, merged.elf);
  if (merged.svd) merged.svd = resolveWorkspacePath(workspaceRoot, merged.svd);
  return merged;
}

export function ensureHaltdGitignore(workspaceRoot: string): void {
  const haltdDir = path.join(workspaceRoot, ".haltd");
  fs.mkdirSync(haltdDir, { recursive: true });
  const gitignorePath = path.join(haltdDir, ".gitignore");
  const existing = fs.existsSync(gitignorePath) ? fs.readFileSync(gitignorePath, "utf8") : "";
  const existingLines = new Set(existing.split(/\r?\n/).map((line) => line.trim()));
  const missing = REQUIRED_GITIGNORE_ENTRIES.filter(
    ([, aliases]) => !aliases.some((a) => existingLines.has(a)),
  ).map(([canonical]) => canonical);
  if (missing.length === 0) return;

  const prefix = existing.length > 0 && !existing.endsWith("\n") ? `${existing}\n` : existing;
  fs.writeFileSync(gitignorePath, `${prefix}${missing.join("\n")}\n`, "utf8");
}

type SectionEntry = [key: string, formattedValue: string];

function upsertYamlBlock(
  lines: string[],
  sectionName: string,
  entries: SectionEntry[],
  overwrite: boolean,
): { lines: string[]; modified: string[] } {
  if (entries.length === 0) return { lines, modified: [] };

  let sectionIdx = -1;
  let sectionEndIdx = lines.length;
  let childIndent = "  ";
  let isFlowLine = false;

  for (let i = 0; i < lines.length; i++) {
    const clean = stripYamlComment(lines[i]);
    if (!clean.trim()) continue;
    const indent = clean.match(/^(\s*)/)?.[1].length ?? 0;
    const trimmed = clean.trim();
    if (indent === 0) {
      if (sectionIdx >= 0) {
        sectionEndIdx = i;
        break;
      }
      if (trimmed.startsWith(`${sectionName}:`)) {
        sectionIdx = i;
        const afterColon = trimmed.slice(sectionName.length + 1).trim();
        isFlowLine = afterColon.startsWith("{") && afterColon.endsWith("}");
      }
    } else if (sectionIdx >= 0 && !trimmed.startsWith("-")) {
      const matchIndent = clean.match(/^(\s+)/)?.[1];
      if (matchIndent) childIndent = matchIndent;
    }
  }

  const modified: string[] = [];
  if (sectionIdx < 0) {
    let insertAt = 0;
    while (
      insertAt < lines.length &&
      (lines[insertAt].trim() === "" || lines[insertAt].trim().startsWith("#"))
    ) {
      insertAt++;
    }
    const block = [`${sectionName}:`, ...entries.map(([k, v]) => `${childIndent}${k}: ${v}`)];
    if (insertAt < lines.length && lines[insertAt].trim() !== "") block.push("");
    return {
      lines: [...lines.slice(0, insertAt), ...block, ...lines.slice(insertAt)],
      modified: entries.map(([k]) => `${sectionName}.${k}`),
    };
  }

  if (isFlowLine) {
    const line = lines[sectionIdx];
    const clean = stripYamlComment(line).trimEnd();
    const pairMap = new Map(
      splitTopFlowEntries(clean.slice(clean.indexOf("{") + 1, clean.lastIndexOf("}"))),
    );
    for (const [k, v] of entries) {
      if (!pairMap.has(k) || overwrite) {
        pairMap.set(k, v);
        modified.push(`${sectionName}.${k}`);
      }
    }
    if (modified.length === 0) return { lines, modified: [] };
    const next = [...lines];
    next[sectionIdx] = `${sectionName}: { ${Array.from(pairMap)
      .map(([k, v]) => `${k}: ${v}`)
      .join(", ")} }${line.slice(clean.length)}`;
    return { lines: next, modified };
  }

  const next = [...lines];
  const childLines = new Map<string, number>();
  let lastNonEmpty = sectionIdx;
  for (let i = sectionIdx + 1; i < sectionEndIdx; i++) {
    const clean = stripYamlComment(next[i]);
    if (!clean.trim()) continue;
    lastNonEmpty = i;
    const kv = clean.trim().match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (kv) childLines.set(kv[1], i);
  }

  const toAppend: SectionEntry[] = [];
  for (const [k, v] of entries) {
    const idx = childLines.get(k);
    if (idx === undefined) {
      toAppend.push([k, v]);
      continue;
    }
    const clean = stripYamlComment(next[idx]);
    const currentVal = clean.replace(/^\s*[A-Za-z0-9_]+\s*:\s*/, "").trim();
    const isEmpty = !currentVal || currentVal === "null" || currentVal === "~";
    if (!overwrite && !isEmpty) continue;
    const comment = next[idx].slice(clean.length);
    const lineIndent = next[idx].match(/^(\s*)/)?.[1] ?? childIndent;
    const replacement = `${lineIndent}${k}: ${v}${comment ? ` ${comment.trimStart()}` : ""}`;
    if (next[idx] !== replacement) {
      next[idx] = replacement;
      modified.push(`${sectionName}.${k}`);
    }
  }
  if (toAppend.length > 0) {
    next.splice(lastNonEmpty + 1, 0, ...toAppend.map(([k, v]) => `${childIndent}${k}: ${v}`));
    modified.push(...toAppend.map(([k]) => `${sectionName}.${k}`));
  }
  return { lines: next, modified };
}

function upsertTopScalar(
  lines: string[],
  key: string,
  formattedValue: string,
  overwrite: boolean,
): { lines: string[]; modified: boolean } {
  for (let i = 0; i < lines.length; i++) {
    const clean = stripYamlComment(lines[i]);
    if (!clean.trim() || (clean.match(/^(\s*)/)?.[1].length ?? 0) !== 0) continue;
    const kv = clean.trim().match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (!kv || kv[1] !== key) continue;
    const cur = kv[2].trim();
    if (!overwrite && cur && cur !== "null" && cur !== "~") return { lines, modified: false };
    const comment = lines[i].slice(clean.length);
    const updated = `${key}: ${formattedValue}${comment ? ` ${comment.trimStart()}` : ""}`;
    if (updated === lines[i]) return { lines, modified: false };
    const next = [...lines];
    next[i] = updated;
    return { lines: next, modified: true };
  }
  const next = [...lines];
  if (next.length > 0 && next[next.length - 1].trim() !== "") next.push("");
  next.push(`${key}: ${formattedValue}`);
  return { lines: next, modified: true };
}

function patchYamlDocument(
  existingText: string | undefined,
  spec: {
    header: string[];
    sections: Array<{ name: string; entries: SectionEntry[]; emitBlankBeforeFresh?: boolean }>;
    freshTail?: string[];
    topSvd?: string;
    overwrite: boolean;
    fieldPrefix: string;
  },
): { text: string; changed: boolean; updatedFields: string[] } {
  if (!existingText?.trim()) {
    const out = [...spec.header];
    const updatedFields: string[] = [];
    for (const sec of spec.sections) {
      if (sec.entries.length === 0 && sec.name !== "target") continue;
      if (sec.emitBlankBeforeFresh) out.push("");
      out.push(`${sec.name}:`);
      for (const [k, v] of sec.entries) {
        out.push(`  ${k}: ${v}`);
        updatedFields.push(`${spec.fieldPrefix}${sec.name}.${k}`);
      }
    }
    if (spec.freshTail) out.push(...spec.freshTail);
    if (spec.topSvd) {
      if (spec.freshTail) out.push("");
      out.push(`svd: ${quoteYaml(spec.topSvd)}`);
      updatedFields.push(`${spec.fieldPrefix}svd`);
    }
    return { text: `${out.join("\n")}\n`, changed: true, updatedFields };
  }

  let lines = existingText.split(/\r?\n/);
  while (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
  const updatedFields: string[] = [];

  for (const sec of spec.sections) {
    const res = upsertYamlBlock(lines, sec.name, sec.entries, spec.overwrite);
    lines = res.lines;
    updatedFields.push(...res.modified.map((f) => `${spec.fieldPrefix}${f}`));
  }
  if (spec.topSvd) {
    const res = upsertTopScalar(lines, "svd", quoteYaml(spec.topSvd), spec.overwrite);
    lines = res.lines;
    if (res.modified) updatedFields.push(`${spec.fieldPrefix}svd`);
  }

  const nextText = `${lines.join("\n")}\n`;
  return {
    text: nextText,
    changed: updatedFields.length > 0 && nextText !== existingText,
    updatedFields,
  };
}

const formatSpeed = (speed: number | string): string =>
  typeof speed === "number" ? String(speed) : quoteYaml(speed);

export function upsertHaltdProjectYaml(
  existingText: string | undefined,
  patch: HaltdProjectPatch,
): { text: string; changed: boolean; updatedFields: string[] } {
  const targetEntries: SectionEntry[] = [];
  if (patch.device) targetEntries.push(["device", quoteYaml(patch.device)]);
  const fam = patch.family ?? (patch.device ? familyForDeviceName(patch.device) : undefined);
  if (fam) targetEntries.push(["family", fam]);
  if (patch.elf) targetEntries.push(["elf", quoteYaml(patch.elf)]);
  if (patch.interface) targetEntries.push(["interface", patch.interface]);
  if (patch.speed !== undefined) targetEntries.push(["speed", formatSpeed(patch.speed)]);
  if (patch.flash) targetEntries.push(["flash", patch.flash]);
  if (patch.runToMain !== undefined) targetEntries.push(["runToMain", String(patch.runToMain)]);
  if (patch.stopOnEntry !== undefined)
    targetEntries.push(["stopOnEntry", String(patch.stopOnEntry)]);

  const buildEntries: SectionEntry[] = patch.buildCommand
    ? [["command", quoteYaml(patch.buildCommand)]]
    : [];
  const rttEntries: SectionEntry[] = [];
  if (patch.rttAutoDecode !== undefined)
    rttEntries.push(["autoDecode", String(patch.rttAutoDecode)]);
  if (patch.rttAutoTimeline !== undefined)
    rttEntries.push(["autoTimeline", String(patch.rttAutoTimeline)]);

  const fresh = !existingText?.trim();
  const sections = [
    { name: "target", entries: targetEntries },
    { name: "build", entries: buildEntries, emitBlankBeforeFresh: true },
    ...(fresh ? [] : [{ name: "rtt", entries: rttEntries }]),
  ];

  return patchYamlDocument(existingText, {
    header: [
      "# Haltd official project configuration (team-shared)",
      "# Personal J-Link serial/dll overrides belong in .haltd/local.yaml (gitignored).",
    ],
    sections,
    freshTail: [
      "",
      "debug:",
      "  maskInterruptsOnStep: true",
      "  vectorCatch: true",
      "  flashBreakpoints: auto",
      "  freezeOnHalt: []",
      "",
      "sampling:",
      "  hss:",
      "    periodUs: 1000",
      "  watchRateHz: 5",
      "",
      "rtt:",
      `  autoDecode: ${patch.rttAutoDecode ?? true}`,
      `  autoTimeline: ${patch.rttAutoTimeline ?? true}`,
      "",
      "recording:",
      "  autoRolling: true",
      "  retentionSecs: 300",
      "  maxSizeMb: 512",
    ],
    topSvd: patch.svd,
    overwrite: patch.overwriteExisting ?? true,
    fieldPrefix: "",
  });
}

// The lightweight YAML editor handles flat block mappings and one-line flow
// mappings. Refuse complex probe sections instead of silently dropping fields.
function checkProbeSection(text: string): void {
  let seen = false;
  let inProbe = false;
  const fail = () => {
    throw new Error("Cannot safely edit the probe section in .haltd/local.yaml");
  };
  for (const line of text.split(/\r?\n/)) {
    const clean = stripYamlComment(line).trimEnd();
    if (!clean) continue;
    if (/^\s/.test(clean)) {
      if (inProbe && !/^\s+[a-zA-Z0-9_]+:\s*[^\s|>]/.test(clean)) fail();
      continue;
    }
    inProbe = false;
    if (/^(?:---|\.\.\.|\{|["']probe["']\s*:)/.test(clean)) fail();
    if (!/^probe\s*:/.test(clean)) continue;
    if (seen || !clean.startsWith("probe:")) fail();
    seen = true;
    const rest = clean.slice(6).trim();
    inProbe = !rest;
    if (rest && !(rest.startsWith("{") && rest.endsWith("}"))) fail();
  }
}

export function upsertHaltdLocalYaml(
  existingText: string | undefined,
  patch: HaltdLocalPatch,
): { text: string; changed: boolean; updatedFields: string[] } {
  if (patch.probeKind && existingText) checkProbeSection(existingText);
  const probeEntries: SectionEntry[] = [];
  if (patch.probeKind) probeEntries.push(["kind", patch.probeKind]);
  const selector = patch.probeSelector ?? patch.serial;
  if (selector !== undefined) {
    // The server treats probe.serial and probe.selector as the same YAML field.
    const aliases = scanYamlScalars(existingText ?? "").filter(
      (s) => s.section === "probe" && (s.key === "serial" || s.key === "selector"),
    );
    if (aliases.length > 1) throw new Error("Duplicate probe selector in .haltd/local.yaml");
    probeEntries.push([aliases[0]?.key ?? "selector", quoteYaml(selector)]);
  }
  if (patch.dll !== undefined) probeEntries.push(["dll", quoteYaml(patch.dll)]);

  const targetEntries: SectionEntry[] = [];
  if (patch.speed !== undefined) targetEntries.push(["speed", formatSpeed(patch.speed)]);

  const sections: Array<{ name: string; entries: SectionEntry[]; emitBlankBeforeFresh?: boolean }> =
    [];
  if (probeEntries.length > 0) sections.push({ name: "probe", entries: probeEntries });
  if (targetEntries.length > 0) {
    sections.push({
      name: "target",
      entries: targetEntries,
      emitBlankBeforeFresh: probeEntries.length > 0,
    });
  }
  if (sections.length === 0 && !patch.svd) {
    return { text: existingText ?? "", changed: false, updatedFields: [] };
  }

  return patchYamlDocument(existingText, {
    header: ["# Machine-local Haltd overrides (automatically gitignored)"],
    sections,
    topSvd: patch.svd,
    overwrite: patch.overwriteExisting ?? true,
    fieldPrefix: "local.",
  });
}

function cleanSyncString(val: unknown): string | undefined {
  if (typeof val !== "string") return undefined;
  const trimmed = val.trim();
  if (!trimmed || trimmed.replace(/\$\{workspaceFolder\}/g, "").includes("${")) return undefined;
  return trimmed;
}

export function resolveTaskBuildCommand(
  tasksJsonText: string | undefined,
  taskLabel: string | undefined,
): string | undefined {
  if (!tasksJsonText || !taskLabel) return undefined;
  try {
    const parsed = JSON.parse(stripJsonComments(tasksJsonText)) as {
      tasks?: Array<{ label?: unknown; command?: unknown; args?: unknown }>;
    };
    const found = parsed.tasks?.find((t) => t?.label === taskLabel);
    if (!found || typeof found.command !== "string" || !found.command.trim()) return undefined;
    const args = Array.isArray(found.args)
      ? found.args.filter((a): a is string => typeof a === "string")
      : [];
    const cmd =
      args.length > 0 ? `${found.command.trim()} ${args.join(" ")}` : found.command.trim();
    return cmd.includes("${") ? undefined : cmd;
  } catch {
    return undefined;
  }
}

/**
 * Compatibility bridge for VS Code users upgrading from 0.8.x:
 * non-destructively copy missing fields from `.vscode/launch.json` + `.vscode/tasks.json`
 * into `.haltd/project.yaml` and `.haltd/local.yaml`, and ensure `.haltd/.gitignore`.
 */
export function syncLegacyVscodeToHaltd(workspaceRoot: string): LegacySyncResult {
  const launchPath = path.join(workspaceRoot, ".vscode", "launch.json");
  if (!fs.existsSync(launchPath)) return NOOP_SYNC();

  let configs: Array<Record<string, unknown>> = [];
  try {
    const parsed = JSON.parse(stripJsonComments(fs.readFileSync(launchPath, "utf8"))) as {
      configurations?: Array<Record<string, unknown>>;
    };
    if (Array.isArray(parsed.configurations)) {
      configs = parsed.configurations.filter(
        (c) => c && typeof c === "object" && c.type === "haltd",
      );
    }
  } catch {
    return NOOP_SYNC();
  }

  const chosen = configs.find((c) => c.request === "launch") ?? configs[0];
  if (!chosen) return NOOP_SYNC();

  const tasksPath = path.join(workspaceRoot, ".vscode", "tasks.json");
  const tasksText = fs.existsSync(tasksPath) ? fs.readFileSync(tasksPath, "utf8") : undefined;
  const rttObj =
    chosen.rtt && typeof chosen.rtt === "object"
      ? (chosen.rtt as Record<string, unknown>)
      : undefined;

  const projectPatch: HaltdProjectPatch = {
    device: cleanSyncString(chosen.device),
    elf: cleanSyncString(chosen.elf)
      ? toWorkspaceRelativePath(workspaceRoot, cleanSyncString(chosen.elf)!)
      : undefined,
    interface: cleanSyncString(chosen.interface),
    speed:
      typeof chosen.speed === "number" && chosen.speed > 0
        ? chosen.speed
        : cleanSyncString(chosen.speed),
    flash: cleanSyncString(chosen.flash),
    runToMain: typeof chosen.runToMain === "boolean" ? chosen.runToMain : undefined,
    stopOnEntry: typeof chosen.stopOnEntry === "boolean" ? chosen.stopOnEntry : undefined,
    svd: cleanSyncString(chosen.svd)
      ? toWorkspaceRelativePath(workspaceRoot, cleanSyncString(chosen.svd)!)
      : undefined,
    buildCommand: resolveTaskBuildCommand(tasksText, cleanSyncString(chosen.preLaunchTask)),
    rttAutoDecode: rttObj && typeof rttObj.autoDecode === "boolean" ? rttObj.autoDecode : undefined,
    rttAutoTimeline:
      rttObj && typeof rttObj.autoTimeline === "boolean" ? rttObj.autoTimeline : undefined,
    overwriteExisting: false,
  };

  const serial =
    typeof chosen.serial === "number" && Number.isSafeInteger(chosen.serial) && chosen.serial > 0
      ? String(chosen.serial)
      : cleanSyncString(chosen.serial);
  const dll = cleanSyncString(chosen.dll);

  const hasShared = Object.entries(projectPatch).some(
    ([k, v]) => k !== "overwriteExisting" && v !== undefined,
  );
  const hasLocal = serial !== undefined || dll !== undefined;
  if (!hasShared && !hasLocal) return NOOP_SYNC();

  const haltdDir = path.join(workspaceRoot, ".haltd");
  const projectPath = path.join(haltdDir, "project.yaml");
  const localPath = path.join(haltdDir, "local.yaml");

  const projectExisted = fs.existsSync(projectPath);
  const projectRes = hasShared
    ? upsertHaltdProjectYaml(
        projectExisted ? fs.readFileSync(projectPath, "utf8") : undefined,
        projectPatch,
      )
    : { text: "", changed: false, updatedFields: [] };

  const localExisted = fs.existsSync(localPath);
  const localRes = hasLocal
    ? upsertHaltdLocalYaml(localExisted ? fs.readFileSync(localPath, "utf8") : undefined, {
        serial,
        dll,
        overwriteExisting: false,
      })
    : { text: "", changed: false, updatedFields: [] };

  if (!projectRes.changed && !localRes.changed) return NOOP_SYNC();

  ensureHaltdGitignore(workspaceRoot);
  if (projectRes.changed) fs.writeFileSync(projectPath, projectRes.text, "utf8");
  if (localRes.changed) fs.writeFileSync(localPath, localRes.text, "utf8");

  return {
    synced: true,
    createdProjectYaml: !projectExisted && projectRes.changed,
    updatedProjectYaml: projectExisted && projectRes.changed,
    createdLocalYaml: !localExisted && localRes.changed,
    updatedLocalYaml: localExisted && localRes.changed,
    addedFields: [...projectRes.updatedFields, ...localRes.updatedFields],
  };
}
