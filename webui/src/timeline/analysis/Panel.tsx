import { render } from "preact";
import { useState } from "preact/hooks";
import type { Client } from "../../client";
import type { RunEntry } from "../runHistory";
import { analyze, type DiffResult, type OperatorResult } from "./model";
import { local as l, Results } from "./Results";
import "./analysis.css";

function OperatorFields() {
  const [decoder, setDecoder] = useState("can_frame_decoder");
  const sync = decoder === "sync_u16_decoder";
  return (
    <>
      <label>
        {l("Decoder", "解码算子")}
        <select name="decoder" onChange={(e) => setDecoder(e.currentTarget.value)}>
          <option value="can_frame_decoder">CAN</option>
          <option value="sync_u16_decoder">AA 55 · sync_u16</option>
          <option value="python">Python</option>
        </select>
      </label>
      {decoder === "python" && (
        <label>
          {l("Trusted local Python manifest", "可信本地 Python 清单")}
          <input required name="manifest" placeholder="/path/operator.manifest.json" />
        </label>
      )}
      <label>
        {l("Configuration · JSON", "参数 · JSON")}
        <input
          name="config"
          key={decoder}
          defaultValue={decoder === "python" ? "{}" : JSON.stringify({ channel: sync ? 3 : 2 })}
        />
      </label>
      <label>
        {l("Reference signal (optional)", "对齐信号（可选）")}
        <input name="alignSignal" placeholder="iq" />
      </label>
      <label>
        {l("Decoded waveform ID", "解码波形 ID")}
        <input
          name="decodedWaveform"
          key={"id" + decoder}
          defaultValue={sync ? "sync_u16.value" : decoder === "python" ? "" : "can.torque_nm"}
        />
      </label>
      <label>
        {l("Anomaly threshold", "异常阈值")}
        <input name="threshold" type="number" step="any" defaultValue="10" />
      </label>
      <label class="analysis-check">
        <input type="checkbox" name="recompute" />
        {l("Recompute and refresh cache", "忽略缓存并重算")}
      </label>
    </>
  );
}

function DiffFields() {
  const [kind, setKind] = useState("faultCard");
  return (
    <>
      <label>
        {l("Right Run", "右侧 Run")}
        <input name="rightRunDir" list="analysis-runs" required />
      </label>
      <label>
        {l("Common anchor", "共同锚点")}
        <select name="anchor" onChange={(e) => setKind(e.currentTarget.value)}>
          <option value="faultCard">{l("Fault card", "故障卡")}</option>
          <option value="boundary">{l("Boundary", "边界")}</option>
          <option value="thresholdCrossing">{l("Threshold crossing", "阈值穿越")}</option>
          <option value="explicitTimestamp">{l("Explicit timestamps", "指定时间戳")}</option>
        </select>
      </label>
      {kind === "faultCard" && (
        <label>
          {l("Exception (optional)", "异常号（可选）")}
          <input name="exception" type="number" min="0" placeholder="3" />
        </label>
      )}
      {kind === "boundary" && (
        <label>
          {l("Event", "事件")}
          <select name="boundary">
            <option value="reset">Reset</option>
            <option value="stop">Stop</option>
          </select>
        </label>
      )}
      {kind === "thresholdCrossing" && (
        <>
          <label>
            {l("Stimulus", "激励信号")}
            <input name="signal" required />
          </label>
          <label>
            {l("Threshold", "阈值")}
            <input required name="threshold" type="number" step="any" />
          </label>
          <label>
            {l("Edge", "边沿")}
            <select name="edge">
              <option value="rising">{l("Rising", "上升")}</option>
              <option value="falling">{l("Falling", "下降")}</option>
            </select>
          </label>
        </>
      )}
      {kind === "explicitTimestamp" && (
        <>
          <label>
            {l("Left timestamp", "左时间戳")} (ns)
            <input name="leftTNs" required />
          </label>
          <label>
            {l("Right timestamp", "右时间戳")} (ns)
            <input name="rightTNs" required />
          </label>
          <label>
            {l("Why these anchors correspond", "锚点对应依据")}
            <input name="rationale" required />
          </label>
        </>
      )}
      <label>
        {l("Signals (blank = all shared)", "信号（留空比较所有共同信号）")}
        <input name="signals" placeholder="iq, speed" />
      </label>
    </>
  );
}

function Panel({
  client,
  dir,
  runs,
  close,
  onMountDerived,
}: {
  client: Client;
  dir: string;
  runs: RunEntry[];
  close: () => void;
  onMountDerived?: (result: OperatorResult) => void;
}) {
  const [mode, setMode] = useState("operator");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [result, setResult] = useState<OperatorResult | DiffResult>();
  const reset = () => {
    setError("");
    setResult(undefined);
  };
  return (
    <>
      <header>
        <h2>{l("Offline analysis", "离线分析")}</h2>
        <span>HLREC v3</span>
        <button type="button" onClick={close}>
          {l("Close", "关闭")}
        </button>
      </header>
      <div class="analysis-body">
        <form
          onInput={reset}
          onSubmit={async (e) => {
            e.preventDefault();
            if (busy || client.channel !== "v2") return;
            const data: Record<string, string> = {};
            new FormData(e.currentTarget).forEach((v, k) => {
              data[k] = String(v);
            });
            if (
              data.decoder === "python" &&
              !window.confirm(
                l(
                  "Run the trusted local Python operator specified by this manifest?",
                  "确认执行此清单指定的可信本地 Python 算子？",
                ) +
                  "\n" +
                  data.manifest,
              )
            )
              return;
            reset();
            setBusy(true);
            try {
              const out = await analyze(client, data);
              setResult(out);
              if ("derived" in out && onMountDerived) {
                onMountDerived(out);
              }
            } catch (e) {
              setError(e instanceof Error ? e.message : String(e));
            } finally {
              setBusy(false);
            }
          }}
        >
          <fieldset disabled={busy}>
            <label>
              {l("Operation", "操作")}
              <select
                name="mode"
                onChange={(e) => {
                  setMode(e.currentTarget.value);
                  reset();
                }}
              >
                <option value="operator">{l("Decode and align", "解码与对齐")}</option>
                <option value="diff">{l("Anchored Diff", "锚定差异比较")}</option>
              </select>
            </label>
            <label>
              {mode === "diff" ? l("Left Run", "左侧 Run") : l("Run directory", "Run 目录")}
              <input
                name="runDir"
                required
                list="analysis-runs"
                defaultValue={dir}
                placeholder="/path/to/run_…"
              />
            </label>
            <datalist id="analysis-runs">
              {runs.map((r) => (
                <option key={r.dir} value={r.dir}>
                  {r.runId}
                </option>
              ))}
            </datalist>
            {mode === "operator" ? <OperatorFields /> : <DiffFields />}
            <label>
              {l("Time tolerance", "时间容差")} (ms)
              <input
                type="number"
                name="toleranceMs"
                min="0"
                step="any"
                required
                defaultValue="2"
              />
            </label>
            <button class="btn-primary" type="submit">
              {busy
                ? l("Working…", "计算中…")
                : mode === "diff"
                  ? l("Compare", "比较")
                  : l("Analyze", "分析")}
            </button>
          </fieldset>
        </form>
        <section aria-busy={busy}>
          {error ? (
            <div role="alert">{error}</div>
          ) : result ? (
            <Results
              result={result}
              onFocusTimeline={
                "derived" in result && onMountDerived
                  ? () => {
                      close();
                    }
                  : undefined
              }
            />
          ) : (
            <p>
              {busy
                ? l("Reading the selected Runs…", "正在读取所选 Run…")
                : l(
                    "Select a sealed Run or enter its directory on the daemon host. Live sampling stays separate.",
                    "选择已封存的 Run，或输入服务端上的 Run 目录。分析不切换实时采样源。",
                  )}
            </p>
          )}
        </section>
      </div>
    </>
  );
}

export function showAnalysis(
  client: Client,
  runs: RunEntry[],
  dir = "",
  onMountDerived?: (result: OperatorResult) => void,
) {
  if (client.channel !== "v2") return;
  const dialog = document.createElement("dialog");
  dialog.className = "run-analysis";
  dialog.onclose = () => {
    render(null, dialog);
    dialog.remove();
  };
  document.body.append(dialog);
  render(
    <Panel
      client={client}
      runs={runs}
      dir={dir}
      close={() => dialog.close()}
      onMountDerived={onMountDerived}
    />,
    dialog,
  );
  dialog.showModal();
}
