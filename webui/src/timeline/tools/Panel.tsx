import { useEffect, useRef, useState } from "preact/hooks";
import type { Client } from "../../client";
import type { BrokerStatus } from "../../protocol";
import { errMsg, l, ModalShell, openModalDialog } from "../analysis/modalKit";
import {
  cancelToolSweep,
  decideToolSweep,
  finishToolSweep,
  loadOfficialToolManifest,
  parseSweepDraft,
  processExitToolSweep,
  type ResolvedToolTarget,
  requestToolSweep,
  resolveFixedRamScalar,
  stepToolSweep,
  type ToolFeedbackDto,
  type ToolManifestReply,
  type ToolOutcomeDto,
  type ToolSweepDraft,
} from "./model";

type Stage =
  | { kind: "configure" }
  | { kind: "approval"; approvalId: number; target: ResolvedToolTarget; draft: ToolSweepDraft }
  | {
      kind: "active";
      opSequence: number;
      target: ResolvedToolTarget;
      draft: ToolSweepDraft;
      cancelled: boolean;
      stepsExecuted: number;
    }
  | { kind: "closed"; recoveryRequired: boolean };

const isStaleOrExpired = (o: ToolOutcomeDto) =>
  o.kind === "expired" || (o.kind === "denied" && o.code === "stale_operation");
const isTerminal = (o: ToolOutcomeDto) => o.kind === "recovery_required" || isStaleOrExpired(o);

function ToolPanel({
  client,
  dialog,
  close,
}: {
  client: Client;
  dialog: HTMLDialogElement;
  close: () => void;
}) {
  const [manifestReply, setManifestReply] = useState<ToolManifestReply | null>(null);
  const [stage, setStage] = useState<Stage>({ kind: "configure" });
  const stageRef = useRef<Stage>(stage);
  stageRef.current = stage;
  const [ackNonGuarantees, setAckNonGuarantees] = useState(false);
  const [stepValue, setStepValue] = useState("1.5");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [log, setLog] = useState<ToolFeedbackDto[]>([]);

  useEffect(() => {
    void loadOfficialToolManifest(client)
      .then(setManifestReply)
      .catch((e) => setError(errMsg(e)));
  }, [client]);

  const runBusy = async (fn: () => Promise<void>) => {
    setError("");
    setBusy(true);
    try {
      await fn();
    } catch (err) {
      setError(errMsg(err));
    } finally {
      setBusy(false);
    }
  };

  const requestClose = async () => {
    const cur = stageRef.current;
    if (cur.kind !== "active") return close();
    if (cur.stepsExecuted === 0) {
      setBusy(true);
      await processExitToolSweep(
        client,
        cur.target,
        cur.opSequence,
        "Operator closed Controlled Tool modal before any hardware step",
      )
        .catch(() => undefined)
        .finally(() => setBusy(false));
      return close();
    }
    setError(
      l(
        "Transaction is still active after hardware writes. Click 'Finish & Restore' or 'Finish (Keep Current)' before closing.",
        "事务已执行硬件写入且尚未结束，请先点击「结束并恢复安全值」或「结束（保留当前值）」再关闭。",
      ),
    );
  };

  useEffect(() => {
    const onCancel = (ev: Event) => {
      if (stageRef.current.kind === "active") {
        ev.preventDefault();
        void requestClose();
      }
    };
    dialog.addEventListener("cancel", onCancel);
    return () => {
      dialog.removeEventListener("cancel", onCancel);
      const cur = stageRef.current;
      if (cur.kind === "active") {
        void processExitToolSweep(
          client,
          cur.target,
          cur.opSequence,
          "Controlled Tool modal unmounted while transaction active",
        ).catch(() => undefined);
      }
    };
  }, [client, dialog]);

  useEffect(() => {
    if (stage.kind !== "approval") return;
    const { approvalId, target, draft } = stage;
    let alive = true;
    const timer = window.setInterval(() => {
      void client
        .call<BrokerStatus>("broker.status")
        .then((status) => {
          if (!alive) return;
          if (status.activeTool?.approvalId === approvalId) {
            setError("");
            setStage({
              kind: "active",
              opSequence: status.activeTool.opSequence,
              target,
              draft,
              cancelled: status.activeTool.cancelled,
              stepsExecuted: status.activeTool.stepsExecuted,
            });
          } else if (
            status.pendingToolApprovals &&
            !status.pendingToolApprovals.some((a) => a.approvalId === approvalId)
          ) {
            setStage({ kind: "configure" });
            setError(
              l("Approval request was denied or expired.", "该事务审批请求已被拒绝或过期。"),
            );
          }
        })
        .catch(() => undefined);
    }, 400);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [client, stage]);

  const appendLog = (fb: ToolFeedbackDto) => {
    setLog((prev) => [fb, ...prev]);
    if (fb.outcome.kind === "recovery_required") {
      setStage({ kind: "closed", recoveryRequired: true });
    } else if (isStaleOrExpired(fb.outcome)) {
      setStage({ kind: "closed", recoveryRequired: false });
      setError(
        fb.outcome.detail ??
          fb.outcome.reason ??
          l(
            "Tool transaction expired or is no longer active.",
            "工具事务已过期或不再处于活跃状态。",
          ),
      );
    }
  };

  const runActiveOp = (
    call: () => Promise<ToolFeedbackDto>,
    expectedKind: string,
    onSuccess: (fb: ToolFeedbackDto) => void,
  ) =>
    void runBusy(async () => {
      const fb = await call();
      appendLog(fb);
      if (fb.outcome.kind === expectedKind) onSuccess(fb);
      else if (!isTerminal(fb.outcome)) {
        setError(fb.outcome.detail ?? fb.outcome.reason ?? fb.outcome.kind);
      }
    });

  const onRequest = (e: Event) => {
    e.preventDefault();
    if (busy || client.channel !== "v2") return;
    const raw: Record<string, string> = {};
    new FormData(e.currentTarget as HTMLFormElement).forEach((v, k) => {
      raw[k] = String(v);
    });
    void runBusy(async () => {
      const draft = parseSweepDraft(raw);
      const target = await resolveFixedRamScalar(client, draft.symbol);
      const fb = await requestToolSweep(client, target, draft);
      appendLog(fb);
      if (fb.outcome.kind === "pending_approval" && fb.outcome.approvalId !== undefined) {
        setAckNonGuarantees(false);
        setStepValue(String(draft.minValue));
        setStage({ kind: "approval", approvalId: fb.outcome.approvalId, target, draft });
      } else {
        setError(fb.outcome.detail ?? fb.outcome.reason ?? fb.outcome.kind);
      }
    });
  };

  const onDecide = (approve: boolean) => {
    if (stage.kind !== "approval" || busy) return;
    void runBusy(async () => {
      const fb = await decideToolSweep(
        client,
        stage.approvalId,
        approve,
        approve ? undefined : "Operator denied in approval modal",
      );
      appendLog(fb);
      if (approve && fb.outcome.kind === "transaction_started" && fb.outcome.opSequence) {
        setStage({
          kind: "active",
          opSequence: fb.outcome.opSequence,
          target: stage.target,
          draft: stage.draft,
          cancelled: false,
          stepsExecuted: 0,
        });
      } else if (fb.outcome.kind === "denied" && fb.outcome.code === "not_controller") {
        setError(
          l(
            "VS Code DAP currently owns target control — please approve or deny this request in the VS Code prompt. This panel will update automatically.",
            "当前由 VS Code DAP 掌握目标控制权，请在 VS Code 弹窗中批准或拒绝，本面板将自动同步状态。",
          ),
        );
      } else if (fb.outcome.kind !== "recovery_required") {
        setStage({ kind: "configure" });
      }
    });
  };

  const onStep = (e: Event) => {
    e.preventDefault();
    if (stage.kind !== "active" || stage.cancelled || busy) return;
    const rawStep = String(
      new FormData(e.currentTarget as HTMLFormElement).get("stepValue") ?? stepValue,
    ).trim();
    const parsed = Number(rawStep);
    if (!rawStep || !Number.isFinite(parsed)) {
      return setError(
        l("Enter a finite step value before executing.", "请先输入有效的有限步进数值。"),
      );
    }
    runActiveOp(
      () => stepToolSweep(client, stage.target, stage.opSequence, parsed),
      "step_committed",
      (fb) =>
        setStage({ ...stage, stepsExecuted: fb.outcome.stepIndex ?? stage.stepsExecuted + 1 }),
    );
  };

  const m = manifestReply?.manifest;
  const tag = `${m ? `${m.toolId} v${m.version}` : "official.safe_param_sweep"}${manifestReply?.helpVerified ? " · verified" : ""}`;

  return (
    <ModalShell
      title={l("Official Controlled Tool", "官方受控 Tool 事务")}
      tag={tag}
      onClose={() => void requestClose()}
    >
      <form onSubmit={onRequest}>
        <fieldset disabled={busy || stage.kind !== "configure"}>
          <label>
            {l("Fixed RAM symbol (no raw hex)", "固定 RAM 符号（禁用裸地址）")}
            <input name="symbol" required placeholder="g_pid.kp" defaultValue="g_pid.kp" />
          </label>
          <div class="tool-grid-2">
            <label>
              {l("Min value", "允许下限")}
              <input name="minValue" type="number" step="any" required defaultValue="0.5" />
            </label>
            <label>
              {l("Max value", "允许上限")}
              <input name="maxValue" type="number" step="any" required defaultValue="5.0" />
            </label>
          </div>
          <div class="tool-grid-2">
            <label>
              {l("Max steps", "步数上限")}
              <input name="maxSteps" type="number" min="1" max="1000" required defaultValue="5" />
            </label>
            <label>
              {l("Safe restore value", "安全恢复值")}
              <input name="safeRestoreValue" type="number" step="any" defaultValue="1.5" />
            </label>
          </div>
          <div class="tool-grid-2">
            <label>
              {l("Min interval (ms)", "最小步进间隔 (ms)")}
              <input name="minIntervalMs" type="number" min="0" required defaultValue="50" />
            </label>
            <label>
              {l("TTL (s)", "授权寿命 (s)")}
              <input name="ttlSec" type="number" min="1" max="300" required defaultValue="30" />
            </label>
          </div>
          <label>
            {l("Reason", "事务说明")}
            <input name="reason" defaultValue="Bounded parameter sweep" />
          </label>
          <button type="submit" class="btn-primary">
            {l("Request Approval", "发起事务审批")}
          </button>
        </fieldset>
      </form>

      <section aria-busy={busy}>
        {error && <div role="alert">{error}</div>}
        {m && (
          <div class="tool-non-guarantees">
            <strong>
              {l(
                `4 Explicit Non-Guarantees (${m.nonGuarantees.length})`,
                `4 项显式不保证条款（${m.nonGuarantees.length}）`,
              )}
            </strong>
            <ul>
              {m.nonGuarantees.map((item) => (
                <li key={item}>{item}</li>
              ))}
            </ul>
          </div>
        )}

        {stage.kind === "approval" && (
          <div class="tool-card">
            <h3>{l("Approval Required", "待审批确认")}</h3>
            <p class="mono">
              #{stage.approvalId} · {stage.target.device} · gen {stage.target.generation} ·{" "}
              {stage.target.symbol} ({stage.target.addr}, {stage.target.typeName})
            </p>
            <p>
              {l("Bounds", "范围")}: [{stage.draft.minValue}, {stage.draft.maxValue}] ·{" "}
              {l("Max steps", "步数上限")}: {stage.draft.maxSteps} ·{" "}
              {l("Safe restore", "安全恢复值")}: {stage.draft.safeRestoreValue ?? l("None", "无")}
            </p>
            <label class="analysis-check">
              <input
                type="checkbox"
                name="ackNonGuarantees"
                checked={ackNonGuarantees}
                onChange={(e) => setAckNonGuarantees(e.currentTarget.checked)}
              />
              {l(
                "I have reviewed the bounds and accept all 4 non-guarantees above.",
                "我已核对允许范围、步数上限、安全恢复值并接受上述 4 项不保证条款。",
              )}
            </label>
            <div class="tool-actions">
              <button
                type="button"
                name="approveTool"
                class="btn-primary"
                disabled={!ackNonGuarantees || busy}
                onClick={() => onDecide(true)}
              >
                {l("Approve & Start Transaction", "批准并开启事务")}
              </button>
              <button type="button" name="denyTool" disabled={busy} onClick={() => onDecide(false)}>
                {l("Deny", "拒绝")}
              </button>
            </div>
          </div>
        )}

        {stage.kind === "active" && (
          <div class="tool-card">
            <h3>
              {l("Active Transaction", "运行中事务")} · op #{stage.opSequence} (
              {stage.stepsExecuted}/{stage.draft.maxSteps})
            </h3>
            {stage.cancelled ? (
              <p role="alert">
                {l(
                  "Cancelled: further steps are blocked; hardware writes already started are NOT undone automatically.",
                  "已带外取消：后续步进已阻止，已开始下发到硬件的动作不会自动撤销。",
                )}
              </p>
            ) : (
              <form class="tool-step-form" onSubmit={onStep}>
                <input
                  name="stepValue"
                  type="number"
                  step="any"
                  required
                  value={stepValue}
                  onInput={(e) => setStepValue(e.currentTarget.value)}
                />
                <button type="submit" name="executeStep" class="btn-primary" disabled={busy}>
                  {l("Execute Step", "执行步进")}
                </button>
              </form>
            )}
            <div class="tool-actions">
              {!stage.cancelled && (
                <button
                  type="button"
                  name="cancelTool"
                  class="tool-danger-btn"
                  disabled={busy}
                  onClick={() =>
                    runActiveOp(
                      () => cancelToolSweep(client, stage.target, stage.opSequence),
                      "cancelled",
                      (fb) =>
                        setStage({
                          ...stage,
                          cancelled: true,
                          stepsExecuted: fb.outcome.stepsExecuted ?? stage.stepsExecuted,
                        }),
                    )
                  }
                >
                  {l("Out-of-Band Cancel", "一键带外取消")}
                </button>
              )}
              {stage.draft.safeRestoreValue !== null && (
                <button
                  type="button"
                  name="finishRestore"
                  disabled={busy}
                  onClick={() =>
                    runActiveOp(
                      () => finishToolSweep(client, stage.target, stage.opSequence, true),
                      "transaction_finished",
                      () => setStage({ kind: "closed", recoveryRequired: false }),
                    )
                  }
                >
                  {l(
                    `Finish & Restore (${stage.draft.safeRestoreValue})`,
                    `结束并恢复安全值 (${stage.draft.safeRestoreValue})`,
                  )}
                </button>
              )}
              <button
                type="button"
                name="finishKeep"
                disabled={busy}
                onClick={() =>
                  runActiveOp(
                    () => finishToolSweep(client, stage.target, stage.opSequence, false),
                    "transaction_finished",
                    () => setStage({ kind: "closed", recoveryRequired: false }),
                  )
                }
              >
                {l("Finish (Keep Current)", "结束（保留当前值）")}
              </button>
            </div>
          </div>
        )}

        {stage.kind === "closed" && (
          <div class="tool-card">
            {stage.recoveryRequired ? (
              <p role="alert">
                {l(
                  "RecoveryRequired latched: all leases revoked. Reconnect to inspect hardware before any further writes.",
                  "已锁存 RecoveryRequired：所有授权已吊销，请新建连接核验硬件后再操作。",
                )}
              </p>
            ) : (
              <p>{l("Transaction closed cleanly.", "事务已正常结束。")}</p>
            )}
            <button
              type="button"
              onClick={() => {
                setStage({ kind: "configure" });
                setError("");
              }}
            >
              {l("New Transaction", "新建事务")}
            </button>
          </div>
        )}

        {log.length > 0 && (
          <div class="tool-log">
            {log.map((entry, idx) => (
              <article key={`${entry.requestId}-${idx}`}>
                <strong>{entry.outcome.kind}</strong>
                {entry.outcome.code && ` · ${entry.outcome.code}`}
                {entry.outcome.value !== undefined && ` · value=${entry.outcome.value}`}
                {entry.outcome.restoredSafeValue != null &&
                  ` · restored=${entry.outcome.restoredSafeValue}`}
                {entry.outcome.alreadyStartedActionsNotUndone &&
                  ` · ${l("already-started actions NOT undone", "已开始动作未自动撤销")}`}
                <p>{entry.outcome.detail ?? entry.outcome.reason ?? entry.nextStep}</p>
              </article>
            ))}
          </div>
        )}
      </section>
    </ModalShell>
  );
}

export function showControlledTool(client: Client): void {
  openModalDialog(client, "run-analysis tool-dialog", (dialog, close) => (
    <ToolPanel client={client} dialog={dialog} close={close} />
  ));
}
