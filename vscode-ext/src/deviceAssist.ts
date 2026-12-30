import { execFile } from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import { patchWorkspaceProject } from "./projectConfigClient";
import { findYamlDeviceMatches } from "./projectConfigCore";
import type { DeviceCatalogEntry } from "./shared/protocol";

export type DeviceEntry = DeviceCatalogEntry;

const YAML_SELECTOR: vscode.DocumentSelector = [
  { scheme: "file", pattern: "**/.haltd/{project,local}.yaml" },
];
const CLI_TIMEOUT_MS = 5000;

export function formatKiB(bytes: number): string {
  if (bytes === 0) return "0 KiB";
  const kib = Math.round(bytes / 1024);
  return kib >= 1024 && kib % 1024 === 0 ? `${kib / 1024} MiB` : `${kib} KiB`;
}

export function profileOfEntry(entry?: DeviceEntry): string | undefined {
  return entry?.family ?? undefined;
}

function execDevicesCli(executable: string, filter?: string): Promise<DeviceEntry[]> {
  return new Promise((resolve, reject) => {
    execFile(
      executable,
      filter ? ["devices", "--json", "--filter", filter] : ["devices", "--json"],
      { timeout: CLI_TIMEOUT_MS, maxBuffer: 16 * 1024 * 1024 },
      (error, stdout) => {
        if (error) return reject(error);
        try {
          const parsed = JSON.parse(stdout) as unknown;
          if (!Array.isArray(parsed) || (!filter && parsed.length === 0)) {
            return reject(new Error("empty device list from haltd"));
          }
          resolve(parsed as DeviceEntry[]);
        } catch (err) {
          reject(err);
        }
      },
    );
  });
}

export class DeviceCatalog {
  private readonly aliases = new Map<string, Promise<DeviceEntry | undefined>>();
  private cached: Promise<DeviceEntry[]> | undefined;
  private byUpperName: Map<string, DeviceEntry> | undefined;

  constructor(
    private readonly extensionPath: string,
    private readonly getAdapterPath: () => string,
    private readonly client?: DataClient,
  ) {}

  async list(): Promise<DeviceEntry[]> {
    this.cached ??= this.load();
    return this.cached;
  }

  async lookup(name: string): Promise<DeviceEntry | undefined> {
    if (!this.byUpperName) {
      const map = new Map<string, DeviceEntry>();
      for (const e of await this.list()) map.set(e.name.toUpperCase(), e);
      this.byUpperName = map;
    }
    const key = name.trim().toUpperCase();
    const exact = this.byUpperName.get(key);
    if (exact || !key) return exact;
    let pending = this.aliases.get(key);
    if (!pending) {
      pending = this.load(key).then((entries) => {
        const matches = entries.filter((e) => e.matchKind === "package");
        return matches.length === 1 ? matches[0] : undefined;
      });
      if (this.aliases.size >= 128) this.aliases.clear();
      this.aliases.set(key, pending);
    }
    return pending;
  }

  private async load(filter?: string): Promise<DeviceEntry[]> {
    if (this.client) {
      try {
        await this.client.ensureConnected();
        const reply = await this.client.call<{ devices: DeviceEntry[] }>(
          "devices.list",
          filter ? { filter } : {},
        );
        if (Array.isArray(reply.devices) && (filter || reply.devices.length > 0)) {
          return reply.devices;
        }
      } catch {
        // Fall through to CLI or bundled catalog
      }
    }
    try {
      return await execDevicesCli(this.getAdapterPath(), filter);
    } catch {
      if (filter) return [];
      try {
        const fallback = path.join(this.extensionPath, "resources", "devices-stm32.json");
        return JSON.parse(fs.readFileSync(fallback, "utf8")) as DeviceEntry[];
      } catch {
        return [];
      }
    }
  }
}

function deviceMarkdown(entry: DeviceEntry): vscode.MarkdownString {
  const profile = profileOfEntry(entry);
  return new vscode.MarkdownString(
    [
      `**${entry.name}** (${entry.manufacturer || vscode.l10n.t("Unknown")})`,
      "",
      ...(entry.matchedPackage ? [`- Package: \`${entry.matchedPackage}\``] : []),
      ...(entry.familyName ? [`- Family: ${entry.familyName}`] : []),
      `- Core: \`${entry.core}\``,
      `- Flash: ${formatKiB(entry.flashSize)} | RAM: ${formatKiB(entry.ramSize)}`,
      ...(entry.sources?.length ? [`- Catalog: ${entry.sources.join(", ")}`] : []),
      `- Profile: ${profile ? `\`devices/${profile}.yaml\`` : vscode.l10n.t("no built-in profile")}`,
    ].join("\n"),
  );
}

function isHaltdYaml(document: vscode.TextDocument): boolean {
  const norm = document.uri.fsPath.replace(/\\/g, "/");
  return norm.endsWith("/.haltd/project.yaml") || norm.endsWith("/.haltd/local.yaml");
}

function yamlDeviceCompletionRangeAt(
  document: vscode.TextDocument,
  position: vscode.Position,
): vscode.Range | undefined {
  const line = document.lineAt(position.line).text;
  const match = line.slice(0, position.character).match(/^(\s+)device\s*:\s*["']?([^\s#"']*)$/);
  if (!match) return undefined;
  let inTarget = false;
  for (let i = position.line - 1; i >= 0; i--) {
    const stripped = document
      .lineAt(i)
      .text.replace(/\s+#.*$/, "")
      .trimEnd();
    if (!stripped.trim()) continue;
    if ((stripped.match(/^(\s*)/)?.[1].length ?? 0) === 0) {
      inTarget = stripped.trim().startsWith("target:");
      break;
    }
  }
  if (!inTarget) return undefined;
  const startCol = position.character - match[2].length;
  const after = line.slice(position.character).match(/^([^\s#"']*)/);
  return new vscode.Range(
    position.line,
    startCol,
    position.line,
    position.character + (after?.[1].length ?? 0),
  );
}

export async function pickDeviceFromCatalog(
  catalog: DeviceCatalog,
  opts: { placeHolder: string; detectedDevice?: string | null },
): Promise<DeviceEntry | undefined> {
  const devices = await catalog.list();
  if (devices.length === 0) throw new Error("device list is unavailable");
  const hint = opts.detectedDevice?.trim().toUpperCase() ?? "";
  const ranked = [...devices].sort((a, b) => {
    const rank = (name: string) => {
      const u = name.toUpperCase();
      return hint && u === hint ? 0 : hint && u.startsWith("STM32") ? 1 : 2;
    };
    return (hint ? rank(a.name) - rank(b.name) : 0) || a.name.localeCompare(b.name);
  });
  const picked = await vscode.window.showQuickPick(
    ranked.map((entry) => {
      const profile = profileOfEntry(entry);
      const hit = Boolean(hint && entry.name.toUpperCase() === hint);
      return {
        label: entry.name,
        description: `${entry.core} · ${formatKiB(entry.flashSize)} Flash · ${formatKiB(entry.ramSize)} RAM`,
        detail: `${hit ? vscode.l10n.t("$(sparkle) Detected in project · ") : ""}${[
          entry.sources?.join(", "),
          entry.familyName,
          profile
            ? vscode.l10n.t("Profile: devices/{0}.yaml", profile)
            : entry.manufacturer || vscode.l10n.t("Generic"),
        ]
          .filter(Boolean)
          .join(" · ")}`,
        entry,
      };
    }),
    { placeHolder: opts.placeHolder, matchOnDescription: true, matchOnDetail: true },
  );
  return picked?.entry;
}

export function registerDeviceAssist(
  context: vscode.ExtensionContext,
  getAdapterPath: () => string,
  onError: (error: unknown, context: string) => void,
  catalog: DeviceCatalog,
  onDeviceSelected?: (entry: DeviceEntry) => void,
  client?: DataClient,
): void {
  const diagnostics = vscode.languages.createDiagnosticCollection("haltd");

  const validateDocument = async (document: vscode.TextDocument) => {
    if (!isHaltdYaml(document)) return;
    if ((await catalog.list()).length === 0) {
      diagnostics.delete(document.uri);
      return;
    }
    const issues: vscode.Diagnostic[] = [];
    for (const span of findYamlDeviceMatches(document.getText())) {
      const range = new vscode.Range(span.line, span.valueStartCol, span.line, span.valueEndCol);
      if (!span.value.trim()) {
        issues.push(
          new vscode.Diagnostic(
            range,
            vscode.l10n.t("Haltd: target.device is empty"),
            vscode.DiagnosticSeverity.Warning,
          ),
        );
      } else if (!(await catalog.lookup(span.value))) {
        issues.push(
          new vscode.Diagnostic(
            range,
            vscode.l10n.t('Haltd: device not found in catalog: "{0}"', span.value),
            vscode.DiagnosticSeverity.Warning,
          ),
        );
      }
    }
    diagnostics.set(document.uri, issues);
  };

  for (const doc of vscode.workspace.textDocuments) void validateDocument(doc);

  context.subscriptions.push(
    diagnostics,
    vscode.workspace.onDidOpenTextDocument((doc) => void validateDocument(doc)),
    vscode.workspace.onDidChangeTextDocument((e) => void validateDocument(e.document)),
    vscode.workspace.onDidSaveTextDocument((doc) => void validateDocument(doc)),
    vscode.workspace.onDidCloseTextDocument((doc) => diagnostics.delete(doc.uri)),
    vscode.languages.registerCompletionItemProvider(
      YAML_SELECTOR,
      {
        async provideCompletionItems(document, position) {
          const range = yamlDeviceCompletionRangeAt(document, position);
          if (!range) return undefined;
          return (await catalog.list()).map((entry) => {
            const item = new vscode.CompletionItem(entry.name, vscode.CompletionItemKind.Value);
            item.detail = `${entry.core} · ${formatKiB(entry.flashSize)} Flash · ${formatKiB(entry.ramSize)} RAM`;
            item.documentation = deviceMarkdown(entry);
            item.range = range;
            return item;
          });
        },
      },
      '"',
      ":",
      " ",
    ),
    vscode.languages.registerHoverProvider(YAML_SELECTOR, {
      async provideHover(document, position) {
        for (const span of findYamlDeviceMatches(document.getText())) {
          const range = new vscode.Range(
            span.line,
            span.valueStartCol,
            span.line,
            span.valueEndCol,
          );
          if (!range.contains(position) || !span.value) continue;
          const entry = await catalog.lookup(span.value);
          return new vscode.Hover(
            entry
              ? deviceMarkdown(entry)
              : new vscode.MarkdownString(
                  `**${span.value}**\n\n${vscode.l10n.t("Not found in device catalog.")}`,
                ),
            range,
          );
        }
        return undefined;
      },
    }),
    vscode.commands.registerCommand("haltd.selectDevice", async () => {
      const folder = vscode.workspace.workspaceFolders?.[0];
      if (!folder) return;
      let picked: DeviceEntry | undefined;
      try {
        picked = await pickDeviceFromCatalog(catalog, {
          placeHolder: vscode.l10n.t("Select target device"),
        });
      } catch (err) {
        return onError(err, "Select Device");
      }
      if (!picked) return;
      const activeDoc = vscode.window.activeTextEditor?.document;
      if (activeDoc && isHaltdYaml(activeDoc) && activeDoc.isDirty) await activeDoc.save();
      const patched = await patchWorkspaceProject(
        folder.uri.fsPath,
        { project: { device: picked.name, overwriteExisting: true } },
        client,
        getAdapterPath,
      );
      const openPath =
        patched.projectYaml ?? path.join(folder.uri.fsPath, ".haltd", "project.yaml");
      if (fs.existsSync(openPath)) {
        const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(openPath));
        await vscode.window.showTextDocument(doc);
      }
      onDeviceSelected?.(picked);
    }),
  );
}
