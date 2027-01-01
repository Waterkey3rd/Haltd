import * as vscode from "vscode";
import {
  buildScopedCandidates,
  extractLeftChainAtOffset,
  splitQualifiedSymbolName,
} from "../../sdk/editor/exprExtractCore.mts";
import type { DataClient } from "./dataClient";

const C_FAMILY_LANGUAGES = new Set(["c", "cpp", "cuda-cpp", "objective-c", "objective-cpp"]);
const SCOPE_KINDS = new Set<vscode.SymbolKind>([
  vscode.SymbolKind.Namespace,
  vscode.SymbolKind.Class,
  vscode.SymbolKind.Struct,
  vscode.SymbolKind.Module,
  vscode.SymbolKind.Function,
  vscode.SymbolKind.Method,
  vscode.SymbolKind.Constructor,
]);
const VAR_KINDS = new Set<vscode.SymbolKind>([
  vscode.SymbolKind.Variable,
  vscode.SymbolKind.Constant,
  vscode.SymbolKind.Field,
  vscode.SymbolKind.Property,
]);

function withTimeout<T>(promise: Thenable<T> | Promise<T>, ms: number, fallback: T): Promise<T> {
  return Promise.race([
    Promise.resolve(promise).catch(() => fallback),
    new Promise<T>((r) => setTimeout(() => r(fallback), ms)),
  ]);
}

const spanSize = (r: vscode.Range) =>
  (r.end.line - r.start.line) * 10000 + (r.end.character - r.start.character);

function appendOverlap(target: string[], additions: string[]): void {
  let overlap = Math.min(target.length, additions.length);
  while (
    overlap > 0 &&
    !additions.slice(0, overlap).every((seg, i) => target[target.length - overlap + i] === seg)
  ) {
    overlap--;
  }
  target.push(...additions.slice(overlap));
}

async function queryEnclosingScope(
  doc: vscode.TextDocument,
  pos: vscode.Position,
  rootIdent: string,
): Promise<{ scopeSegments: string[]; offlinePrefixMatch?: string }> {
  if (!C_FAMILY_LANGUAGES.has(doc.languageId)) return { scopeSegments: [] };
  const raw = await withTimeout(
    vscode.commands.executeCommand<
      Array<vscode.DocumentSymbol | vscode.SymbolInformation> | undefined
    >("vscode.executeDocumentSymbolProvider", doc.uri),
    400,
    undefined,
  );
  if (!Array.isArray(raw) || raw.length === 0) return { scopeSegments: [] };

  const scopeSegments: string[] = [];
  let offlinePrefixMatch: string | undefined;
  if ("children" in raw[0] && "selectionRange" in raw[0]) {
    const chain: vscode.DocumentSymbol[] = [];
    const walk = (nodes: vscode.DocumentSymbol[]) => {
      for (const n of nodes) {
        if (!n.range.contains(pos)) continue;
        if (SCOPE_KINDS.has(n.kind)) chain.push(n);
        if (n.children.length) walk(n.children);
      }
    };
    walk(raw as vscode.DocumentSymbol[]);
    for (const node of chain.sort((a, b) => spanSize(b.range) - spanSize(a.range))) {
      appendOverlap(scopeSegments, splitQualifiedSymbolName(node.name));
      if (
        scopeSegments.length > 0 &&
        node.children.some((c) => VAR_KINDS.has(c.kind) && c.name === rootIdent)
      ) {
        offlinePrefixMatch = scopeSegments.join("::");
      }
    }
  } else {
    const syms = (raw as vscode.SymbolInformation[])
      .filter((s) => SCOPE_KINDS.has(s.kind) && s.location.range.contains(pos))
      .sort((a, b) => spanSize(b.location.range) - spanSize(a.location.range));
    for (const s of syms) {
      if (s.containerName) appendOverlap(scopeSegments, splitQualifiedSymbolName(s.containerName));
      appendOverlap(scopeSegments, splitQualifiedSymbolName(s.name));
    }
  }
  return { scopeSegments, offlinePrefixMatch };
}

export interface ResolveReply {
  resolved: string;
  matched: boolean;
}

export async function resolveEditorExpression(
  editor: vscode.TextEditor,
  client: DataClient,
  offlineResolve?: (candidates: string[]) => Promise<ResolveReply | undefined>,
): Promise<string | undefined> {
  if (!editor.selection.isEmpty) {
    const selected = editor.document.getText(editor.selection).trim();
    if (selected) return selected;
  }
  const pos = editor.selection.active;
  const extracted = extractLeftChainAtOffset(
    editor.document.getText(),
    editor.document.offsetAt(pos),
  );
  if (!extracted) return undefined;

  const workspace = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  const scope = extracted.explicitGlobal
    ? { scopeSegments: [] as string[], offlinePrefixMatch: undefined }
    : await queryEnclosingScope(editor.document, pos, extracted.rootIdent);
  const candidates = extracted.explicitGlobal
    ? [extracted.expr]
    : buildScopedCandidates(extracted.expr, false, scope.scopeSegments);

  if (candidates.length > 0) {
    const reply = client.connected
      ? await withTimeout(
          client.call<ResolveReply>("symbols.resolve", {
            candidates,
            ...(workspace ? { workspace } : {}),
          }),
          500,
          undefined,
        )
      : offlineResolve
        ? await withTimeout(offlineResolve(candidates), 500, undefined)
        : undefined;
    if (reply?.resolved && (client.connected || reply.matched)) return reply.resolved;
  }

  if (
    scope.offlinePrefixMatch &&
    !extracted.expr.startsWith(`${scope.offlinePrefixMatch}::`) &&
    extracted.expr !== scope.offlinePrefixMatch
  ) {
    return `${scope.offlinePrefixMatch}::${extracted.expr}`;
  }
  return extracted.expr;
}
