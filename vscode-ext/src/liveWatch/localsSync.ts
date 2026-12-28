import * as vscode from "vscode";
import type { DataClient } from "../dataClient";
import type { OfflineSymbolResolver } from "../offlineSymbols";
import { buildLocalPinExpression } from "../offlineSymbolsCore";
import type {
  TargetRunState,
  WatchFormat,
  WatchRowKind,
  WatchRowNode,
} from "../shared/liveWatchProtocol";
import {
  type CachedStackFrame,
  type DapScope,
  type DapStackFrame,
  type DapThread,
  type DapVariable,
  DEBUG_TYPE,
  formatFrameLabel,
  type InternalNode,
  LOCALS_GROUP_ID,
  LOCALS_MAX_REEXPAND_DEPTH,
  LOCALS_STOP_FALLBACK_MS,
  type LocalNodeMeta,
} from "./types";

export interface LocalsHost {
  readonly client: DataClient;
  readonly offlineSymbols?: OfflineSymbolResolver;
  readonly formats: Map<string, WatchFormat>;
  getRunState(): TargetRunState;
  toRow(node: InternalNode, now: number, rowKind?: WatchRowKind, stale?: boolean): WatchRowNode;
  sendSnapshot(): void;
  addWatch(expr: string, reveal?: boolean): Promise<WatchRowNode>;
}

export class LiveWatchLocalsManager implements vscode.Disposable {
  private localsGroup: InternalNode | null = null;
  private readonly localsNodes = new Map<number, InternalNode>();
  private readonly localsChildren = new Map<number, number[]>();
  private readonly localsMeta = new Map<number, LocalNodeMeta>();
  private readonly localsPrevValues = new Map<string, string>();
  private readonly localsChangedThisStop = new Set<string>();
  private readonly localsVisitedFramesThisStop = new Set<string>();
  private readonly localsExpandedKeys = new Set<string>(["__locals_group__"]);
  private readonly dapFramesById = new Map<number, CachedStackFrame>();
  private localsStale = false;
  private localsEpoch = 0;
  private localsFrameKey = "";
  private nextLocalId = LOCALS_GROUP_ID - 1;
  private pendingStopLocalsTimer: NodeJS.Timeout | undefined;

  constructor(private readonly host: LocalsHost) {}

  getNode(id: number): InternalNode | undefined {
    return this.localsNodes.get(id);
  }

  isStale(): boolean {
    return this.localsStale;
  }

  appendOrderedRows(out: WatchRowNode[], now: number): void {
    if (!this.localsGroup) {
      return;
    }
    out.push(this.host.toRow(this.localsGroup, now, "localsGroup", this.localsStale));
    if (this.localsGroup.expanded) {
      const visitLocal = (id: number) => {
        const node = this.localsNodes.get(id);
        if (!node) {
          return;
        }
        out.push(this.host.toRow(node, now, "local", this.localsStale));
        if (node.expanded) {
          for (const childId of this.localsChildren.get(id) ?? []) {
            visitLocal(childId);
          }
        }
      };
      for (const topLocalId of this.localsChildren.get(LOCALS_GROUP_ID) ?? []) {
        visitLocal(topLocalId);
      }
    }
  }

  cancelPendingStopTimer(): void {
    if (this.pendingStopLocalsTimer) {
      clearTimeout(this.pendingStopLocalsTimer);
      this.pendingStopLocalsTimer = undefined;
    }
  }

  onRunning(): boolean {
    this.localsEpoch++;
    for (const node of this.localsNodes.values()) {
      node.changedOnStop = false;
    }
    const hadLocals = this.localsGroup !== null;
    if (hadLocals) {
      this.localsStale = true;
    }
    return hadLocals;
  }

  recordStackFrames(frames: unknown): void {
    if (!Array.isArray(frames)) {
      return;
    }
    for (let i = 0; i < frames.length; i++) {
      const f = frames[i] as Partial<DapStackFrame> | undefined;
      if (f && typeof f.id === "number" && typeof f.name === "string") {
        this.dapFramesById.set(f.id, { id: f.id, name: f.name, index: i });
      }
    }
  }

  onTargetStopped(session?: vscode.DebugSession): void {
    this.localsEpoch++;
    this.localsStale = true;
    this.localsVisitedFramesThisStop.clear();
    this.localsChangedThisStop.clear();
    this.dapFramesById.clear();
    this.cancelPendingStopTimer();
    const targetSession =
      session ??
      (vscode.debug.activeDebugSession?.type === DEBUG_TYPE
        ? vscode.debug.activeDebugSession
        : undefined);
    if (!targetSession) {
      return;
    }
    this.pendingStopLocalsTimer = setTimeout(() => {
      this.pendingStopLocalsTimer = undefined;
      if (this.host.getRunState() === "halted") {
        void this.refreshLocals(targetSession, vscode.debug.activeStackItem);
      }
    }, LOCALS_STOP_FALLBACK_MS);
  }

  clear(): void {
    this.localsEpoch++;
    this.cancelPendingStopTimer();
    this.localsGroup = null;
    this.localsNodes.clear();
    this.localsChildren.clear();
    this.localsMeta.clear();
    this.localsPrevValues.clear();
    this.localsChangedThisStop.clear();
    this.localsVisitedFramesThisStop.clear();
    this.dapFramesById.clear();
    this.localsStale = false;
    this.localsFrameKey = "";
  }

  async refreshLocals(
    session: vscode.DebugSession,
    stackItem?: vscode.DebugStackFrame | vscode.DebugThread,
  ): Promise<void> {
    this.cancelPendingStopTimer();
    if (session.type !== DEBUG_TYPE || this.host.getRunState() !== "halted") {
      return;
    }
    const epoch = ++this.localsEpoch;

    let frameId: number | undefined;
    let frameIndex = 0;
    let frameName = "unknown";

    try {
      if (stackItem instanceof vscode.DebugStackFrame) {
        frameId = stackItem.frameId;
        const cached = this.dapFramesById.get(frameId);
        if (cached) {
          frameIndex = cached.index;
          frameName = cached.name;
        }
      } else {
        let threadId: number | undefined = stackItem?.threadId;
        if (threadId === undefined) {
          const threadsReply = (await session.customRequest("threads")) as {
            threads?: DapThread[];
          };
          threadId = threadsReply.threads?.[0]?.id;
        }
        if (
          epoch !== this.localsEpoch ||
          this.host.getRunState() !== "halted" ||
          threadId === undefined
        ) {
          return;
        }
        const stReply = (await session.customRequest("stackTrace", {
          threadId,
          startFrame: 0,
          levels: 1,
        })) as { stackFrames?: DapStackFrame[] };
        if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") return;
        const top = stReply.stackFrames?.[0];
        if (!top) {
          this.localsGroup = null;
          this.localsNodes.clear();
          this.localsChildren.clear();
          this.localsMeta.clear();
          this.host.sendSnapshot();
          return;
        }
        frameId = top.id;
        frameIndex = 0;
        frameName = top.name;
        this.dapFramesById.set(top.id, { id: top.id, name: top.name, index: 0 });
      }

      if (
        epoch !== this.localsEpoch ||
        this.host.getRunState() !== "halted" ||
        frameId === undefined
      ) {
        return;
      }

      const scopesReply = (await session.customRequest("scopes", { frameId })) as {
        scopes?: DapScope[];
      };
      if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") {
        return;
      }

      const localsScope =
        scopesReply.scopes?.find((s) => s.name === "Locals" || s.presentationHint === "locals") ??
        scopesReply.scopes?.find((s) => !s.expensive && s.variablesReference > 0);

      const frameKey = `${frameIndex}:${frameName}`;
      this.localsFrameKey = frameKey;
      const firstVisitThisStop = !this.localsVisitedFramesThisStop.has(frameKey);

      this.localsNodes.clear();
      this.localsChildren.clear();
      this.localsMeta.clear();
      this.nextLocalId = LOCALS_GROUP_ID - 1;

      this.localsGroup = {
        info: {
          id: LOCALS_GROUP_ID,
          parent: null,
          name: formatFrameLabel(frameIndex, frameName),
          expr: "__locals_group__",
          type: "",
          expandable: Boolean(localsScope && localsScope.variablesReference > 0),
          writable: false,
          rateHz: 0,
          value: "",
          error: null,
          plottable: false,
          address: null,
          bitRange: null,
          size: null,
          rawHex: null,
          scalarKind: null,
        },
        key: "__locals_group__",
        depth: 0,
        expanded: this.localsExpandedKeys.has("__locals_group__"),
        format: "default",
        prevValue: null,
        prevRawHex: null,
        lastChangedAtMs: null,
        changedOnStop: false,
      };

      if (localsScope && localsScope.variablesReference > 0) {
        const varsReply = (await session.customRequest("variables", {
          variablesReference: localsScope.variablesReference,
        })) as { variables?: DapVariable[] };
        if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") {
          return;
        }
        const topIds = await this.buildLocalNodes(
          session,
          frameId,
          frameKey,
          firstVisitThisStop,
          LOCALS_GROUP_ID,
          "__local__",
          1,
          localsScope.variablesReference,
          varsReply.variables ?? [],
          epoch,
        );
        if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") {
          return;
        }
        this.localsChildren.set(LOCALS_GROUP_ID, topIds);
      }

      this.localsVisitedFramesThisStop.add(frameKey);
      this.localsStale = false;
      this.host.sendSnapshot();
    } catch {
      // Target likely resumed or disconnected mid-request; keep last snapshot intact.
    }
  }

  private async buildLocalNodes(
    session: vscode.DebugSession,
    frameId: number,
    frameKey: string,
    firstVisitThisStop: boolean,
    parentId: number,
    parentKey: string,
    depth: number,
    parentVarsRef: number,
    vars: DapVariable[],
    epoch: number,
  ): Promise<number[]> {
    const ids: number[] = [];
    for (const v of vars) {
      const id = this.nextLocalId--;
      const key = `${parentKey}/${v.name}`;
      const histKey = `${frameKey}:${key}`;
      const varsRef = v.variablesReference ?? 0;
      const expandable = varsRef > 0;
      const writable = !expandable && (Boolean(v.haltdScalarKind) || Boolean(v.memoryReference));

      let changedOnStop = false;
      if (firstVisitThisStop) {
        const prev = this.localsPrevValues.get(histKey);
        changedOnStop = prev !== undefined && prev !== v.value;
        this.localsPrevValues.set(histKey, v.value);
        if (changedOnStop) {
          this.localsChangedThisStop.add(histKey);
        }
      } else {
        changedOnStop = this.localsChangedThisStop.has(histKey);
      }

      const node: InternalNode = {
        info: {
          id,
          parent: parentId,
          name: v.name,
          expr: v.evaluateName ?? v.name,
          type: v.type ?? "",
          expandable,
          writable,
          rateHz: 0,
          value: v.value,
          error: null,
          plottable: false,
          address: v.memoryReference ?? null,
          bitRange: v.haltdBitRange ?? null,
          size: v.haltdSize ?? null,
          rawHex: v.haltdRawHex ?? null,
          scalarKind: v.haltdScalarKind ?? null,
        },
        key,
        depth,
        expanded: false,
        format: this.host.formats.get(key) ?? "default",
        prevValue: null,
        prevRawHex: null,
        lastChangedAtMs: null,
        changedOnStop,
      };
      this.localsNodes.set(id, node);
      this.localsMeta.set(id, {
        variablesReference: varsRef,
        parentVariablesReference: parentVarsRef,
        memoryReference: v.memoryReference ?? null,
        evaluateName: v.evaluateName ?? null,
        frameId,
      });
      ids.push(id);

      if (expandable && this.localsExpandedKeys.has(key) && depth < LOCALS_MAX_REEXPAND_DEPTH) {
        try {
          const nested = (await session.customRequest("variables", {
            variablesReference: varsRef,
          })) as { variables?: DapVariable[] };
          if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") {
            return ids;
          }
          node.expanded = true;
          const childIds = await this.buildLocalNodes(
            session,
            frameId,
            frameKey,
            firstVisitThisStop,
            id,
            key,
            depth + 1,
            varsRef,
            nested.variables ?? [],
            epoch,
          );
          if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") return ids;
          this.localsChildren.set(id, childIds);
        } catch {
          node.expanded = false;
        }
      }
    }
    return ids;
  }

  async expand(id: number): Promise<void> {
    if (id === LOCALS_GROUP_ID) {
      if (!this.localsGroup) {
        return;
      }
      this.localsGroup.expanded = true;
      this.localsExpandedKeys.add("__locals_group__");
      this.host.sendSnapshot();
      return;
    }
    const node = this.localsNodes.get(id);
    const meta = this.localsMeta.get(id);
    const session = vscode.debug.activeDebugSession;
    if (!node || !meta || meta.variablesReference <= 0 || !session || session.type !== DEBUG_TYPE) {
      return;
    }
    const epoch = this.localsEpoch;
    const reply = (await session.customRequest("variables", {
      variablesReference: meta.variablesReference,
    })) as { variables?: DapVariable[] };
    if (epoch !== this.localsEpoch) {
      return;
    }
    this.forgetLocalDescendants(id);
    node.expanded = true;
    this.localsExpandedKeys.add(node.key);
    const childIds = await this.buildLocalNodes(
      session,
      meta.frameId,
      this.localsFrameKey,
      false,
      id,
      node.key,
      node.depth + 1,
      meta.variablesReference,
      reply.variables ?? [],
      epoch,
    );
    if (epoch !== this.localsEpoch || this.host.getRunState() !== "halted") return;
    this.localsChildren.set(id, childIds);
    this.host.sendSnapshot();
  }

  private forgetLocalDescendants(id: number): void {
    for (const childId of this.localsChildren.get(id) ?? []) {
      this.forgetLocalDescendants(childId);
      this.localsNodes.delete(childId);
      this.localsMeta.delete(childId);
    }
    this.localsChildren.delete(id);
  }

  collapse(id: number): void {
    if (id === LOCALS_GROUP_ID) {
      if (!this.localsGroup) {
        return;
      }
      this.localsGroup.expanded = false;
      this.localsExpandedKeys.delete("__locals_group__");
      this.host.sendSnapshot();
      return;
    }
    const node = this.localsNodes.get(id);
    if (!node) {
      return;
    }
    node.expanded = false;
    this.localsExpandedKeys.delete(node.key);
    this.forgetLocalDescendants(id);
    this.host.sendSnapshot();
  }

  async write(id: number, value: string): Promise<void> {
    const node = this.localsNodes.get(id);
    const meta = this.localsMeta.get(id);
    const session = vscode.debug.activeDebugSession;
    if (!node || !meta || meta.parentVariablesReference <= 0) {
      throw new Error("Local variable is read-only");
    }
    if (!session || session.type !== DEBUG_TYPE || this.host.getRunState() !== "halted") {
      throw new Error("Target must be halted to modify a local variable");
    }
    await session.customRequest("setVariable", {
      variablesReference: meta.parentVariablesReference,
      name: node.info.name,
      value,
    });
    await this.refreshLocals(session, vscode.debug.activeStackItem);
  }

  async pin(id: number): Promise<void> {
    const node = this.localsNodes.get(id);
    const meta = this.localsMeta.get(id);
    if (!node) {
      return;
    }
    const memRef = meta?.memoryReference ?? node.info.address;
    const candidate = (meta?.evaluateName ?? node.info.name).trim();
    let resolvedStatic: string | null = null;

    if (candidate && memRef && !/[()\s]/.test(candidate)) {
      const memNum = Number.parseInt(memRef, 16);
      const workspace = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
      if (this.host.client.connected) {
        const res = await this.host.client
          .call<{ resolved: string; matched: boolean; address: string | null }>("symbols.resolve", {
            candidates: [candidate],
            ...(workspace ? { workspace } : {}),
          })
          .catch(() => undefined);
        if (res?.matched && res.address && Number.parseInt(res.address, 16) === memNum) {
          resolvedStatic = res.resolved;
        }
      } else if (this.host.offlineSymbols) {
        const res = await this.host.offlineSymbols.resolve([candidate]);
        if (res?.matched && res.address && Number.parseInt(res.address, 16) === memNum) {
          resolvedStatic = res.resolved;
        }
      }
    }

    const pin = buildLocalPinExpression({
      name: node.info.name,
      evaluateName: meta?.evaluateName,
      type: node.info.type,
      memoryReference: memRef,
      resolvedStatic,
    });
    if (!pin) {
      throw new Error(`Cannot pin '${node.info.name}': local has no target memory address`);
    }

    await this.host.addWatch(pin.expr, true);
    if (pin.warning) {
      void vscode.window.showWarningMessage(`Haltd: ${pin.warning}`);
    }
  }

  dispose(): void {
    this.cancelPendingStopTimer();
  }
}
