// Snapshots skip collapsed branches; rate changes still reach cached children.
export function visitWatchTree<T extends { expanded: boolean }>(
  roots: readonly number[],
  nodes: ReadonlyMap<number, T>,
  children: ReadonlyMap<number, readonly number[]>,
  scope: "visible" | "all",
  visit: (node: T) => void,
): void {
  const walk = (id: number) => {
    const node = nodes.get(id);
    if (!node) return;
    visit(node);
    if (scope === "all" || node.expanded) {
      for (const child of children.get(id) ?? []) walk(child);
    }
  };
  for (const root of roots) walk(root);
}

// Retain the parent. Each host owns its node and any associated metadata.
export function forgetDescendants(
  id: number,
  children: Map<number, number[]>,
  remove: (id: number) => void,
): void {
  for (const child of children.get(id) ?? []) {
    forgetDescendants(child, children, remove);
    remove(child);
  }
  children.delete(id);
}

// A drag may have started on an older snapshot. Never lose new roots or promote children.
export function reorderWatchRoots(
  current: readonly number[],
  requested: readonly number[],
): number[] {
  const remaining = new Set(current);
  return [...requested.filter((id) => remaining.delete(id)), ...remaining];
}
