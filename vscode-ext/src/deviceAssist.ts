import { execFile } from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import {
  ensureHaltdGitignore,
  findYamlDeviceMatches,
  upsertHaltdProjectYaml,
} from "./projectConfigCore";
import type { DeviceCatalogEntry } from "./shared/protocol";

export type DeviceEntry = DeviceCatalogEntry;

interface ParsedDeviceConfig {
  name: string;
  objectStart: number;
  typeIsHaltd: boolean;
  deviceValue?: string;
  deviceValueRange?: vscode.Range;
  deviceQuoteRange?: vscode.Range;
  typeLineRange?: vscode.Range;
}

const ASSIST_SELECTOR: vscode.DocumentSelector = [
  { language: "jsonc", pattern: "**/.vscode/launch.json" },
  { language: "json", pattern: "**/.vscode/launch.json" },
  { scheme: "file", pattern: "**/.haltd/{project,local}.yaml" },
];

const CLI_TIMEOUT_MS = 5000;

export function formatKiB(bytes: number): string {
  if (bytes === 0) {
    return "0 KiB";
  }
  const kib = Math.round(bytes / 1024);
  if (kib >= 1024 && kib % 1024 === 0) {
    return `${kib / 1024} MiB`;
  }
  return `${kib} KiB`;
}

/** Read device family profile from the backend-provided `DeviceCatalogEntry`. */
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
        if (error) {
          reject(error);
          return;
        }
        try {
          const parsed = JSON.parse(stdout) as unknown;
          if (!Array.isArray(parsed) || (!filter && parsed.length === 0)) {
            reject(new Error("empty device list from haltd"));
            return;
          }
          resolve(parsed as DeviceEntry[]);
        } catch (parseErr) {
          reject(parseErr);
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
      const entries = await this.list();
      const map = new Map<string, DeviceEntry>();
      for (const entry of entries) {
        map.set(entry.name.toUpperCase(), entry);
      }
      this.byUpperName = map;
    }
    const key = name.trim().toUpperCase();
    const exact = this.byUpperName.get(key);
    if (exact || !key) return exact;
    // Ask the registry to interpret package patterns. A unique fuzzy hit isn't an alias.
    let pending = this.aliases.get(key);
    if (!pending) {
      pending = this.load(key).then((entries) => {
        const matches = entries.filter((entry) => entry.matchKind === "package");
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
        // Fall through to CLI or bundled catalog when daemon/DLL is unavailable
      }
    }
    try {
      return await execDevicesCli(this.getAdapterPath(), filter);
    } catch {
      if (filter) return [];
      const fallback = path.join(this.extensionPath, "resources", "devices-stm32.json");
      try {
        const raw = fs.readFileSync(fallback, "utf8");
        return JSON.parse(raw) as DeviceEntry[];
      } catch {
        return [];
      }
    }
  }
}

interface JsoncToken {
  kind: "string" | "punct" | "other";
  text: string;
  start: number;
  end: number;
}

function tokenizeJsonc(source: string): JsoncToken[] {
  const tokens: JsoncToken[] = [];
  let i = 0;
  const len = source.length;
  while (i < len) {
    const ch = source[i];
    if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") {
      i++;
      continue;
    }
    if (ch === "/" && source[i + 1] === "/") {
      i += 2;
      while (i < len && source[i] !== "\n") {
        i++;
      }
      continue;
    }
    if (ch === "/" && source[i + 1] === "*") {
      i += 2;
      while (i + 1 < len && !(source[i] === "*" && source[i + 1] === "/")) {
        i++;
      }
      i = Math.min(len, i + 2);
      continue;
    }
    if (ch === '"') {
      const start = i;
      i++;
      let value = "";
      while (i < len) {
        const c = source[i];
        if (c === "\\") {
          if (i + 1 < len) {
            value += source[i + 1];
            i += 2;
            continue;
          }
          i++;
          break;
        }
        if (c === '"') {
          i++;
          break;
        }
        if (c === "\n" || c === "\r") {
          break;
        }
        value += c;
        i++;
      }
      tokens.push({ kind: "string", text: value, start, end: i });
      continue;
    }
    if (ch === "{" || ch === "}" || ch === "[" || ch === "]" || ch === ":" || ch === ",") {
      tokens.push({ kind: "punct", text: ch, start: i, end: i + 1 });
      i++;
      continue;
    }
    const start = i;
    while (
      i < len &&
      !' \t\r\n{}[]:,"'.includes(source[i]) &&
      !(source[i] === "/" && (source[i + 1] === "/" || source[i + 1] === "*"))
    ) {
      i++;
    }
    tokens.push({ kind: "other", text: source.slice(start, i), start, end: i });
  }
  return tokens;
}

/** Find every object literal in launch.json that has `"type": "haltd"`. */
function parseHaltdConfigs(document: vscode.TextDocument): ParsedDeviceConfig[] {
  const tokens = tokenizeJsonc(document.getText());
  const configs: ParsedDeviceConfig[] = [];
  const stack: Array<{
    depth: number;
    start: number;
    name: string;
    typeValue?: string;
    typeLineRange?: vscode.Range;
    deviceValue?: string;
    deviceValueRange?: vscode.Range;
    deviceQuoteRange?: vscode.Range;
  }> = [];

  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    if (tok.kind === "punct" && tok.text === "{") {
      stack.push({ depth: stack.length + 1, start: tok.start, name: "haltd" });
      continue;
    }
    if (tok.kind === "punct" && tok.text === "}") {
      const top = stack.pop();
      if (top && top.typeValue === "haltd") {
        configs.push({
          name: top.name,
          objectStart: top.start,
          typeIsHaltd: true,
          deviceValue: top.deviceValue,
          deviceValueRange: top.deviceValueRange,
          deviceQuoteRange: top.deviceQuoteRange,
          typeLineRange: top.typeLineRange,
        });
      }
      continue;
    }
    if (stack.length === 0 || tok.kind !== "string") {
      continue;
    }
    const colon = tokens[i + 1];
    const val = tokens[i + 2];
    if (!colon || colon.kind !== "punct" || colon.text !== ":" || !val) {
      continue;
    }
    // Only record keys belonging to the innermost open object when it wasn't pushed by a nested array/object.
    const current = stack[stack.length - 1];
    const key = tok.text;
    if (key === "type" && val.kind === "string") {
      current.typeValue = val.text;
      current.typeLineRange = new vscode.Range(
        document.positionAt(tok.start),
        document.positionAt(val.end),
      );
    } else if (key === "name" && val.kind === "string") {
      current.name = val.text;
    } else if (key === "device" && val.kind === "string") {
      current.deviceValue = val.text;
      const innerStart = Math.min(val.start + 1, val.end);
      const innerEnd = Math.max(
        innerStart,
        val.end -
          (document.getText(
            new vscode.Range(document.positionAt(val.end - 1), document.positionAt(val.end)),
          ) === '"'
            ? 1
            : 0),
      );
      current.deviceValueRange = new vscode.Range(
        document.positionAt(innerStart),
        document.positionAt(innerEnd),
      );
      current.deviceQuoteRange = new vscode.Range(
        document.positionAt(val.start),
        document.positionAt(val.end),
      );
    }
  }
  return configs;
}

/** Determine whether the cursor sits inside a `"device": "..."` value of a haltd config,
 *  tolerating incomplete JSON while typing. */
function completionRangeAt(
  document: vscode.TextDocument,
  position: vscode.Position,
): vscode.Range | undefined {
  const line = document.lineAt(position.line).text;
  const before = line.slice(0, position.character);
  const match = before.match(/"device"\s*:\s*"([^"]*)$/);
  if (!match) {
    return undefined;
  }
  const valueStartCol = position.character - match[1].length;
  const after = line.slice(position.character);
  const afterMatch = after.match(/^([^"]*)"/);
  const valueEndCol = afterMatch ? position.character + afterMatch[1].length : position.character;

  // Verify the enclosing object has `"type": "haltd"`.
  const text = document.getText();
  const offset = document.offsetAt(position);
  let depth = 0;
  let openBrace = -1;
  for (let i = offset - 1; i >= 0; i--) {
    const ch = text[i];
    if (ch === "}") {
      depth++;
    } else if (ch === "{") {
      if (depth === 0) {
        openBrace = i;
        break;
      }
      depth--;
    }
  }
  if (openBrace < 0) {
    return undefined;
  }
  depth = 0;
  let closeBrace = text.length;
  for (let i = offset; i < text.length; i++) {
    const ch = text[i];
    if (ch === "{") {
      depth++;
    } else if (ch === "}") {
      if (depth === 0) {
        closeBrace = i + 1;
        break;
      }
      depth--;
    }
  }
  const block = text.slice(openBrace, closeBrace);
  if (!/"type"\s*:\s*"haltd"/.test(block)) {
    return undefined;
  }
  return new vscode.Range(position.line, valueStartCol, position.line, valueEndCol);
}

function deviceMarkdown(entry: DeviceEntry): vscode.MarkdownString {
  const profile = profileOfEntry(entry);
  const lines = [
    `**${entry.name}** (${entry.manufacturer || vscode.l10n.t("Unknown")})`,
    "",
    ...(entry.matchedPackage ? [`- Package: \`${entry.matchedPackage}\``] : []),
    ...(entry.familyName ? [`- Family: ${entry.familyName}`] : []),
    `- Core: \`${entry.core}\``,
    `- Flash: ${formatKiB(entry.flashSize)} | RAM: ${formatKiB(entry.ramSize)}`,
    ...(entry.sources?.length ? [`- Catalog: ${entry.sources.join(", ")}`] : []),
    `- Profile: ${profile ? `\`devices/${profile}.yaml\`` : vscode.l10n.t("no built-in profile")}`,
  ];
  return new vscode.MarkdownString(lines.join("\n"));
}

function isLaunchJson(document: vscode.TextDocument): boolean {
  const normalized = document.uri.fsPath.replace(/\\/g, "/");
  return normalized.endsWith("/.vscode/launch.json");
}

function isHaltdYaml(document: vscode.TextDocument): boolean {
  const normalized = document.uri.fsPath.replace(/\\/g, "/");
  return normalized.endsWith("/.haltd/project.yaml") || normalized.endsWith("/.haltd/local.yaml");
}

function yamlDeviceCompletionRangeAt(
  document: vscode.TextDocument,
  position: vscode.Position,
): vscode.Range | undefined {
  const line = document.lineAt(position.line).text;
  const before = line.slice(0, position.character);
  const match = before.match(/^(\s+)device\s*:\s*["']?([^\s#"']*)$/);
  if (!match) {
    return undefined;
  }
  const lineIndent = match[1].length;
  // Walk upward to confirm the enclosing top-level section is `target:`.
  let inTargetSection = false;
  for (let i = position.line - 1; i >= 0; i--) {
    const raw = document.lineAt(i).text;
    const stripped = raw.replace(/\s+#.*$/, "").trimEnd();
    if (!stripped.trim()) continue;
    const indent = stripped.match(/^(\s*)/)?.[1].length ?? 0;
    if (indent < lineIndent && indent === 0) {
      inTargetSection = stripped.trim().startsWith("target:");
      break;
    }
  }
  if (!inTargetSection) {
    return undefined;
  }
  const valueStartCol = position.character - match[2].length;
  const after = line.slice(position.character);
  const afterMatch = after.match(/^([^\s#"']*)/);
  const valueEndCol = afterMatch ? position.character + afterMatch[1].length : position.character;
  return new vscode.Range(position.line, valueStartCol, position.line, valueEndCol);
}

export function registerDeviceAssist(
  context: vscode.ExtensionContext,
  getAdapterPath: () => string,
  onError: (error: unknown, context: string) => void = (err) => {
    void vscode.window.showErrorMessage(
      `Haltd: ${err instanceof Error ? err.message : String(err)}`,
    );
  },
  catalog: DeviceCatalog = new DeviceCatalog(context.extensionPath, getAdapterPath),
  onDeviceSelected?: (entry: DeviceEntry) => void,
): void {
  const diagnostics = vscode.languages.createDiagnosticCollection("haltd");

  const validateDocument = async (document: vscode.TextDocument) => {
    const inLaunch = isLaunchJson(document);
    const inYaml = isHaltdYaml(document);
    if (!inLaunch && !inYaml) {
      return;
    }
    const entries = await catalog.list();
    if (entries.length === 0) {
      diagnostics.delete(document.uri);
      return;
    }
    const issues: vscode.Diagnostic[] = [];
    if (inYaml) {
      for (const span of findYamlDeviceMatches(document.getText())) {
        const range = new vscode.Range(span.line, span.valueStartCol, span.line, span.valueEndCol);
        if (span.value.trim() === "") {
          issues.push(
            new vscode.Diagnostic(
              range,
              vscode.l10n.t("Haltd: target.device is empty"),
              vscode.DiagnosticSeverity.Warning,
            ),
          );
          continue;
        }
        const found = await catalog.lookup(span.value);
        if (!found) {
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
      return;
    }

    const configs = parseHaltdConfigs(document);
    for (const cfg of configs) {
      if (!cfg.deviceQuoteRange) {
        continue;
      }
      const value = cfg.deviceValue ?? "";
      if (value.trim() === "") {
        issues.push(
          new vscode.Diagnostic(
            cfg.deviceQuoteRange,
            vscode.l10n.t("Haltd: device is empty"),
            vscode.DiagnosticSeverity.Warning,
          ),
        );
        continue;
      }
      // Skip unresolved VS Code variable placeholders like ${input:device}.
      if (value.includes("${")) {
        continue;
      }
      const found = await catalog.lookup(value);
      if (!found) {
        issues.push(
          new vscode.Diagnostic(
            cfg.deviceQuoteRange,
            vscode.l10n.t('Haltd: device not found in catalog: "{0}"', value),
            vscode.DiagnosticSeverity.Warning,
          ),
        );
      }
    }
    diagnostics.set(document.uri, issues);
  };

  for (const doc of vscode.workspace.textDocuments) {
    void validateDocument(doc);
  }

  context.subscriptions.push(
    diagnostics,
    vscode.workspace.onDidOpenTextDocument((doc) => void validateDocument(doc)),
    vscode.workspace.onDidChangeTextDocument((event) => void validateDocument(event.document)),
    vscode.workspace.onDidSaveTextDocument((doc) => void validateDocument(doc)),
    vscode.workspace.onDidCloseTextDocument((doc) => diagnostics.delete(doc.uri)),
    vscode.languages.registerCompletionItemProvider(
      ASSIST_SELECTOR,
      {
        async provideCompletionItems(document, position) {
          const range = isHaltdYaml(document)
            ? yamlDeviceCompletionRangeAt(document, position)
            : completionRangeAt(document, position);
          if (!range) {
            return undefined;
          }
          const devices = await catalog.list();
          return devices.map((entry) => {
            const item = new vscode.CompletionItem(entry.name, vscode.CompletionItemKind.Value);
            item.detail = `${entry.core} · ${formatKiB(entry.flashSize)} Flash · ${formatKiB(entry.ramSize)} RAM`;
            item.documentation = deviceMarkdown(entry);
            item.range = range;
            item.insertText = entry.name;
            item.filterText = entry.name;
            item.sortText = entry.name;
            return item;
          });
        },
      },
      '"',
      ":",
      " ",
    ),
    vscode.languages.registerHoverProvider(ASSIST_SELECTOR, {
      async provideHover(document, position) {
        if (isHaltdYaml(document)) {
          for (const span of findYamlDeviceMatches(document.getText())) {
            const range = new vscode.Range(
              span.line,
              span.valueStartCol,
              span.line,
              span.valueEndCol,
            );
            if (range.contains(position) && span.value) {
              const entry = await catalog.lookup(span.value);
              if (entry) {
                return new vscode.Hover(deviceMarkdown(entry), range);
              }
              return new vscode.Hover(
                new vscode.MarkdownString(
                  `**${span.value}**\n\n${vscode.l10n.t("Not found in device catalog.")}`,
                ),
                range,
              );
            }
          }
          return undefined;
        }
        const configs = parseHaltdConfigs(document);
        for (const cfg of configs) {
          if (cfg.deviceQuoteRange?.contains(position) && cfg.deviceValue) {
            const entry = await catalog.lookup(cfg.deviceValue);
            if (entry) {
              return new vscode.Hover(deviceMarkdown(entry), cfg.deviceQuoteRange);
            }
            return new vscode.Hover(
              new vscode.MarkdownString(
                `**${cfg.deviceValue}**\n\n${vscode.l10n.t("Not found in device catalog.")}`,
              ),
              cfg.deviceQuoteRange,
            );
          }
        }
        return undefined;
      },
    }),
    vscode.commands.registerCommand("haltd.selectDevice", async () => {
      const folder = vscode.workspace.workspaceFolders?.[0];
      const projectYamlFs = folder && path.join(folder.uri.fsPath, ".haltd", "project.yaml");
      const activeDoc = vscode.window.activeTextEditor?.document;
      const preferLaunchLegacy =
        activeDoc && isLaunchJson(activeDoc) && (!projectYamlFs || !fs.existsSync(projectYamlFs));

      if (!preferLaunchLegacy && (projectYamlFs || (activeDoc && isHaltdYaml(activeDoc)))) {
        const pickedDevice = await pickDeviceFromCatalog(catalog, onError);
        if (!pickedDevice) {
          return;
        }
        if (activeDoc && isHaltdYaml(activeDoc)) {
          const updated = upsertHaltdProjectYaml(activeDoc.getText(), {
            device: pickedDevice.name,
            overwriteExisting: true,
          });
          const edit = new vscode.WorkspaceEdit();
          const fullRange = new vscode.Range(
            activeDoc.positionAt(0),
            activeDoc.positionAt(activeDoc.getText().length),
          );
          edit.replace(activeDoc.uri, fullRange, updated.text);
          await vscode.workspace.applyEdit(edit);
          await activeDoc.save();
          onDeviceSelected?.(pickedDevice);
          return;
        }
        if (folder && projectYamlFs) {
          ensureHaltdGitignore(folder.uri.fsPath);
          const existing = fs.existsSync(projectYamlFs)
            ? fs.readFileSync(projectYamlFs, "utf8")
            : undefined;
          const updated = upsertHaltdProjectYaml(existing, {
            device: pickedDevice.name,
            overwriteExisting: true,
          });
          fs.writeFileSync(projectYamlFs, updated.text, "utf8");
          const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(projectYamlFs));
          await vscode.window.showTextDocument(doc);
          onDeviceSelected?.(pickedDevice);
          return;
        }
      }

      const targetDoc = await findLaunchDocument();
      if (!targetDoc) {
        void vscode.window.showWarningMessage(
          vscode.l10n.t("Haltd: no .haltd/project.yaml or .vscode/launch.json found in workspace"),
        );
        return;
      }
      const configs = parseHaltdConfigs(targetDoc);
      if (configs.length === 0) {
        void vscode.window.showWarningMessage(
          vscode.l10n.t('Haltd: no configuration with "type": "haltd" found in launch.json'),
        );
        return;
      }
      let chosenConfig = configs[0];
      if (configs.length > 1) {
        const picked = await vscode.window.showQuickPick(
          configs.map((cfg) => ({
            label: cfg.name,
            description: cfg.deviceValue
              ? vscode.l10n.t("current: {0}", cfg.deviceValue)
              : vscode.l10n.t("no device set"),
            cfg,
          })),
          { placeHolder: vscode.l10n.t("Select launch configuration to update") },
        );
        if (!picked) {
          return;
        }
        chosenConfig = picked.cfg;
      }

      const pickedDevice = await pickDeviceFromCatalog(catalog, onError);
      if (!pickedDevice) {
        return;
      }

      const edit = new vscode.WorkspaceEdit();
      if (chosenConfig.deviceValueRange) {
        edit.replace(targetDoc.uri, chosenConfig.deviceValueRange, pickedDevice.name);
      } else if (chosenConfig.typeLineRange) {
        const line = targetDoc.lineAt(chosenConfig.typeLineRange.end.line);
        const indentMatch = line.text.match(/^(\s*)/);
        const indent = indentMatch ? indentMatch[1] : "      ";
        if (!line.text.trimEnd().endsWith(",")) {
          edit.insert(targetDoc.uri, line.range.end, ",");
        }
        edit.insert(targetDoc.uri, line.range.end, `\n${indent}"device": "${pickedDevice.name}",`);
      } else {
        onError(new Error("cannot locate position to insert device"), "Select Device");
        return;
      }
      await vscode.workspace.applyEdit(edit);
      await vscode.window.showTextDocument(targetDoc);
      onDeviceSelected?.(pickedDevice);
    }),
  );
}

async function pickDeviceFromCatalog(
  catalog: DeviceCatalog,
  onError: (error: unknown, context: string) => void,
): Promise<DeviceEntry | undefined> {
  const devices = await catalog.list();
  if (devices.length === 0) {
    onError(new Error("device list is unavailable"), "Select Device");
    return undefined;
  }
  const ordered = [...devices].sort((a, b) => a.name.localeCompare(b.name));
  const pickedDevice = await vscode.window.showQuickPick(
    ordered.map((entry) => {
      const profile = profileOfEntry(entry);
      return {
        label: entry.name,
        description: `${entry.core} · ${formatKiB(entry.flashSize)} Flash · ${formatKiB(entry.ramSize)} RAM`,
        detail: [
          entry.sources?.join(", "),
          entry.familyName,
          profile ? vscode.l10n.t("Profile: devices/{0}.yaml", profile) : entry.manufacturer,
        ]
          .filter(Boolean)
          .join(" · "),
        entry,
      };
    }),
    {
      placeHolder: vscode.l10n.t("Select target device"),
      matchOnDescription: true,
      matchOnDetail: true,
    },
  );
  return pickedDevice?.entry;
}

async function findLaunchDocument(): Promise<vscode.TextDocument | undefined> {
  const active = vscode.window.activeTextEditor?.document;
  if (active && isLaunchJson(active)) {
    return active;
  }
  const folder = vscode.workspace.workspaceFolders?.[0];
  if (!folder) {
    return undefined;
  }
  const candidate = vscode.Uri.joinPath(folder.uri, ".vscode", "launch.json");
  if (!fs.existsSync(candidate.fsPath)) {
    return undefined;
  }
  return vscode.workspace.openTextDocument(candidate);
}
