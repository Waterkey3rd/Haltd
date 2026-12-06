import * as fs from "fs";
import * as path from "path";
import { stripJsonComments } from "./projectSetupCore";

export interface EffectiveHaltdConfig {
  device?: string;
  family?: string;
  elf?: string;
  interface?: string;
  speed?: number | string;
  serial?: number;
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
  serial?: number;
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

const REQUIRED_GITIGNORE_ENTRIES: Array<{ canonical: string; aliases: string[] }> = [
  { canonical: "recordings/", aliases: ["recordings/", "recordings", "/recordings/"] },
  { canonical: "runs/", aliases: ["runs/", "runs", "/runs/"] },
  { canonical: "state.json", aliases: ["state.json", "/state.json"] },
  { canonical: "local.yaml", aliases: ["local.yaml", "/local.yaml"] },
];

export function familyForDeviceName(device: string): string | undefined {
  const upper = device.trim().toUpperCase();
  if (upper.startsWith("STM32H74") || upper.startsWith("STM32H75")) {
    return "stm32h74";
  }
  if (upper.startsWith("STM32H7")) {
    return "stm32h7";
  }
  if (upper.startsWith("STM32G4")) {
    return "stm32g4";
  }
  if (upper.startsWith("STM32F1")) {
    return "stm32f1";
  }
  return undefined;
}

function stripYamlComment(line: string): string {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
    } else if (ch === '"' && !inSingle) {
      if (i === 0 || line[i - 1] !== "\\") {
        inDouble = !inDouble;
      }
    } else if (ch === "#" && !inSingle && !inDouble) {
      if (i === 0 || /\s/.test(line[i - 1])) {
        return line.slice(0, i);
      }
    }
  }
  return line;
}

function unquoteYamlScalar(raw: string): string {
  const trimmed = raw.trim();
  if (
    trimmed.length >= 2 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"')) ||
      (trimmed.startsWith("'") && trimmed.endsWith("'")))
  ) {
    return trimmed
      .slice(1, -1)
      .replace(/\\"/g, '"')
      .replace(/\\\\/g, "\\");
  }
  return trimmed;
}

function parseBoolScalar(raw: string): boolean | undefined {
  const clean = unquoteYamlScalar(raw).toLowerCase();
  if (clean === "true") return true;
  if (clean === "false") return false;
  return undefined;
}

function parsePositiveIntScalar(raw: string): number | undefined {
  const clean = unquoteYamlScalar(raw);
  if (!/^\d+$/.test(clean)) return undefined;
  const n = Number(clean);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
}

function formatYamlString(value: string): string {
  const escaped = value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  return `"${escaped}"`;
}

function splitTopFlowEntries(flowInner: string): Array<[string, string]> {
  const items: string[] = [];
  let current = "";
  let inSingle = false;
  let inDouble = false;
  let depth = 0;
  for (let i = 0; i < flowInner.length; i++) {
    const ch = flowInner[i];
    if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
      current += ch;
    } else if (ch === '"' && !inSingle) {
      if (i === 0 || flowInner[i - 1] !== "\\") {
        inDouble = !inDouble;
      }
      current += ch;
    } else if (!inSingle && !inDouble && (ch === "[" || ch === "{")) {
      depth++;
      current += ch;
    } else if (!inSingle && !inDouble && (ch === "]" || ch === "}")) {
      depth = Math.max(0, depth - 1);
      current += ch;
    } else if (!inSingle && !inDouble && depth === 0 && ch === ",") {
      if (current.trim()) {
        items.push(current.trim());
      }
      current = "";
    } else {
      current += ch;
    }
  }
  if (current.trim()) {
    items.push(current.trim());
  }

  const out: Array<[string, string]> = [];
  for (const item of items) {
    const colon = item.indexOf(":");
    if (colon <= 0) continue;
    out.push([item.slice(0, colon).trim(), item.slice(colon + 1).trim()]);
  }
  return out;
}

function assignSectionField(
  out: EffectiveHaltdConfig,
  section: string,
  key: string,
  rawVal: string,
): void {
  const val = unquoteYamlScalar(rawVal);
  if (!val || val === "null" || val === "~") {
    return;
  }
  if (section === "target") {
    if (key === "device") out.device = val;
    else if (key === "family") out.family = val;
    else if (key === "elf") out.elf = val;
    else if (key === "interface") out.interface = val;
    else if (key === "speed") {
      const n = parsePositiveIntScalar(rawVal);
      out.speed = n ?? val;
    } else if (key === "serial") {
      const n = parsePositiveIntScalar(rawVal);
      if (n !== undefined) out.serial = n;
    } else if (key === "dll") out.dll = val;
    else if (key === "flash") out.flash = val;
    else if (key === "runToMain") {
      const b = parseBoolScalar(rawVal);
      if (b !== undefined) out.runToMain = b;
    } else if (key === "stopOnEntry") {
      const b = parseBoolScalar(rawVal);
      if (b !== undefined) out.stopOnEntry = b;
    }
  } else if (section === "build") {
    if (key === "command") out.buildCommand = val;
  } else if (section === "") {
    if (key === "svd") out.svd = val;
  }
}

/** Parse the subsets of `.haltd/project.yaml` or `.haltd/local.yaml` used across clients. */
export function parseHaltdProjectYaml(text: string): EffectiveHaltdConfig {
  const out: EffectiveHaltdConfig = {};
  const lines = text.split(/\r?\n/);
  const stack: Array<{ indent: number; key: string }> = [];

  for (const rawLine of lines) {
    const cleaned = stripYamlComment(rawLine).replace(/\s+$/, "");
    if (!cleaned.trim()) {
      continue;
    }
    const indent = cleaned.match(/^(\s*)/)?.[1].length ?? 0;
    const trimmed = cleaned.trim();
    if (trimmed.startsWith("-")) {
      continue;
    }

    while (stack.length > 0 && stack[stack.length - 1].indent >= indent) {
      stack.pop();
    }

    const kv = trimmed.match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (!kv) {
      continue;
    }
    const key = kv[1];
    const rest = kv[2].trim();

    if (rest === "") {
      stack.push({ indent, key });
      continue;
    }

    if (rest.startsWith("{") && rest.endsWith("}")) {
      const section = stack.length === 0 ? key : stack.map((s) => s.key).join(".");
      for (const [subKey, subVal] of splitTopFlowEntries(rest.slice(1, -1))) {
        assignSectionField(out, section, subKey, subVal);
      }
      continue;
    }

    const section = stack.map((s) => s.key).join(".");
    assignSectionField(out, section, key, rest);
  }

  return out;
}

export function resolveWorkspacePath(workspaceRoot: string, rawPath: string): string {
  const trimmed = rawPath.trim();
  const expanded = trimmed.replace(/\$\{workspaceFolder\}/g, workspaceRoot);
  return path.isAbsolute(expanded)
    ? path.normalize(expanded)
    : path.resolve(workspaceRoot, expanded);
}

export function toWorkspaceRelativePath(workspaceRoot: string, rawPath: string): string {
  const abs = resolveWorkspacePath(workspaceRoot, rawPath);
  const rel = path.relative(path.resolve(workspaceRoot), abs);
  if (rel && !rel.startsWith("..") && !path.isAbsolute(rel)) {
    return rel.replace(/\\/g, "/");
  }
  return rawPath.trim();
}

/**
 * Load effective Haltd configuration for a workspace by reading `.haltd/project.yaml`
 * and overlaying non-empty fields from `.haltd/local.yaml`.
 */
export function loadWorkspaceHaltdConfig(workspaceRoot: string): EffectiveHaltdConfig {
  const haltdDir = path.join(workspaceRoot, ".haltd");
  const projectPath = path.join(haltdDir, "project.yaml");
  const localPath = path.join(haltdDir, "local.yaml");

  const merged: EffectiveHaltdConfig = {};
  if (fs.existsSync(projectPath)) {
    try {
      Object.assign(merged, parseHaltdProjectYaml(fs.readFileSync(projectPath, "utf8")));
      merged.projectYamlPath = projectPath;
    } catch {
      // Ignore unreadable project.yaml
    }
  }
  if (fs.existsSync(localPath)) {
    try {
      const local = parseHaltdProjectYaml(fs.readFileSync(localPath, "utf8"));
      for (const [key, val] of Object.entries(local) as Array<[keyof EffectiveHaltdConfig, unknown]>) {
        if (val !== undefined) {
          (merged as Record<string, unknown>)[key] = val;
        }
      }
      merged.localYamlPath = localPath;
    } catch {
      // Ignore unreadable local.yaml
    }
  }
  if (merged.elf) {
    merged.elf = resolveWorkspacePath(workspaceRoot, merged.elf);
  }
  if (merged.svd) {
    merged.svd = resolveWorkspacePath(workspaceRoot, merged.svd);
  }
  return merged;
}

export function ensureHaltdGitignore(workspaceRoot: string): void {
  const haltdDir = path.join(workspaceRoot, ".haltd");
  fs.mkdirSync(haltdDir, { recursive: true });
  const gitignorePath = path.join(haltdDir, ".gitignore");
  const existing = fs.existsSync(gitignorePath) ? fs.readFileSync(gitignorePath, "utf8") : "";
  const lines = existing.split(/\r?\n/).map((line) => line.trim());
  const missing: string[] = [];
  for (const item of REQUIRED_GITIGNORE_ENTRIES) {
    if (!lines.some((line) => item.aliases.includes(line))) {
      missing.push(item.canonical);
    }
  }
  if (missing.length === 0) {
    return;
  }
  let updated = existing;
  if (updated.length > 0 && !updated.endsWith("\n")) {
    updated += "\n";
  }
  for (const entry of missing) {
    updated += `${entry}\n`;
  }
  fs.writeFileSync(gitignorePath, updated, "utf8");
}

interface SectionEntry {
  key: string;
  formattedValue: string;
}

function upsertYamlBlock(
  lines: string[],
  sectionName: string,
  entries: SectionEntry[],
  overwriteExisting: boolean,
): { lines: string[]; modified: string[] } {
  if (entries.length === 0) {
    return { lines, modified: [] };
  }

  let sectionIdx = -1;
  let sectionEndIdx = -1;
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
      if (matchIndent) {
        childIndent = matchIndent;
      }
    }
  }

  if (sectionIdx >= 0 && sectionEndIdx < 0) {
    sectionEndIdx = lines.length;
  }

  const modified: string[] = [];

  if (sectionIdx < 0) {
    // Insert after leading `#` comment header lines.
    let insertAt = 0;
    while (insertAt < lines.length && (lines[insertAt].trim() === "" || lines[insertAt].trim().startsWith("#"))) {
      insertAt++;
    }
    const block = [`${sectionName}:`, ...entries.map((e) => `${childIndent}${e.key}: ${e.formattedValue}`)];
    if (insertAt < lines.length && lines[insertAt].trim() !== "") {
      block.push("");
    }
    const next = [...lines.slice(0, insertAt), ...block, ...lines.slice(insertAt)];
    return { lines: next, modified: entries.map((e) => `${sectionName}.${e.key}`) };
  }

  if (isFlowLine) {
    const line = lines[sectionIdx];
    const clean = stripYamlComment(line);
    const open = clean.indexOf("{");
    const close = clean.lastIndexOf("}");
    const existingPairs = splitTopFlowEntries(clean.slice(open + 1, close));
    const pairMap = new Map<string, string>(existingPairs);
    for (const entry of entries) {
      const hasKey = pairMap.has(entry.key);
      if (!hasKey || overwriteExisting) {
        pairMap.set(entry.key, entry.formattedValue);
        modified.push(`${sectionName}.${entry.key}`);
      }
    }
    if (modified.length === 0) {
      return { lines, modified: [] };
    }
    const commentSuffix = line.slice(clean.length);
    const serialized = Array.from(pairMap.entries())
      .map(([k, v]) => `${k}: ${v}`)
      .join(", ");
    const next = [...lines];
    next[sectionIdx] = `${sectionName}: { ${serialized} }${commentSuffix}`;
    return { lines: next, modified };
  }

  const next = [...lines];
  // Collect line indices of direct child keys inside `[sectionIdx + 1 .. sectionEndIdx)`.
  const childLines = new Map<string, number>();
  let lastNonEmpty = sectionIdx;
  for (let i = sectionIdx + 1; i < sectionEndIdx; i++) {
    const clean = stripYamlComment(next[i]);
    if (!clean.trim()) continue;
    lastNonEmpty = i;
    const kv = clean.trim().match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (kv) {
      childLines.set(kv[1], i);
    }
  }

  const toAppend: SectionEntry[] = [];
  for (const entry of entries) {
    const lineIdx = childLines.get(entry.key);
    if (lineIdx !== undefined) {
      const clean = stripYamlComment(next[lineIdx]);
      const comment = next[lineIdx].slice(clean.length);
      const currentVal = clean.replace(/^\s*[A-Za-z0-9_]+\s*:\s*/, "").trim();
      const emptyExisting = !currentVal || currentVal === "null" || currentVal === "~";
      if (overwriteExisting || emptyExisting) {
        const lineIndent = next[lineIdx].match(/^(\s*)/)?.[1] ?? childIndent;
        const replacement = `${lineIndent}${entry.key}: ${entry.formattedValue}${comment ? ` ${comment.trimStart()}` : ""}`;
        if (next[lineIdx] !== replacement) {
          next[lineIdx] = replacement;
          modified.push(`${sectionName}.${entry.key}`);
        }
      }
    } else {
      toAppend.push(entry);
    }
  }

  if (toAppend.length > 0) {
    const newLines = toAppend.map((e) => `${childIndent}${e.key}: ${e.formattedValue}`);
    for (const e of toAppend) {
      modified.push(`${sectionName}.${e.key}`);
    }
    next.splice(lastNonEmpty + 1, 0, ...newLines);
  }

  return { lines: next, modified };
}

function upsertTopScalar(
  lines: string[],
  key: string,
  formattedValue: string,
  overwriteExisting: boolean,
): { lines: string[]; modified: boolean } {
  for (let i = 0; i < lines.length; i++) {
    const clean = stripYamlComment(lines[i]);
    if (!clean.trim()) continue;
    const indent = clean.match(/^(\s*)/)?.[1].length ?? 0;
    if (indent !== 0) continue;
    const kv = clean.trim().match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (!kv || kv[1] !== key) continue;
    const current = kv[2].trim();
    const isEmpty = !current || current === "null" || current === "~";
    if (!overwriteExisting && !isEmpty) {
      return { lines, modified: false };
    }
    const comment = lines[i].slice(clean.length);
    const updated = `${key}: ${formattedValue}${comment ? ` ${comment.trimStart()}` : ""}`;
    if (updated === lines[i]) {
      return { lines, modified: false };
    }
    const next = [...lines];
    next[i] = updated;
    return { lines: next, modified: true };
  }
  const next = [...lines];
  if (next.length > 0 && next[next.length - 1].trim() !== "") {
    next.push("");
  }
  next.push(`${key}: ${formattedValue}`);
  return { lines: next, modified: true };
}

export function upsertHaltdProjectYaml(
  existingText: string | undefined,
  patch: HaltdProjectPatch,
): { text: string; changed: boolean; updatedFields: string[] } {
  const overwrite = patch.overwriteExisting ?? true;
  const targetEntries: SectionEntry[] = [];
  if (patch.device) {
    targetEntries.push({ key: "device", formattedValue: formatYamlString(patch.device) });
  }
  const fam = patch.family ?? (patch.device ? familyForDeviceName(patch.device) : undefined);
  if (fam) {
    targetEntries.push({ key: "family", formattedValue: fam });
  }
  if (patch.elf) {
    targetEntries.push({ key: "elf", formattedValue: formatYamlString(patch.elf) });
  }
  if (patch.interface) {
    targetEntries.push({ key: "interface", formattedValue: patch.interface });
  }
  if (patch.speed !== undefined) {
    const formatted =
      typeof patch.speed === "number" ? String(patch.speed) : formatYamlString(patch.speed);
    targetEntries.push({ key: "speed", formattedValue: formatted });
  }
  if (patch.flash) {
    targetEntries.push({ key: "flash", formattedValue: patch.flash });
  }
  if (patch.runToMain !== undefined) {
    targetEntries.push({ key: "runToMain", formattedValue: String(patch.runToMain) });
  }
  if (patch.stopOnEntry !== undefined) {
    targetEntries.push({ key: "stopOnEntry", formattedValue: String(patch.stopOnEntry) });
  }

  const buildEntries: SectionEntry[] = [];
  if (patch.buildCommand) {
    buildEntries.push({ key: "command", formattedValue: formatYamlString(patch.buildCommand) });
  }

  const rttEntries: SectionEntry[] = [];
  if (patch.rttAutoDecode !== undefined) {
    rttEntries.push({ key: "autoDecode", formattedValue: String(patch.rttAutoDecode) });
  }
  if (patch.rttAutoTimeline !== undefined) {
    rttEntries.push({ key: "autoTimeline", formattedValue: String(patch.rttAutoTimeline) });
  }

  if (!existingText || !existingText.trim()) {
    const out: string[] = [
      "# Haltd official project configuration (team-shared)",
      "# Personal J-Link serial/dll overrides belong in .haltd/local.yaml (gitignored).",
      "target:",
    ];
    for (const entry of targetEntries) {
      out.push(`  ${entry.key}: ${entry.formattedValue}`);
    }
    if (buildEntries.length > 0) {
      out.push("", "build:");
      for (const entry of buildEntries) {
        out.push(`  ${entry.key}: ${entry.formattedValue}`);
      }
    }
    out.push(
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
    );
    if (patch.svd) {
      out.push("", `svd: ${formatYamlString(patch.svd)}`);
    }
    const updatedFields = [
      ...targetEntries.map((e) => `target.${e.key}`),
      ...buildEntries.map((e) => `build.${e.key}`),
      ...(patch.svd ? ["svd"] : []),
    ];
    return { text: `${out.join("\n")}\n`, changed: true, updatedFields };
  }

  let lines = existingText.split(/\r?\n/);
  while (lines.length > 0 && lines[lines.length - 1] === "") {
    lines.pop();
  }
  const updatedFields: string[] = [];

  const tRes = upsertYamlBlock(lines, "target", targetEntries, overwrite);
  lines = tRes.lines;
  updatedFields.push(...tRes.modified);

  const bRes = upsertYamlBlock(lines, "build", buildEntries, overwrite);
  lines = bRes.lines;
  updatedFields.push(...bRes.modified);

  const rRes = upsertYamlBlock(lines, "rtt", rttEntries, overwrite);
  lines = rRes.lines;
  updatedFields.push(...rRes.modified);

  if (patch.svd) {
    const svdRes = upsertTopScalar(lines, "svd", formatYamlString(patch.svd), overwrite);
    lines = svdRes.lines;
    if (svdRes.modified) {
      updatedFields.push("svd");
    }
  }

  const nextText = `${lines.join("\n")}\n`;
  return {
    text: nextText,
    changed: updatedFields.length > 0 && nextText !== existingText,
    updatedFields,
  };
}

export function upsertHaltdLocalYaml(
  existingText: string | undefined,
  patch: HaltdLocalPatch,
): { text: string; changed: boolean; updatedFields: string[] } {
  const overwrite = patch.overwriteExisting ?? true;
  const targetEntries: SectionEntry[] = [];
  if (patch.serial !== undefined) {
    targetEntries.push({ key: "serial", formattedValue: String(patch.serial) });
  }
  if (patch.dll) {
    targetEntries.push({ key: "dll", formattedValue: formatYamlString(patch.dll) });
  }
  if (patch.speed !== undefined) {
    const formatted =
      typeof patch.speed === "number" ? String(patch.speed) : formatYamlString(patch.speed);
    targetEntries.push({ key: "speed", formattedValue: formatted });
  }
  if (targetEntries.length === 0 && !patch.svd) {
    return { text: existingText ?? "", changed: false, updatedFields: [] };
  }

  if (!existingText || !existingText.trim()) {
    const out = [
      "# Machine-local Haltd overrides (automatically gitignored)",
      "target:",
      ...targetEntries.map((e) => `  ${e.key}: ${e.formattedValue}`),
    ];
    if (patch.svd) {
      out.push(`svd: ${formatYamlString(patch.svd)}`);
    }
    return {
      text: `${out.join("\n")}\n`,
      changed: true,
      updatedFields: [
        ...targetEntries.map((e) => `local.target.${e.key}`),
        ...(patch.svd ? ["local.svd"] : []),
      ],
    };
  }

  let lines = existingText.split(/\r?\n/);
  while (lines.length > 0 && lines[lines.length - 1] === "") {
    lines.pop();
  }
  const updatedFields: string[] = [];
  const tRes = upsertYamlBlock(lines, "target", targetEntries, overwrite);
  lines = tRes.lines;
  updatedFields.push(...tRes.modified.map((f) => `local.${f}`));
  if (patch.svd) {
    const svdRes = upsertTopScalar(lines, "svd", formatYamlString(patch.svd), overwrite);
    lines = svdRes.lines;
    if (svdRes.modified) {
      updatedFields.push("local.svd");
    }
  }
  const nextText = `${lines.join("\n")}\n`;
  return {
    text: nextText,
    changed: updatedFields.length > 0 && nextText !== existingText,
    updatedFields,
  };
}

function cleanSyncString(val: unknown): string | undefined {
  if (typeof val !== "string") return undefined;
  const trimmed = val.trim();
  if (!trimmed) return undefined;
  // Keep ${workspaceFolder}, skip interactive/env placeholders like ${input:x} or ${env:X}.
  const withoutWs = trimmed.replace(/\$\{workspaceFolder\}/g, "");
  if (withoutWs.includes("${")) {
    return undefined;
  }
  return trimmed;
}

function resolveTaskBuildCommand(
  tasksJsonText: string | undefined,
  taskLabel: string | undefined,
): string | undefined {
  if (!tasksJsonText || !taskLabel) return undefined;
  try {
    const parsed = JSON.parse(stripJsonComments(tasksJsonText)) as {
      tasks?: Array<{ label?: unknown; command?: unknown; args?: unknown }>;
    };
    const found = parsed.tasks?.find((t) => t?.label === taskLabel);
    if (!found || typeof found.command !== "string" || !found.command.trim()) {
      return undefined;
    }
    const args = Array.isArray(found.args)
      ? found.args.filter((a): a is string => typeof a === "string")
      : [];
    const cmd = args.length > 0 ? `${found.command.trim()} ${args.join(" ")}` : found.command.trim();
    return cmd.includes("${") ? undefined : cmd;
  } catch {
    return undefined;
  }
}

/**
 * Compatibility bridge for VS Code users upgrading from 0.8.x:
 * read `.vscode/launch.json` + `.vscode/tasks.json` and non-destructively copy any
 * missing fields into `.haltd/project.yaml` (team-shared) and `.haltd/local.yaml` (serial/dll),
 * ensuring `.haltd/.gitignore` is in place.
 */
export function syncLegacyVscodeToHaltd(workspaceRoot: string): LegacySyncResult {
  const launchPath = path.join(workspaceRoot, ".vscode", "launch.json");
  if (!fs.existsSync(launchPath)) {
    return {
      synced: false,
      createdProjectYaml: false,
      updatedProjectYaml: false,
      createdLocalYaml: false,
      updatedLocalYaml: false,
      addedFields: [],
    };
  }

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
    return {
      synced: false,
      createdProjectYaml: false,
      updatedProjectYaml: false,
      createdLocalYaml: false,
      updatedLocalYaml: false,
      addedFields: [],
    };
  }

  const chosen = configs.find((c) => c.request === "launch") ?? configs[0];
  if (!chosen) {
    return {
      synced: false,
      createdProjectYaml: false,
      updatedProjectYaml: false,
      createdLocalYaml: false,
      updatedLocalYaml: false,
      addedFields: [],
    };
  }

  const device = cleanSyncString(chosen.device);
  const rawElf = cleanSyncString(chosen.elf);
  const elf = rawElf ? toWorkspaceRelativePath(workspaceRoot, rawElf) : undefined;
  const iface = cleanSyncString(chosen.interface);
  const speed =
    typeof chosen.speed === "number" && chosen.speed > 0
      ? chosen.speed
      : cleanSyncString(chosen.speed);
  const flash = cleanSyncString(chosen.flash);
  const runToMain = typeof chosen.runToMain === "boolean" ? chosen.runToMain : undefined;
  const stopOnEntry = typeof chosen.stopOnEntry === "boolean" ? chosen.stopOnEntry : undefined;
  const rawSvd = cleanSyncString(chosen.svd);
  const svd = rawSvd ? toWorkspaceRelativePath(workspaceRoot, rawSvd) : undefined;
  const rttObj =
    chosen.rtt && typeof chosen.rtt === "object"
      ? (chosen.rtt as Record<string, unknown>)
      : undefined;
  const rttAutoDecode =
    rttObj && typeof rttObj.autoDecode === "boolean" ? rttObj.autoDecode : undefined;
  const rttAutoTimeline =
    rttObj && typeof rttObj.autoTimeline === "boolean" ? rttObj.autoTimeline : undefined;

  const tasksPath = path.join(workspaceRoot, ".vscode", "tasks.json");
  const tasksText = fs.existsSync(tasksPath) ? fs.readFileSync(tasksPath, "utf8") : undefined;
  const preLaunchTask = cleanSyncString(chosen.preLaunchTask);
  const buildCommand = resolveTaskBuildCommand(tasksText, preLaunchTask);

  const serial =
    typeof chosen.serial === "number" && Number.isSafeInteger(chosen.serial) && chosen.serial > 0
      ? chosen.serial
      : typeof chosen.serial === "string" && /^\d+$/.test(chosen.serial.trim())
        ? Number(chosen.serial.trim())
        : undefined;
  const dll = cleanSyncString(chosen.dll);

  const hasSharedFields = Boolean(
    device ||
      elf ||
      iface ||
      speed !== undefined ||
      flash ||
      runToMain !== undefined ||
      stopOnEntry !== undefined ||
      svd ||
      buildCommand ||
      rttAutoDecode !== undefined ||
      rttAutoTimeline !== undefined,
  );
  const hasLocalFields = serial !== undefined || dll !== undefined;
  if (!hasSharedFields && !hasLocalFields) {
    return {
      synced: false,
      createdProjectYaml: false,
      updatedProjectYaml: false,
      createdLocalYaml: false,
      updatedLocalYaml: false,
      addedFields: [],
    };
  }

  const haltdDir = path.join(workspaceRoot, ".haltd");
  const projectPath = path.join(haltdDir, "project.yaml");
  const localPath = path.join(haltdDir, "local.yaml");

  const projectExisted = fs.existsSync(projectPath);
  const existingProjectText = projectExisted ? fs.readFileSync(projectPath, "utf8") : undefined;
  const projectRes = hasSharedFields
    ? upsertHaltdProjectYaml(existingProjectText, {
        device,
        elf,
        interface: iface,
        speed,
        flash,
        runToMain,
        stopOnEntry,
        buildCommand,
        svd,
        rttAutoDecode,
        rttAutoTimeline,
        overwriteExisting: false,
      })
    : { text: existingProjectText ?? "", changed: false, updatedFields: [] };

  const localExisted = fs.existsSync(localPath);
  const existingLocalText = localExisted ? fs.readFileSync(localPath, "utf8") : undefined;
  const localRes = hasLocalFields
    ? upsertHaltdLocalYaml(existingLocalText, {
        serial,
        dll,
        overwriteExisting: false,
      })
    : { text: existingLocalText ?? "", changed: false, updatedFields: [] };

  if (!projectRes.changed && !localRes.changed) {
    return {
      synced: false,
      createdProjectYaml: false,
      updatedProjectYaml: false,
      createdLocalYaml: false,
      updatedLocalYaml: false,
      addedFields: [],
    };
  }

  ensureHaltdGitignore(workspaceRoot);
  if (projectRes.changed) {
    fs.writeFileSync(projectPath, projectRes.text, "utf8");
  }
  if (localRes.changed) {
    fs.writeFileSync(localPath, localRes.text, "utf8");
  }

  return {
    synced: true,
    createdProjectYaml: !projectExisted && projectRes.changed,
    updatedProjectYaml: projectExisted && projectRes.changed,
    createdLocalYaml: !localExisted && localRes.changed,
    updatedLocalYaml: localExisted && localRes.changed,
    addedFields: [...projectRes.updatedFields, ...localRes.updatedFields],
  };
}

/** Find every `target:` -> `device:` scalar in `.haltd/*.yaml` for VS Code diagnostics/hover. */
export function findYamlDeviceMatches(text: string): YamlDeviceSpan[] {
  const spans: YamlDeviceSpan[] = [];
  const lines = text.split(/\r?\n/);
  const stack: Array<{ indent: number; key: string }> = [];

  for (let lineIdx = 0; lineIdx < lines.length; lineIdx++) {
    const rawLine = lines[lineIdx];
    const clean = stripYamlComment(rawLine).replace(/\s+$/, "");
    if (!clean.trim()) continue;
    const indent = clean.match(/^(\s*)/)?.[1].length ?? 0;
    const trimmed = clean.trim();
    if (trimmed.startsWith("-")) continue;

    while (stack.length > 0 && stack[stack.length - 1].indent >= indent) {
      stack.pop();
    }
    const kv = trimmed.match(/^([A-Za-z0-9_]+)\s*:\s*(.*)$/);
    if (!kv) continue;
    const key = kv[1];
    const rest = kv[2].trim();
    if (rest === "") {
      stack.push({ indent, key });
      continue;
    }
    if (stack.map((s) => s.key).join(".") === "target" && key === "device") {
      const colonPos = rawLine.indexOf(":");
      let startCol = colonPos + 1;
      while (startCol < rawLine.length && (rawLine[startCol] === " " || rawLine[startCol] === "\t")) {
        startCol++;
      }
      const valueEndCol = clean.length;
      if (valueEndCol >= startCol) {
        spans.push({
          value: unquoteYamlScalar(rest),
          line: lineIdx,
          valueStartCol: startCol,
          valueEndCol,
        });
      }
    }
  }
  return spans;
}
