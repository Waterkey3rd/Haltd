import { useEffect, useRef, useState } from "preact/hooks";
import type { Client } from "../../client";
import { t } from "../../i18n";
import type { OperatorBinding } from "../../protocol";
import "./CodeView.css";

type State = { stopId: string | null; pc: string | null };
type Snapshot = { snapshotId: string; capturedNs: string; durationNs: string; atomic: false };
type Row = { address: string; instructionBytes?: string; instruction: string; symbol?: string };
type View = { source: "target" | "elf"; address: string; compare: boolean };
const initial: View = { source: "target", address: "", compare: false };

export default function CodeView({
  client,
  binding,
}: {
  client: Client;
  binding: OperatorBinding;
}) {
  const [state, setState] = useState<State | null>(null);
  const [view, setView] = useState(initial);
  const [input, setInput] = useState("");
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [rows, setRows] = useState<Row[]>([]);
  const [reference, setReference] = useState<Row[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const lock = useRef(false);
  const known = useRef<State | null>(null);
  const table = useRef<HTMLDivElement>(null);

  async function refresh(next: View, kind?: "into" | "out" | "over", poll = false) {
    if (lock.current) return;
    lock.current = true;
    if (!poll) setBusy(true);
    try {
      if (kind)
        await client.call("debug.step", { ...binding, kind, stopId: known.current?.stopId });
      const status = await client.call<State & { unchanged?: boolean }>("debug.status", {
        ...binding,
        knownStopId: poll ? known.current?.stopId : undefined,
      });
      if (status.unchanged) return;
      setBusy(true);
      setError("");
      known.current = status;
      setState(status);
      setView(next);
      setRows([]);
      setReference([]);
      setSnapshot(null);
      const memoryReference = next.address || status.pc;
      const runningFlash = !status.stopId && next.source === "target";
      if (!memoryReference || (runningFlash && poll)) return;
      const read = async (source: View["source"] | "snapshot") => {
        const page = await client.call<{ instructions: Row[] } & Partial<Snapshot>>(
          "disassembly.window",
          {
            ...binding,
            source,
            memoryReference,
            stopId: status.stopId,
            instructionCount: 48,
          },
        );
        if (
          source === "snapshot" &&
          page.atomic === false &&
          page.snapshotId &&
          page.capturedNs &&
          page.durationNs
        ) {
          setSnapshot({
            snapshotId: page.snapshotId,
            capturedNs: page.capturedNs,
            durationNs: page.durationNs,
            atomic: false,
          });
        }
        return page.instructions.filter((row) => row.instructionBytes);
      };
      setRows(await read(runningFlash ? "snapshot" : next.source));
      if (table.current) table.current.scrollTop = 0;
      if (next.compare && next.source === "target") setReference(await read("elf"));
    } catch (err) {
      setError(String(err));
      if (kind) {
        setSnapshot(null);
        known.current = null;
        setState(null);
        setRows([]);
      }
    } finally {
      lock.current = false;
      setBusy(false);
    }
  }

  useEffect(() => {
    void refresh(initial);
  }, []);
  useEffect(() => {
    const id = window.setInterval(() => {
      if (!document.hidden) void refresh(view, undefined, true);
    }, 900);
    return () => window.clearInterval(id);
  }, [view]);
  const go = (address: string) => {
    setInput(address);
    void refresh({ ...view, address });
  };
  const last = rows.at(-1);
  const after = last ? Number(last.address) + (last.instructionBytes?.split(" ").length ?? 0) : 0;
  const compare = view.source === "target" && view.compare;
  const elf = new Map(reference.map((r) => [r.address, r]));
  return (
    <div class="code-view">
      <form
        class="ui-row"
        onSubmit={(e) => {
          e.preventDefault();
          go(input.trim());
        }}
      >
        <select
          aria-label={t("asm.title")}
          disabled={busy}
          value={view.source}
          onChange={(e) =>
            void refresh({ ...view, source: e.currentTarget.value === "elf" ? "elf" : "target" })
          }
        >
          <option value="target">{t("asm.target")}</option>
          <option value="elf">ELF</option>
        </select>
        <input
          class="mono"
          aria-label={t("asm.address")}
          placeholder={t("asm.address")}
          value={input}
          onInput={(e) => setInput(e.currentTarget.value)}
        />
        <button type="submit" class="mini-btn" disabled={busy}>
          {t(state && !state.stopId && view.source === "target" ? "asm.snapshot" : "op.refresh")}
        </button>
        <button type="button" class="mini-btn" disabled={busy || !state?.pc} onClick={() => go("")}>
          PC
        </button>
        <button
          type="button"
          class="mini-btn"
          disabled={busy || !after || after > 0xffffffff}
          onClick={() => go(`0x${after.toString(16)}`)}
        >
          {t("asm.next")}
        </button>
        {view.source === "target" && (
          <label>
            <input
              type="checkbox"
              disabled={busy}
              checked={view.compare}
              onChange={(e) => void refresh({ ...view, compare: e.currentTarget.checked })}
            />
            {t("asm.compare")}
          </label>
        )}
        <span class="spacer" />
        {state && (
          <span class="muted">
            {state.stopId ? `${t("asm.pause")} #${state.stopId}` : t("asm.running")}
          </span>
        )}
        {(["into", "over", "out"] as const).map((kind) => (
          <button
            key={kind}
            type="button"
            class="mini-btn"
            disabled={busy || !state?.stopId}
            onClick={() => {
              setInput("");
              void refresh(initial, kind);
            }}
          >
            {t(`asm.${kind}`)}
          </button>
        ))}
      </form>
      {snapshot && (
        <div class="mono muted">
          {t("asm.timing", {
            id: snapshot.snapshotId,
            time: snapshot.capturedNs,
            ms: (Number(snapshot.durationNs) / 1e6).toFixed(2),
          })}
        </div>
      )}
      {error && <div role="alert">{error}</div>}
      {!busy && !error && !rows.length && <div class="drawer-empty">{t("asm.wait")}</div>}
      <div class="code-lines mono" ref={table} aria-busy={busy}>
        {rows.map((row, i) => {
          const current = state?.pc === row.address;
          const original = elf.get(row.address)?.instructionBytes;
          return (
            <div key={row.address} aria-current={current}>
              <span>{current ? "▶" : ""}</span>
              <span>{row.address}</span>
              <span class="muted">{row.instructionBytes}</span>
              {compare && (
                <span class={original === row.instructionBytes ? "muted" : "changed"}>
                  ELF {original ?? "—"}
                </span>
              )}
              <span>{row.instruction}</span>
              <span class="muted">{rows[i - 1]?.symbol !== row.symbol ? row.symbol : ""}</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
