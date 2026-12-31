import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import type { DiagnosticsManager } from "./errors";

const DEBUG_TYPE = "haltd";
const EXPECTED_FAILURES = ["No debugger available", "the target is running"];
const STATE_ICONS: Record<string, string> = {
  running: "play",
  ready: "circle-outline",
  blocked: "watch",
  suspended: "debug-pause",
  deleted: "trash",
};

function activeSession(): vscode.DebugSession | undefined {
  const s = vscode.debug.activeDebugSession;
  return s?.type === DEBUG_TYPE ? s : undefined;
}

async function fetchFor<T>(command: string, args?: object): Promise<T | undefined> {
  const session = activeSession();
  if (!session) return undefined;
  try {
    return (await session.customRequest(command, args)) as T;
  } catch (error) {
    if (EXPECTED_FAILURES.some((t) => String(error).includes(t))) return undefined;
    throw error;
  }
}

interface PeripheralInfo {
  kind: "peripheral";
  name: string;
  description: string;
  base: string;
}
interface FieldInfo {
  kind: "field";
  peripheral: string;
  register: string;
  name: string;
  description: string;
  bits: string;
  value: string | null;
  writable: boolean;
}
interface RegisterInfo {
  kind: "register";
  peripheral: string;
  name: string;
  description: string;
  address: string;
  value: string;
  known: boolean;
  sideEffects: boolean;
  writable: boolean;
  fields: FieldInfo[];
}
export type PeripheralNode = PeripheralInfo | RegisterInfo | FieldInfo;
type RawRegister = Omit<RegisterInfo, "kind" | "peripheral" | "fields"> & {
  fields: Omit<FieldInfo, "kind" | "peripheral" | "register">[];
};

export class PeripheralsView implements vscode.TreeDataProvider<PeripheralNode> {
  private readonly changed = new vscode.EventEmitter<PeripheralNode | undefined>();
  readonly onDidChangeTreeData = this.changed.event;
  private readonly forced = new Map<string, string>();
  constructor(private readonly client: DataClient) {}

  refresh(): void {
    this.changed.fire(undefined);
  }
  clear(): void {
    this.forced.clear();
    this.refresh();
  }

  private async loadRegisters(peripheral: string, force?: string): Promise<RegisterInfo[]> {
    const reply = await this.client.operatorCall<{ registers: RawRegister[] }>("svd.read", {
      peripheral,
      force,
    });
    return (reply?.registers ?? []).map((r) => ({
      ...r,
      kind: "register",
      peripheral,
      fields: r.fields.map((f) => ({ ...f, kind: "field", peripheral, register: r.name })),
    }));
  }

  async getChildren(node?: PeripheralNode): Promise<PeripheralNode[]> {
    if (!node) {
      if (!activeSession() || !this.client.connected || !this.client.hasOperator) return [];
      const reply = await this.client.operatorCall<{ peripherals: Omit<PeripheralInfo, "kind">[] }>(
        "svd.list",
      );
      return (reply?.peripherals ?? []).map((p) => ({ ...p, kind: "peripheral" }));
    }
    if (node.kind === "peripheral") {
      return (await this.loadRegisters(node.name)).map((r) => {
        const value = this.forced.get(`${node.name}.${r.name}`);
        return value !== undefined ? { ...r, value } : r;
      });
    }
    return node.kind === "register" ? node.fields : [];
  }

  getTreeItem(node: PeripheralNode): vscode.TreeItem {
    const collapsible =
      node.kind === "peripheral" ||
      (node.kind === "register" && node.known && node.fields.length > 0)
        ? vscode.TreeItemCollapsibleState.Collapsed
        : vscode.TreeItemCollapsibleState.None;
    const item = new vscode.TreeItem(node.name, collapsible);
    if (node.kind === "peripheral") {
      item.id = node.name;
      item.description = node.base;
      item.tooltip = node.description;
      item.contextValue = "peripheral";
    } else if (node.kind === "register") {
      item.id = `${node.peripheral}.${node.name}`;
      item.description = node.value;
      item.tooltip = `${node.address}\n${node.description}`;
      item.contextValue = `register${node.sideEffects ? "-sideEffects" : ""}${node.writable ? "-writable" : ""}`;
    } else {
      item.id = `${node.peripheral}.${node.register}.${node.name}`;
      item.description = `${node.value ?? ""}   ${node.bits}`;
      item.tooltip = node.description;
      item.contextValue = `field${node.writable ? "-writable" : ""}`;
    }
    return item;
  }

  async readRegister(node: RegisterInfo): Promise<void> {
    const fresh = (await this.loadRegisters(node.peripheral, node.name)).find(
      (r) => r.name === node.name,
    );
    if (fresh) {
      this.forced.set(`${node.peripheral}.${node.name}`, fresh.value);
      this.refresh();
    }
  }

  async write(node: RegisterInfo | FieldInfo): Promise<void> {
    const session = activeSession();
    if (!session) return;
    const value = await vscode.window.showInputBox({
      prompt: vscode.l10n.t("New value for {0}", node.name),
      value: (node.value ?? "").split(" ")[0],
    });
    if (value === undefined) return;
    await session.customRequest("haltd/peripheralWrite", {
      peripheral: node.peripheral,
      register: node.kind === "register" ? node.name : node.register,
      field: node.kind === "field" ? node.name : undefined,
      value,
    });
    this.refresh();
  }
}

interface TaskInfo {
  kind: "task";
  id: number;
  name: string;
  state: string;
  priority: number;
  stackFreeBytes: number;
}
interface FrameInfo {
  kind: "frame";
  task: number;
  index: number;
  name: string;
  line: number;
  source?: { path?: string };
}
export type TaskNode = TaskInfo | FrameInfo;

export class TasksView implements vscode.TreeDataProvider<TaskNode> {
  private readonly changed = new vscode.EventEmitter<TaskNode | undefined>();
  readonly onDidChangeTreeData = this.changed.event;
  refresh(): void {
    this.changed.fire(undefined);
  }

  async getChildren(node?: TaskNode): Promise<TaskNode[]> {
    if (!node) {
      const reply = await fetchFor<{ tasks: Omit<TaskInfo, "kind">[] }>("haltd/rtosTasks");
      return (reply?.tasks ?? []).map((t) => ({ ...t, kind: "task" }));
    }
    if (node.kind === "frame") return [];
    const reply = await fetchFor<{ stackFrames: Omit<FrameInfo, "kind" | "task" | "index">[] }>(
      "stackTrace",
      {
        threadId: node.id,
      },
    );
    return (reply?.stackFrames ?? []).map((f, index) => ({
      ...f,
      kind: "frame",
      task: node.id,
      index,
    }));
  }

  getTreeItem(node: TaskNode): vscode.TreeItem {
    if (node.kind === "task") {
      const item = new vscode.TreeItem(node.name, vscode.TreeItemCollapsibleState.Collapsed);
      item.id = `task-${node.id}`;
      item.description = `${node.state} · prio ${node.priority} · ${node.stackFreeBytes} B free`;
      item.iconPath = new vscode.ThemeIcon(STATE_ICONS[node.state] ?? "circle-outline");
      return item;
    }
    const item = new vscode.TreeItem(node.name, vscode.TreeItemCollapsibleState.None);
    item.id = `task-${node.task}-frame-${node.index}`;
    const p = node.source?.path;
    if (p && node.line > 0) {
      item.description = `${p.split(/[/\\]/).pop()}:${node.line}`;
      const line = Math.max(node.line - 1, 0);
      item.command = {
        command: "vscode.open",
        title: vscode.l10n.t("Open"),
        arguments: [vscode.Uri.file(p), { selection: new vscode.Range(line, 0, line, 0) }],
      };
    }
    return item;
  }
}

export async function showFault(
  fault: { summary: string; file?: string; line?: number },
  diagnostics: DiagnosticsManager,
): Promise<void> {
  diagnostics.recordFault(fault);
  const place = fault.file ? ` (${fault.file.split("/").pop()}:${fault.line})` : "";
  const detailsBtn = vscode.l10n.t("Details");
  if (
    (await vscode.window.showErrorMessage(`Haltd: ${fault.summary}${place}`, detailsBtn)) ===
    detailsBtn
  ) {
    diagnostics.outputChannel.show(true);
  }
}

export function describeCycles(event: {
  cycles: number;
  microseconds: number | null;
  wrapped: boolean;
}): string {
  const count = event.cycles.toLocaleString("en-US");
  const prefix = event.wrapped ? "wrapped, last " : "";
  if (event.microseconds === null) return `$(watch) ${prefix}${count} cyc`;
  const time =
    event.microseconds >= 1000
      ? `${(event.microseconds / 1000).toFixed(2)} ms`
      : `${event.microseconds.toFixed(1)} µs`;
  return `$(watch) ${prefix}${count} cyc · ${time}`;
}
