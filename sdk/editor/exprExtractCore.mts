export interface ExtractedChain {
  expr: string;
  explicitGlobal: boolean;
  rootPath: string;
  rootIdent: string;
}

const CPP_KEYWORDS = new Set(
  "alignas alignof and and_eq asm auto bitand bitor bool break case catch char char8_t char16_t char32_t class compl concept const consteval constexpr constinit const_cast continue co_await co_return co_yield decltype default delete do double dynamic_cast else enum explicit export extern false float for friend goto if inline int long mutable namespace new noexcept not not_eq nullptr operator or or_eq private protected public register reinterpret_cast requires return short signed sizeof static static_assert static_cast struct switch template this thread_local throw true try typedef typeid typename union unsigned using virtual void volatile wchar_t while xor xor_eq".split(
    " ",
  ),
);

const ANONYMOUS_NAMES = new Set([
  "",
  "(anonymous namespace)",
  "anonymous namespace",
  "(anonymous)",
  "<anonymous>",
  "<unnamed>",
  "__anon",
]);

const MAX_SCAN_WINDOW = 512;
const isIdentChar = (ch?: string) => ch !== undefined && /[A-Za-z0-9_]/.test(ch);
const isIdentStart = (ch?: string) => ch !== undefined && /[A-Za-z_]/.test(ch);

function skipBack(src: string, pos: number, min: number, horizOnly = false): number {
  let p = pos;
  while (
    p > min &&
    (horizOnly ? src[p - 1] === " " || src[p - 1] === "\t" : /\s/.test(src[p - 1]))
  ) {
    p--;
  }
  return p;
}

function isSubscriptOpen(src: string, openIdx: number): boolean {
  const left = skipBack(src, openIdx, Math.max(0, openIdx - 64), true);
  if (left <= 0) return false;
  const ch = src[left - 1];
  return isIdentChar(ch) || ch === "]" || ch === ")";
}

function matchBracketForward(src: string, openIdx: number, maxPos: number): number | undefined {
  let depth = 0;
  let quote: string | null = null;
  for (let i = openIdx; i < maxPos; i++) {
    const ch = src[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') quote = ch;
    else if (ch === ";" || ch === "{" || ch === "}") return undefined;
    else if (ch === "[") depth++;
    else if (ch === "]" && --depth === 0) return i;
  }
  return undefined;
}

function matchDelimBack(
  src: string,
  closeIdx: number,
  minPos: number,
  openCh: string,
  closeCh: string,
  stopNewline = false,
): number | undefined {
  let depth = 0;
  let quote: string | null = null;
  for (let i = closeIdx; i >= minPos; i--) {
    const ch = src[i];
    if (!stopNewline && quote) {
      if (ch === quote && src[i - 1] !== "\\") quote = null;
      continue;
    }
    if (!stopNewline && (ch === "'" || ch === '"')) quote = ch;
    else if (ch === ";" || ch === "{" || ch === "}" || (stopNewline && ch === "\n")) {
      return undefined;
    } else if (ch === closeCh) depth++;
    else if (ch === openCh && --depth === 0) return i;
  }
  return undefined;
}

function findOutermostSubscriptEnd(
  src: string,
  cursor: number,
  minPos: number,
  maxPos: number,
): number | undefined {
  let depth = 0;
  let outermost: number | undefined;
  let quote: string | null = null;
  for (let i = cursor - 1; i >= minPos; i--) {
    const ch = src[i];
    if (quote) {
      if (ch === quote && src[i - 1] !== "\\") quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') quote = ch;
    else if (ch === ";" || ch === "{" || ch === "}" || ch === "\n") break;
    else if (ch === "]") depth++;
    else if (ch === "[") {
      if (depth > 0) depth--;
      else {
        if (!isSubscriptOpen(src, i)) break;
        const closeIdx = matchBracketForward(src, i, maxPos);
        if (closeIdx === undefined || closeIdx < cursor) break;
        outermost = closeIdx + 1;
      }
    }
  }
  return outermost;
}

function consumeIdentBack(src: string, end: number, minPos: number): number | undefined {
  let start = end;
  while (start > minPos && isIdentChar(src[start - 1])) start--;
  return start < end && isIdentStart(src[start]) ? start : undefined;
}

function consumePathBack(
  src: string,
  end: number,
  minPos: number,
): { start: number; explicitGlobal: boolean } | undefined {
  let pos = consumeIdentBack(src, end, minPos);
  if (pos === undefined) return undefined;
  let explicitGlobal = false;
  while (pos >= minPos + 2) {
    const sp = skipBack(src, pos, minPos);
    if (sp < minPos + 2 || src.slice(sp - 2, sp) !== "::") break;
    const colonStart = sp - 2;
    const left = skipBack(src, colonStart, minPos);
    if (left > minPos && src[left - 1] === ">") {
      const open = matchDelimBack(src, left - 1, minPos, "<", ">", true);
      const idStart =
        open !== undefined ? consumeIdentBack(src, skipBack(src, open, minPos), minPos) : undefined;
      if (idStart === undefined) break;
      pos = idStart;
      continue;
    }
    const prev = consumeIdentBack(src, left, minPos);
    if (prev !== undefined) {
      pos = prev;
      continue;
    }
    if (left === 0 || !isIdentChar(src[left - 1])) {
      pos = colonStart;
      explicitGlobal = true;
    }
    break;
  }
  return { start: pos, explicitGlobal };
}

function extractRootPath(expr: string): { rootPath: string; rootIdent: string } {
  const s = expr.startsWith("::") ? expr.slice(2) : expr;
  let angle = 0;
  let paren = 0;
  let end = s.length;
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (ch === "<") angle++;
    else if (ch === ">" && angle > 0) angle--;
    else if (ch === "(") paren++;
    else if (ch === ")" && paren > 0) paren--;
    else if (
      angle === 0 &&
      paren === 0 &&
      (ch === "." || ch === "[" || (ch === "-" && s[i + 1] === ">"))
    ) {
      end = i;
      break;
    }
  }
  const rootPath = s.slice(0, end);
  const parts = splitQualifiedSymbolName(rootPath);
  return { rootPath, rootIdent: parts[parts.length - 1] ?? rootPath };
}

export function extractLeftChainAtOffset(src: string, cursor: number): ExtractedChain | undefined {
  if (cursor < 0 || cursor > src.length) return undefined;
  const minPos = Math.max(0, cursor - MAX_SCAN_WINDOW);
  const maxPos = Math.min(src.length, cursor + MAX_SCAN_WINDOW);

  let anchorEnd = findOutermostSubscriptEnd(src, cursor, minPos, maxPos);
  if (anchorEnd === undefined) {
    const beforeLine = src.slice(src.lastIndexOf("\n", cursor - 1) + 1, cursor);
    const attrIdx = beforeLine.lastIndexOf("[[");
    if (attrIdx >= 0 && !beforeLine.slice(attrIdx).includes("]]")) return undefined;

    if (src[cursor] === "]") anchorEnd = cursor + 1;
    else if (cursor > 0 && src[cursor - 1] === "]") anchorEnd = cursor;
    else if (isIdentChar(src[cursor]) || (cursor > 0 && isIdentChar(src[cursor - 1]))) {
      let s = isIdentChar(src[cursor]) ? cursor : cursor - 1;
      let e = cursor;
      while (s > 0 && isIdentChar(src[s - 1])) s--;
      if (isIdentChar(src[cursor])) while (e < src.length && isIdentChar(src[e])) e++;
      const word = src.slice(s, e);
      if (isIdentStart(word[0]) && !CPP_KEYWORDS.has(word)) anchorEnd = e;
    } else if (src[cursor] === "[" && isSubscriptOpen(src, cursor)) {
      const closeIdx = matchBracketForward(src, cursor, maxPos);
      if (closeIdx !== undefined) anchorEnd = closeIdx + 1;
    }
  }
  if (anchorEnd === undefined) return undefined;

  let chainStart = anchorEnd;
  let explicitGlobal = false;
  let pos = anchorEnd;
  while (pos > minPos) {
    while (pos > minPos && src[pos - 1] === "]") {
      const openIdx = matchDelimBack(src, pos - 1, minPos, "[", "]");
      if (openIdx === undefined || !isSubscriptOpen(src, openIdx)) return undefined;
      chainStart = openIdx;
      pos = skipBack(src, openIdx, minPos);
    }
    if (pos > minPos && src[pos - 1] === ")") {
      const openParen = matchDelimBack(src, pos - 1, minPos, "(", ")");
      if (openParen === undefined) return undefined;
      const before = skipBack(src, openParen, minPos);
      if (before > minPos && (isIdentChar(src[before - 1]) || src[before - 1] === ">")) {
        return undefined;
      }
      const inner = src.slice(openParen + 1, pos - 1).trim();
      if (!inner || /[;=,{}]/.test(inner)) return undefined;
      chainStart = openParen;
      break;
    }
    const pathRes = consumePathBack(src, pos, minPos);
    if (!pathRes) return undefined;
    const leaf = src.slice(pathRes.start, pos);
    if (!leaf.includes("::") && CPP_KEYWORDS.has(leaf)) return undefined;
    chainStart = pathRes.start;
    explicitGlobal = pathRes.explicitGlobal;
    pos = pathRes.start;
    if (explicitGlobal) break;

    const opEnd = skipBack(src, pos, minPos);
    if (opEnd >= minPos + 2 && src.slice(opEnd - 2, opEnd) === "->") {
      if (src[opEnd] === "*") break;
      pos = skipBack(src, opEnd - 2, minPos);
      continue;
    }
    if (opEnd >= minPos + 1 && src[opEnd - 1] === ".") {
      const prev = opEnd >= 2 ? src[opEnd - 2] : undefined;
      if (prev === "." || (prev !== undefined && /\d/.test(prev))) break;
      pos = skipBack(src, opEnd - 1, minPos);
      continue;
    }
    break;
  }

  const expr = src
    .slice(chainStart, anchorEnd)
    .replace(/\s*\r?\n\s*/g, " ")
    .replace(/\s*(::|->|\.)\s*/g, "$1")
    .replace(/\s*\[\s*/g, "[")
    .replace(/\s*\]/g, "]")
    .replace(/\(\s*\*\s*/g, "(*")
    .replace(/\s*\)/g, ")")
    .replace(/\s{2,}/g, " ")
    .trim();
  if (!expr) return undefined;
  const { rootPath, rootIdent } = extractRootPath(expr);
  return rootIdent && !CPP_KEYWORDS.has(rootIdent)
    ? { expr, explicitGlobal, rootPath, rootIdent }
    : undefined;
}

export function splitQualifiedSymbolName(rawName: string): string[] {
  let text = rawName
    .trim()
    .replace(/(?:\s+(?:const|volatile|noexcept(?:\([^)]*\))?|override|final)|\s*&{1,2})+\s*$/, "")
    .trim();
  if (text.endsWith(")")) {
    const open = matchDelimBack(text, text.length - 1, 0, "(", ")");
    if (open !== undefined && open > 0) text = text.slice(0, open).trim();
  }
  if (!text) return [];
  const out: string[] = [];
  let start = 0;
  let angle = 0;
  const push = (seg: string) => {
    const t = seg.trim();
    if (t && !ANONYMOUS_NAMES.has(t.toLowerCase()) && !t.startsWith("(")) out.push(t);
  };
  for (let i = 0; i < text.length; i++) {
    if (text[i] === "<") angle++;
    else if (text[i] === ">" && angle > 0) angle--;
    else if (angle === 0 && text[i] === ":" && text[i + 1] === ":") {
      push(text.slice(start, i));
      start = ++i + 1;
    }
  }
  push(text.slice(start));
  return out;
}

export function buildScopedCandidates(
  rawExpr: string,
  explicitGlobal: boolean,
  scopeChain: string[],
): string[] {
  const trimmed = rawExpr.trim();
  if (!trimmed) return [];
  if (explicitGlobal || trimmed.startsWith("::")) return [trimmed];
  const seen = new Set<string>();
  const add = (c: string) => {
    if (!seen.has(c)) seen.add(c);
  };
  for (let len = scopeChain.length; len >= 1; len--) {
    const prefix = scopeChain.slice(0, len).join("::");
    if (prefix && trimmed !== prefix && !trimmed.startsWith(`${prefix}::`)) {
      add(`${prefix}::${trimmed}`);
    }
  }
  add(trimmed);
  return [...seen];
}
