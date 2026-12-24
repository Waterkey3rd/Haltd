export function stripYamlComment(line: string): string {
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

export function unquoteYaml(raw: string): string {
  const s = raw.trim();
  if (
    s.length >= 2 &&
    ((s.startsWith('"') && s.endsWith('"')) || (s.startsWith("'") && s.endsWith("'")))
  ) {
    return s.slice(1, -1).replace(/\\"/g, '"').replace(/\\\\/g, "\\");
  }
  return s;
}

export const quoteYaml = (value: string): string =>
  `"${value.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;

export function parseBool(raw: string): boolean | undefined {
  const clean = unquoteYaml(raw).toLowerCase();
  return clean === "true" ? true : clean === "false" ? false : undefined;
}

export function parsePosInt(raw: string): number | undefined {
  const clean = unquoteYaml(raw);
  if (!/^\d+$/.test(clean)) return undefined;
  const n = Number(clean);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
}

export function splitTopFlowEntries(flowInner: string): Array<[string, string]> {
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

export interface ScannedScalar {
  section: string;
  key: string;
  rawVal: string;
  line: number;
  valueStartCol: number;
  valueEndCol: number;
  inFlow: boolean;
}

export function scanYamlScalars(text: string): ScannedScalar[] {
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
