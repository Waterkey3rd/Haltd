/**
 * Built-in Approvals & Message Queue inspector extension.
 * Pending requests are live, session-bound, and actionable only over a paired
 * `operator.pair` WebSocket; history is read-only (in-memory ring + localStorage).
 */

import { useEffect, useRef, useState } from "preact/hooks";
import { t } from "../../i18n";
import { operator, pairedFor } from "../../operator";
import type { BrokerMessagesReply, BrokerStatus } from "../../protocol";
import { l } from "../analysis/modalKit";
import type { TimelineStore } from "../store";
import {
  brokerSnapshot,
  clearCachedHistory,
  formatOutcomeSummary,
  loadCachedHistory,
  type MessageFilter,
  matchesMessageFilter,
  mergeMessages,
  parseTuneBounds,
  pendingCount,
  saveCachedHistory,
  updateBrokerSnapshot,
} from "./approvalsModel";

const FILTERS: ReadonlyArray<[MessageFilter, string, string]> = [
  ["all", "All", "全部"],
  ["control", "Control", "控制"],
  ["param", "Params", "参数"],
  ["tool", "Tools", "工具"],
  ["denied", "Denied/Busy", "拒绝/忙"],
];

export function registerApprovals(store: TimelineStore): () => void {
  return store.registry.registerExtension({
    id: "haltd.approvals",
    inspectorTabs: [
      {
        id: "approvals",
        order: 18,
        tall: true,
        title: () => l("Approvals", "审批"),
        tooltip: () =>
          l(
            "Pending control/parameter/tool approvals and message history",
            "待审批控制/参数/工具请求与消息历史",
          ),
        badge: () => pendingCount.value || null,
        render: () => (
          <ApprovalsPane store={store} open={store.activeDrawer.value === "approvals"} />
        ),
      },
    ],
    commands: [
      {
        id: "open-approvals",
        group: () => l("View", "视图"),
        label: () => l("Open Approvals & Message Queue", "打开审批与消息队列"),
        keywords: "approvals queue grant tool messages 审批 消息 授权",
        run: () => store.openDrawer("approvals"),
      },
    ],
  });
}

function ParamCard({
  proposal,
  canAct,
  busy,
  onDecide,
}: {
  proposal: NonNullable<BrokerStatus["pendingParams"]>[number];
  canAct: boolean;
  busy: boolean;
  onDecide: (args: Record<string, unknown>) => Promise<void>;
}) {
  const initVal = String(proposal.value);
  const [minRaw, setMinRaw] = useState(initVal);
  const [maxRaw, setMaxRaw] = useState(initVal);
  const [intervalRaw, setIntervalRaw] = useState("250");
  const [ttlRaw, setTtlRaw] = useState("30");
  const bounds = parseTuneBounds(minRaw, maxRaw, intervalRaw, ttlRaw, proposal.value);
  const typeLabel = proposal.typeName || `bytes:${proposal.sizeBytes}`;

  return (
    <div
      class="ui-col"
      style="padding:8px;border:1px solid var(--border);border-radius:6px;gap:6px"
    >
      <div class="ui-row" style="gap:6px;flex-wrap:wrap">
        <strong class="mono">{proposal.symbol}</strong>
        <span class="muted mono">{typeLabel}</span>
        <span class="muted mono">{proposal.addr}</span>
        <span class="spacer" />
        <span class="mono">→ {proposal.value}</span>
      </div>
      <div class="muted" style="font-size:11px">
        {l(
          `Ticket #${proposal.ticket} from ${proposal.granteeId} (granting does not write)`,
          `工单 #${proposal.ticket} 来自 ${proposal.granteeId}（授权本身不会写入）`,
        )}
      </div>
      <div class="ui-row" style="gap:6px;flex-wrap:wrap;font-size:11.5px">
        <label class="ui-row" style="gap:4px">
          <span class="muted">min</span>
          <input
            type="text"
            class="mono"
            style="width:68px"
            value={minRaw}
            onInput={(e) => setMinRaw(e.currentTarget.value)}
          />
        </label>
        <label class="ui-row" style="gap:4px">
          <span class="muted">max</span>
          <input
            type="text"
            class="mono"
            style="width:68px"
            value={maxRaw}
            onInput={(e) => setMaxRaw(e.currentTarget.value)}
          />
        </label>
        <label class="ui-row" style="gap:4px">
          <span class="muted">ms</span>
          <input
            type="text"
            class="mono"
            style="width:52px"
            value={intervalRaw}
            onInput={(e) => setIntervalRaw(e.currentTarget.value)}
          />
        </label>
        <label class="ui-row" style="gap:4px">
          <span class="muted">TTL(s)</span>
          <input
            type="text"
            class="mono"
            style="width:52px"
            value={ttlRaw}
            onInput={(e) => setTtlRaw(e.currentTarget.value)}
          />
        </label>
        <span class="spacer" />
        <button
          type="button"
          class="mini-btn btn-primary"
          disabled={!canAct || busy || !bounds}
          onClick={() =>
            bounds && void onDecide({ ticket: proposal.ticket, approve: true, ...bounds })
          }
        >
          {l("Grant", "授权")}
        </button>
        <button
          type="button"
          class="mini-btn"
          disabled={!canAct || busy}
          onClick={() => void onDecide({ ticket: proposal.ticket, approve: false })}
        >
          {l("Deny", "拒绝")}
        </button>
      </div>
      {!bounds && (
        <div class="muted" style="font-size:11px;color:var(--warn, #e0a020)">
          {l(
            "Bounds must include the requested value with positive ms and TTL.",
            "范围必须包含请求值，且间隔与有效期需大于 0。",
          )}
        </div>
      )}
    </div>
  );
}

function ApprovalsPane({ store, open }: { store: TimelineStore; open: boolean }) {
  const snapshot = brokerSnapshot.value;
  const creds = snapshot ? pairedFor(snapshot) : undefined;
  const canAct = Boolean(creds && snapshot?.phaseDetail.kind === "idle");
  const [history, setHistory] = useState(() => loadCachedHistory());
  const [filter, setFilter] = useState<MessageFilter>("all");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const lastSeqRef = useRef<{ key: string; seq: number }>({ key: "", seq: 0 });

  useEffect(() => {
    if (!open) return;
    let alive = true;
    const poll = async () => {
      try {
        const status = await store.client.call<BrokerStatus>("broker.status");
        if (!alive) return;
        updateBrokerSnapshot(status);
        const sessKey = `${status.sessionId}:${status.generation}`;
        const sinceSeq = lastSeqRef.current.key === sessKey ? lastSeqRef.current.seq : 0;
        const reply = await store.client.call<BrokerMessagesReply>("broker.messages", {
          sinceSeq,
          limit: 100,
        });
        if (!alive) return;
        lastSeqRef.current = { key: sessKey, seq: reply.latestSeq };
        if (reply.messages.length > 0) {
          setHistory((prev) => {
            const next = mergeMessages(prev, reply.messages);
            saveCachedHistory(next);
            return next;
          });
        }
      } catch {
        // Keep last visible state during reconnect.
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [open, store.client]);

  const decide = async (method: string, args: Record<string, unknown>) => {
    if (!creds || busy) return;
    setBusy(true);
    setNotice("");
    try {
      const reply = await store.client.call<{
        outcome?: { kind?: string; detail?: string; reason?: string };
      }>(method, { ...creds, ...args });
      const outcome = reply.outcome;
      setNotice(outcome?.detail ?? outcome?.reason ?? outcome?.kind ?? "ok");
      const status = await store.client.call<BrokerStatus>("broker.status");
      updateBrokerSnapshot(status);
      const sessKey = `${status.sessionId}:${status.generation}`;
      const sinceSeq = lastSeqRef.current.key === sessKey ? lastSeqRef.current.seq : 0;
      const msgs = await store.client.call<BrokerMessagesReply>("broker.messages", {
        sinceSeq,
        limit: 100,
      });
      lastSeqRef.current = { key: sessKey, seq: msgs.latestSeq };
      if (msgs.messages.length > 0) {
        setHistory((prev) => {
          const next = mergeMessages(prev, msgs.messages);
          saveCachedHistory(next);
          return next;
        });
      }
    } catch (err) {
      setNotice(String(err));
    } finally {
      setBusy(false);
    }
  };

  const pendingControls = snapshot?.pendingApprovals ?? [];
  const pendingParams = snapshot?.pendingParams ?? [];
  const pendingActions = snapshot?.pendingActions ?? [];
  const pendingTools = snapshot?.pendingToolApprovals ?? [];
  const totalPending =
    pendingControls.length + pendingParams.length + pendingActions.length + pendingTools.length;
  const activeGrants = snapshot?.activeGrants ?? [];
  const activeTool = snapshot?.activeTool ?? null;
  const filteredHistory = [...history].reverse().filter((e) => matchesMessageFilter(e, filter));

  return (
    <div class="ui-col" style="gap:10px;padding:8px;overflow:auto;height:100%">
      {!operator.value && (
        <div
          class="muted"
          style="font-size:11.5px;padding:6px 8px;border:1px dashed var(--border);border-radius:6px"
        >
          {t("op.help")} ({l("read-only until paired", "未配对前仅只读")})
        </div>
      )}
      {notice && (
        <div
          class="mono"
          style="font-size:11.5px;padding:4px 8px;border-radius:4px;background:var(--surface-2, rgba(128,128,128,0.12))"
        >
          {notice}
        </div>
      )}

      <section class="ui-col" style="gap:6px">
        <div class="ui-row" style="gap:6px">
          <strong>{l("Pending", "待审批")}</strong>
          <span class="muted mono">{totalPending}</span>
        </div>
        {totalPending === 0 ? (
          <div class="drawer-empty" style="padding:8px 0">
            {l("No pending requests", "暂无待审批请求")}
          </div>
        ) : (
          <>
            {pendingParams.map((p) => (
              <ParamCard
                key={`param-${p.ticket}`}
                proposal={p}
                canAct={canAct}
                busy={busy}
                onDecide={(args) => decide("approval.grantParam", args)}
              />
            ))}
            {pendingActions.map((act) => (
              <div
                key={`action-${act.ticket}`}
                class="ui-row"
                style="padding:8px;border:1px solid var(--border);border-radius:6px;gap:8px;flex-wrap:wrap"
              >
                <strong class="mono">{act.kind}</strong>
                <span class="mono">
                  {act.kind === "flash"
                    ? `${act.elf ?? "(project default)"}${act.halt ? " (halt)" : ""}`
                    : `${act.target ?? "?"} (${act.timeoutMs ?? 5000}ms)`}
                </span>
                <span class="muted" style="font-size:11px">
                  #{act.ticket} · {act.requester.role}:{act.requester.id}
                </span>
                <span class="spacer" />
                <button
                  type="button"
                  class="mini-btn btn-primary"
                  disabled={!canAct || busy}
                  onClick={() =>
                    void decide("approval.decideAction", { ticket: act.ticket, approve: true })
                  }
                >
                  {l("Approve & Run", "批准并执行")}
                </button>
                <button
                  type="button"
                  class="mini-btn"
                  disabled={!canAct || busy}
                  onClick={() =>
                    void decide("approval.decideAction", {
                      ticket: act.ticket,
                      approve: false,
                      reason: "Denied in WebUI",
                    })
                  }
                >
                  {l("Deny", "拒绝")}
                </button>
              </div>
            ))}
            {pendingTools.map((req) => (
              <div
                key={`tool-${req.approvalId}`}
                class="ui-col"
                style="padding:8px;border:1px solid var(--border);border-radius:6px;gap:4px"
              >
                <div class="ui-row" style="gap:6px;flex-wrap:wrap">
                  <strong class="mono">{req.toolId}</strong>
                  <span class="mono">{req.symbol}</span>
                  <span class="muted mono">
                    {req.addr} ({req.typeName})
                  </span>
                  <span class="spacer" />
                  <span class="muted mono">
                    [{req.minValue}, {req.maxValue}] · {req.maxSteps} steps
                  </span>
                </div>
                <div class="muted" style="font-size:11px">
                  #{req.approvalId} · {req.requester.role}:{req.requester.id} · {req.reason}
                </div>
                <div class="ui-row" style="gap:6px">
                  <span class="spacer" />
                  <button
                    type="button"
                    class="mini-btn btn-primary"
                    disabled={!canAct || busy}
                    onClick={() =>
                      void decide("approval.decideTool", {
                        approvalId: req.approvalId,
                        approve: true,
                      })
                    }
                  >
                    {l("Approve & Start", "批准并启动")}
                  </button>
                  <button
                    type="button"
                    class="mini-btn"
                    disabled={!canAct || busy}
                    onClick={() =>
                      void decide("approval.decideTool", {
                        approvalId: req.approvalId,
                        approve: false,
                        reason: "Denied in WebUI",
                      })
                    }
                  >
                    {l("Deny", "拒绝")}
                  </button>
                </div>
              </div>
            ))}
            {pendingControls.map((req) => (
              <div
                key={`ctrl-${req.approvalId}`}
                class="ui-row"
                style="padding:8px;border:1px solid var(--border);border-radius:6px;gap:8px;flex-wrap:wrap"
              >
                <strong class="mono">{req.intent}</strong>
                <span class="muted" style="font-size:11px">
                  #{req.approvalId} · {req.requester.role}:{req.requester.id}
                </span>
                <span class="spacer" />
                <button
                  type="button"
                  class="mini-btn btn-primary"
                  disabled={!canAct || busy}
                  onClick={() =>
                    void decide("approval.decideControl", {
                      approvalId: req.approvalId,
                      approve: true,
                    })
                  }
                >
                  {l("Approve once", "批准一次")}
                </button>
                <button
                  type="button"
                  class="mini-btn"
                  disabled={!canAct || busy}
                  onClick={() =>
                    void decide("approval.decideControl", {
                      approvalId: req.approvalId,
                      approve: false,
                      reason: "Denied in WebUI",
                    })
                  }
                >
                  {l("Deny", "拒绝")}
                </button>
              </div>
            ))}
          </>
        )}
      </section>

      {(activeGrants.length > 0 || activeTool) && (
        <section class="ui-col" style="gap:4px">
          <strong>{l("Active", "当前生效")}</strong>
          {activeTool && (
            <div
              class="mono"
              style="font-size:11.5px;padding:4px 8px;border:1px solid var(--border);border-radius:4px"
            >
              Tool {activeTool.toolId} on {activeTool.symbol}: {activeTool.stepsExecuted}/
              {activeTool.maxSteps}
            </div>
          )}
          {activeGrants.map((g) => (
            <div
              key={g.grantId}
              class="mono"
              style="font-size:11.5px;padding:4px 8px;border:1px solid var(--border);border-radius:4px"
            >
              #{g.grantId} {g.symbol} [{g.minValue}, {g.maxValue}] → {g.grantee.role}:{g.grantee.id}
            </div>
          ))}
        </section>
      )}

      <section class="ui-col" style="gap:6px;flex:1;min-height:100px">
        <div class="ui-row" style="gap:6px;flex-wrap:wrap">
          <strong>{l("Message Queue", "消息队列")}</strong>
          <span class="muted mono">{filteredHistory.length}</span>
          {FILTERS.map(([id, en, zh]) => (
            <button
              key={id}
              type="button"
              class={`mini-btn${filter === id ? " is-active" : ""}`}
              aria-pressed={filter === id}
              onClick={() => setFilter(id)}
            >
              {l(en, zh)}
            </button>
          ))}
          <span class="spacer" />
          <button
            type="button"
            class="mini-btn"
            onClick={() => {
              clearCachedHistory();
              setHistory([]);
            }}
          >
            {l("Clear local", "清空本地")}
          </button>
        </div>
        {filteredHistory.length === 0 ? (
          <div class="drawer-empty" style="padding:8px 0">
            {l("No messages yet", "暂无消息")}
          </div>
        ) : (
          <div class="ui-col" style="gap:3px;font-size:11.5px">
            {filteredHistory.map((e) => (
              <div
                key={`${e.sessionId}:${e.generation}:${e.seq}`}
                class="ui-row"
                style="gap:8px;padding:3px 6px;border-bottom:1px solid var(--border);align-items:baseline"
              >
                <span class="muted mono">#{e.seq}</span>
                <span class="mono">{e.operation}</span>
                <span class="muted mono">
                  {e.requester.role}:{e.requester.id}
                </span>
                <span class="trunc">{formatOutcomeSummary(e)}</span>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
