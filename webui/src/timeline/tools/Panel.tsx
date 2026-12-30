import { useEffect, useRef, useState } from "preact/hooks";
import type { Client } from "../../client";
import type { BrokerStatus } from "../../protocol";
import {
  errMsg,
  formRecord,
  l,
  ModalShell,
  openModalDialog,
  useBusyAction,
} from "../analysis/modalKit";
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

const isStale = (o: ToolOutcomeDto) =>
  o.kind === "expired" || (o.kind === "denied" && o.code === "stale_operation");
const isTerminal = (o: ToolOutcomeDto) => o.kind === "recovery_required" || isStale(o);

const NUM_PAIRS: ReadonlyArray<
  readonly [
    [string, string, string, string, Record<string, string>?],
    [string, string, string, string, Record<string, string>?],
  ]
> = [
  [
    ["minValue", "Min value", "允许下限", "0.5", { step: "any", required: "1" }],
    ["maxValue", "Max value", "允许上限", "5.0", { step: "any", required: "1" }],
  ],
  [
    ["maxSteps", "Max steps", "步数上限", "5", { min: "1", max: "1000", required: "1" }],
    ["safeRestoreValue", "Safe restore value", "安全恢复值", "1.5", { step: "any" }],
  ],
  [
    ["minIntervalMs", "Min interval (ms)", "最小步进间隔 (ms)", "50", { min: "0", required: "1" }],
    ["ttlSec", "TTL (s)", "授权寿命 (s)", "30", { min: "1", max: "300", required: "1" }],
  ],
];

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
  const stageRef = useRef(stage);
  stageRef.current = stage;
  const [ack, setAck] = useState(false);
  const [stepVal, setStepVal] = useState("1.5");
  const [log, setLog] = useState<ToolFeedbackDto[]>([]);
  const { busy, setBusy, error, setError, run } = useBusyAction();

  useEffect(() => {
    void loadOfficialToolManifest(client)
      .then(setManifestReply)
      .catch((e) => setError(errMsg(e)));
  }, [client, setError]);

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
  }, [client, stage, setError]);

  const appendLog = (fb: ToolFeedbackDto) => {
    setLog((prev) => [fb, ...prev]);
    if (fb.outcome.kind === "recovery_required")
      setStage({ kind: "closed", recoveryRequired: true });
    else if (isStale(fb.outcome)) {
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

  const runOp = (
    call: () => Promise<ToolFeedbackDto>,
    expected: string,
    onOk: (fb: ToolFeedbackDto) => void,
  ) =>
    void run(async () => {
      const fb = await call();
      appendLog(fb);
      if (fb.outcome.kind === expected) onOk(fb);
      else if (!isTerminal(fb.outcome))
        setError(fb.outcome.detail ?? fb.outcome.reason ?? fb.outcome.kind);
    });

  const onDecide = (approve: boolean) => {
    if (stage.kind !== "approval" || busy) return;
    void run(async () => {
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
      } else if (fb.outcome.kind !== "recovery_required") setStage({ kind: "configure" });
    });
  };

  const m = manifestReply?.manifest;
  const tag = `${m ? `${m.toolId} v${m.version}` : "official.safe_param_sweep"}${manifestReply?.helpVerified ? " · verified" : ""}`;

  return (
    <ModalShell
      title={l("Official Controlled Tool", "官方受控 Tool 事务")}
      tag={tag}
      onClose={() => void requestClose()}
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (busy || client.channel !== "v2") return;
          const raw = formRecord(e.currentTarget);
          void run(async () => {
            const draft = parseSweepDraft(raw);
            const target = await resolveFixedRamScalar(client, draft.symbol);
            const fb = await requestToolSweep(client, target, draft);
            appendLog(fb);
            if (fb.outcome.kind === "pending_approval" && fb.outcome.approvalId !== undefined) {
              setAck(false);
              setStepVal(String(draft.minValue));
              setStage({ kind: "approval", approvalId: fb.outcome.approvalId, target, draft });
            } else setError(fb.outcome.detail ?? fb.outcome.reason ?? fb.outcome.kind);
          });
        }}
      >
        <fieldset disabled={busy || stage.kind !== "configure"}>
          <label>
            {l("Fixed RAM symbol (no raw hex)", "固定 RAM 符号（禁用裸地址）")}
            <input name="symbol" required placeholder="g_pid.kp" defaultValue="g_pid.kp" />
          </label>
          {NUM_PAIRS.map((pair, idx) => (
            <div key={idx} class="tool-grid-2">
              {pair.map(([name, en, zh, def, attrs]) => (
                <label key={name}>
                  {l(en, zh)}
                  <input
                    name={name}
                    type="number"
                    defaultValue={def}
                    step={attrs?.step}
                    min={attrs?.min}
                    max={attrs?.max}
                    required={Boolean(attrs?.required)}
                  />
                </label>
              ))}
            </div>
          ))}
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
          <div class="tool-non-guarantees modal-list-block">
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
          <div class="modal-card-box">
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
                checked={ack}
                onChange={(e) => setAck(e.currentTarget.checked)}
              />
              {l(
                "I have reviewed the bounds and accept all 4 non-guarantees above.",
                "我已核对允许范围、步数上限、安全恢复值并接受上述 4 项不保证条款。",
              )}
            </label>
            <div class="ui-row" style="flex-wrap:wrap;gap:8px">
              <button
                type="button"
                name="approveTool"
                class="btn-primary"
                disabled={!ack || busy}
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
          <div class="modal-card-box">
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
              <form
                class="modal-inline-form"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (stage.cancelled || busy) return;
                  const raw = String(
                    new FormData(e.currentTarget).get("stepValue") ?? stepVal,
                  ).trim();
                  const parsed = Number(raw);
                  if (!raw || !Number.isFinite(parsed))
                    return setError(
                      l(
                        "Enter a finite step value before executing.",
                        "请先输入有效的有限步进数值。",
                      ),
                    );
                  runOp(
                    () => stepToolSweep(client, stage.target, stage.opSequence, parsed),
                    "step_committed",
                    (fb) =>
                      setStage({
                        ...stage,
                        stepsExecuted: fb.outcome.stepIndex ?? stage.stepsExecuted + 1,
                      }),
                  );
                }}
              >
                <input
                  name="stepValue"
                  type="number"
                  step="any"
                  required
                  style="max-width:180px"
                  value={stepVal}
                  onInput={(e) => setStepVal(e.currentTarget.value)}
                />
                <button type="submit" name="executeStep" class="btn-primary" disabled={busy}>
                  {l("Execute Step", "执行步进")}
                </button>
              </form>
            )}
            <div class="ui-row" style="flex-wrap:wrap;gap:8px">
              {!stage.cancelled && (
                <button
                  type="button"
                  name="cancelTool"
                  class="tool-danger-btn"
                  disabled={busy}
                  onClick={() =>
                    runOp(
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
                    runOp(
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
                  runOp(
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
          <div class="modal-card-box">
            <p role={stage.recoveryRequired ? "alert" : undefined}>
              {stage.recoveryRequired
                ? l(
                    "RecoveryRequired latched: all leases revoked. Reconnect to inspect hardware before any further writes.",
                    "已锁存 RecoveryRequired：所有授权已吊销，请新建连接核验硬件后再操作。",
                  )
                : l("Transaction closed cleanly.", "事务已正常结束。")}
            </p>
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
