import { OfflineSymbolError, type OfflineSymbolResolver } from "../offlineSymbols";
import type { InspectNode } from "../offlineSymbolsCore";
import type { WatchFormat } from "../shared/liveWatchProtocol";
import { type InternalNode, LOCALS_MAX_REEXPAND_DEPTH } from "./types";

export interface OfflineTreeContext {
  readonly offlineSymbols?: OfflineSymbolResolver;
  readonly nodes: Map<number, InternalNode>;
  readonly children: Map<number, number[]>;
  readonly expandedKeys: Set<string>;
  readonly formats: Map<string, WatchFormat>;
  getRootIds(): number[];
  addRootId(id: number): void;
  isTargetLive(): boolean;
  forgetDescendants(id: number): void;
  sendSnapshot(): void;
}

export class OfflineTreeManager {
  private nextOfflineId = -1;
  private offlineRefreshQueue: Promise<void> = Promise.resolve();

  constructor(private readonly ctx: OfflineTreeContext) {}

  createOfflineRoot(expr: string, rateHz: number): InternalNode {
    const id = this.nextOfflineId--;
    const node: InternalNode = {
      info: {
        id,
        parent: null,
        name: expr,
        expr,
        type: "",
        expandable: false,
        writable: false,
        rateHz,
        value: "—",
        error: this.ctx.offlineSymbols ? null : "Not connected to debug session",
        plottable: false,
        address: null,
        bitRange: null,
        size: null,
        rawHex: null,
        scalarKind: null,
      },
      key: expr,
      depth: 0,
      expanded: false,
      format: this.ctx.formats.get(expr) ?? "default",
      prevValue: null,
      prevRawHex: null,
      lastChangedAtMs: null,
      changedOnStop: false,
    };
    this.ctx.nodes.set(id, node);
    this.ctx.addRootId(id);
    return node;
  }

  private applyInspectToNode(
    node: InternalNode,
    inspected: InspectNode,
    resetValue: boolean,
  ): void {
    node.info.name = node.info.parent === null ? node.info.expr : inspected.name;
    node.info.expr = inspected.expr;
    node.info.type = inspected.type;
    node.info.address = inspected.address;
    node.info.size = inspected.size;
    node.info.bitRange = inspected.bitRange;
    node.info.scalarKind = inspected.scalarKind;
    node.info.expandable = inspected.expandable;
    node.info.plottable = inspected.plottable;
    node.info.writable = false;
    if (resetValue || node.info.id < 0) {
      node.info.value = "—";
      node.info.rawHex = null;
    }
    node.info.error = inspected.derefRequiresTarget
      ? "Requires live target to dereference pointer"
      : null;
  }

  private createOfflineChild(
    parentId: number,
    parentKey: string,
    parentDepth: number,
    parentRate: number,
    child: InspectNode,
  ): InternalNode {
    const id = this.nextOfflineId--;
    const key = `${parentKey}/${child.name}`;
    const node: InternalNode = {
      info: {
        id,
        parent: parentId,
        name: child.name,
        expr: child.expr,
        type: child.type,
        expandable: child.expandable,
        writable: false,
        rateHz: parentRate,
        value: "—",
        error: child.derefRequiresTarget ? "Requires live target to dereference pointer" : null,
        plottable: child.plottable,
        address: child.address,
        bitRange: child.bitRange,
        size: child.size,
        rawHex: null,
        scalarKind: child.scalarKind,
      },
      key,
      depth: parentDepth + 1,
      expanded: false,
      format: this.ctx.formats.get(key) ?? "default",
      prevValue: null,
      prevRawHex: null,
      lastChangedAtMs: null,
      changedOnStop: false,
    };
    this.ctx.nodes.set(id, node);
    return node;
  }

  async inspectOfflineSubtree(
    node: InternalNode,
    resetValue: boolean,
    expandDepth = 0,
  ): Promise<void> {
    if (!this.ctx.offlineSymbols || this.ctx.isTargetLive()) {
      return;
    }
    try {
      const reply = await this.ctx.offlineSymbols.inspect(node.info.expr, 1);
      if (this.ctx.isTargetLive() || !this.ctx.nodes.has(node.info.id)) {
        return;
      }
      this.applyInspectToNode(node, reply.node, resetValue);
      if (
        node.info.expandable &&
        this.ctx.expandedKeys.has(node.key) &&
        expandDepth < LOCALS_MAX_REEXPAND_DEPTH
      ) {
        this.ctx.forgetDescendants(node.info.id);
        node.expanded = true;
        const childIds: number[] = [];
        for (const member of reply.node.children) {
          const child = this.createOfflineChild(
            node.info.id,
            node.key,
            node.depth,
            node.info.rateHz,
            member,
          );
          childIds.push(child.info.id);
          if (child.info.expandable && this.ctx.expandedKeys.has(child.key)) {
            await this.inspectOfflineSubtree(child, resetValue, expandDepth + 1);
          }
        }
        this.ctx.children.set(node.info.id, childIds);
      } else if (!node.info.expandable) {
        this.ctx.forgetDescendants(node.info.id);
        node.expanded = false;
      }
    } catch (error) {
      if (this.ctx.isTargetLive() || !this.ctx.nodes.has(node.info.id)) {
        return;
      }
      this.ctx.forgetDescendants(node.info.id);
      node.expanded = false;
      node.info.type = "";
      node.info.address = null;
      node.info.size = null;
      node.info.bitRange = null;
      node.info.scalarKind = null;
      node.info.expandable = false;
      node.info.plottable = false;
      if (resetValue || node.info.id < 0) {
        node.info.value = "—";
        node.info.rawHex = null;
      }
      node.info.error =
        error instanceof OfflineSymbolError
          ? error.message
          : error instanceof Error
            ? error.message
            : "Offline symbol inspection failed";
    }
  }

  async refreshOfflineNodes(invalidate = false): Promise<void> {
    if (!this.ctx.offlineSymbols || this.ctx.isTargetLive()) {
      return;
    }
    this.offlineRefreshQueue = this.offlineRefreshQueue.then(async () => {
      if (!this.ctx.offlineSymbols || this.ctx.isTargetLive()) {
        return;
      }
      if (invalidate) {
        this.ctx.offlineSymbols.invalidateCache();
      }
      for (const rootId of [...this.ctx.getRootIds()]) {
        const node = this.ctx.nodes.get(rootId);
        if (!node) {
          continue;
        }
        await this.inspectOfflineSubtree(node, invalidate);
      }
      if (!this.ctx.isTargetLive()) {
        this.ctx.sendSnapshot();
      }
    });
    await this.offlineRefreshQueue;
  }
}
