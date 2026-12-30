import * as path from "path";

export interface HaltdProjectPatch {
  device?: string;
  family?: string;
  elf?: string;
  interface?: string;
  speed?: number | string;
  flash?: string;
  runToMain?: boolean;
  stopOnEntry?: boolean;
  maskInterruptsOnStep?: boolean;
  vectorCatch?: boolean;
  freezeOnHalt?: string[];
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
  elf?: string;
  speed?: number | string;
  flash?: string;
  runToMain?: boolean;
  svd?: string;
  overwriteExisting?: boolean;
}

export interface YamlDeviceSpan {
  value: string;
  line: number;
  valueStartCol: number;
  valueEndCol: number;
}

export function stripJsonComments(source: string): string {
  let out = "";
  let inStr = false;
  for (let i = 0; i < source.length; i++) {
    const ch = source[i];
    if (inStr) {
      out += ch;
      if (ch === "\\" && i + 1 < source.length) out += source[++i];
      else if (ch === '"') inStr = false;
    } else if (ch === '"') {
      inStr = true;
      out += ch;
    } else if (ch === "/" && source[i + 1] === "/") {
      while (i < source.length && source[i] !== "\n") i++;
      out += "\n";
    } else if (ch === "/" && source[i + 1] === "*") {
      i += 2;
      while (i + 1 < source.length && !(source[i] === "*" && source[i + 1] === "/")) i++;
      i++;
    } else {
      out += ch;
    }
  }
  return out.replace(/,(\s*[}\]])/g, "$1");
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

/** Find every `target:` -> `device:` scalar in `.haltd/*.yaml` for VS Code diagnostics/hover. */
export function findYamlDeviceMatches(text: string): YamlDeviceSpan[] {
  const out: YamlDeviceSpan[] = [];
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
    if (rest.startsWith("{") && rest.endsWith("}")) continue;
    if (stack.map((s) => s.key).join(".") !== "target" || key !== "device") continue;
    let startCol = rawLine.indexOf(":") + 1;
    while (startCol < rawLine.length && (rawLine[startCol] === " " || rawLine[startCol] === "\t")) {
      startCol++;
    }
    if (clean.length >= startCol) {
      out.push({
        value: unquoteYaml(rest),
        line: lineIdx,
        valueStartCol: startCol,
        valueEndCol: clean.length,
      });
    }
  }
  return out;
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

const DUPLICATED_TARGET_KEYS = new Set([
  "device",
  "elf",
  "interface",
  "speed",
  "flash",
  "runToMain",
]);

function stripDuplicatedTargetFields(entry: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(entry)) {
    if (!DUPLICATED_TARGET_KEYS.has(k)) out[k] = v;
  }
  return out;
}

/** Merge thin `type: "haltd"` launch & attach entries into `.vscode/launch.json`. */
export function mergeHaltdLaunchJson(
  existingText: string | undefined,
  params: { preLaunchTask?: string } = {},
): string {
  const launchCfg: Record<string, unknown> = {
    name: "Haltd: Build & Debug",
    type: "haltd",
    request: "launch",
    ...(params.preLaunchTask ? { preLaunchTask: params.preLaunchTask } : {}),
  };
  const attachCfg: Record<string, unknown> = {
    name: "Haltd: Attach",
    type: "haltd",
    request: "attach",
  };
  let root: Record<string, unknown> = { version: "0.2.0", configurations: [] };
  if (existingText?.trim()) {
    try {
      const parsed = JSON.parse(stripJsonComments(existingText)) as Record<string, unknown>;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) root = parsed;
    } catch {
      // Fall back to fresh launch.json structure
    }
  }
  const configs = Array.isArray(root.configurations)
    ? [...(root.configurations as Record<string, unknown>[])]
    : [];
  let hasLaunch = false;
  let hasAttach = false;
  for (let i = 0; i < configs.length; i++) {
    const cfg = configs[i];
    if (!cfg || typeof cfg !== "object" || cfg.type !== "haltd") continue;
    const req = cfg.request ?? "launch";
    if (req === "launch" && !hasLaunch) {
      hasLaunch = true;
      configs[i] = {
        ...stripDuplicatedTargetFields(cfg),
        type: "haltd",
        request: "launch",
        ...(params.preLaunchTask ? { preLaunchTask: params.preLaunchTask } : {}),
      };
    } else if (req === "attach" && !hasAttach) {
      hasAttach = true;
      configs[i] = { ...stripDuplicatedTargetFields(cfg), type: "haltd", request: "attach" };
    }
  }
  if (!hasLaunch) configs.push(launchCfg);
  if (!hasAttach) configs.push(attachCfg);
  return `${JSON.stringify({ version: "0.2.0", ...root, configurations: configs }, null, 4)}\n`;
}
