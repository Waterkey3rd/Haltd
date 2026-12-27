import * as path from "path";
import { stripJsonComments } from "./projectSetupCore";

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
