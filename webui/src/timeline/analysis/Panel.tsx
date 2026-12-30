import { useEffect, useState } from "preact/hooks";
import type { Client } from "../../client";
import { t } from "../../i18n";
import { SimpleTable } from "../../kit/ui";
import type { RunEntry } from "../../protocol";
import type { PluginSummaryInfo } from "../../rtt/streamParsers";
import {
  formRecord,
  l,
  ModalShell,
  openModalDialog,
  RunsDatalist,
  useBusyAction,
} from "./modalKit";
import { analyze, type DiffResult, type OperatorResult } from "./model";

interface RunByteChannel {
  channel: number;
  name: string;
}

function Results({
  result,
  onFocusTimeline,
}: {
  result: OperatorResult | DiffResult;
  onFocusTimeline?: () => void;
}) {
  if ("derived" in result) {
    const { derived: d } = result;
    const rows = d.tables.reduce((sum, tbl) => sum + tbl.rows.length, 0);
    return (
      <>
        <strong>
          {result.cacheHit ? t("tl.analysis.sidecarMounted") : t("tl.analysis.computedMounted")}
        </strong>
        <p class="mono">{d.runId}</p>
        <p>
          {t("tl.analysis.summaryCounts", {
            waveforms: d.waveforms.length,
            spans: d.spans.length,
            rows,
            diagnostics: d.diagnostics.length,
          })}
        </p>
        {onFocusTimeline && (
          <button type="button" class="btn-primary" onClick={onFocusTimeline}>
            {t("tl.analysis.viewOnTimeline")}
          </button>
        )}
        {d.warnings.map((w) => (
          <p key={w} class="analysis-warning">
            {w}
          </p>
        ))}
        {d.diagnostics.map((c) => (
          <article key={c.id}>
            <strong>{c.title}</strong>
            <p>{c.summary}</p>
            {c.note && <small>{c.note}</small>}
            {(c.evidence?.length || Object.keys(c.metrics ?? {}).length > 0) && (
              <details>
                <summary>{t("tl.derived.metricsEvidence")}</summary>
                <pre>{JSON.stringify({ metrics: c.metrics, evidence: c.evidence }, null, 2)}</pre>
              </details>
            )}
          </article>
        ))}
      </>
    );
  }
  return (
    <>
      {result.correlationNotCausation && <strong>{t("tl.analysis.corrNotCaus")}</strong>}
      {result.status.status === "rejected" ? (
        <div role="alert">
          <p>
            {t("tl.analysis.refused")}：{result.status.reason.kind}
          </p>
          {result.status.reason.kind === "unitMismatch" ? (
            <p>
              {result.status.reason.signal}: {result.status.reason.leftUnit ?? "—"} ≠{" "}
              {result.status.reason.rightUnit ?? "—"}
            </p>
          ) : (
            (result.status.reason.detail ?? JSON.stringify(result.status.reason))
          )}
        </div>
      ) : (
        <div class="analysis-scroll">
          <SimpleTable
            class="mono"
            cols={[
              { label: t("tl.analysis.signal") },
              { label: t("tl.analysis.pairs"), class: "num" },
              { label: t("tl.analysis.unmatched"), class: "num" },
              { label: "max |Δ|", class: "num" },
              { label: "RMS Δ", class: "num" },
              { label: t("tl.analysis.meanDelta"), class: "num" },
            ]}
            rows={result.signals.map((s) => (
              <tr key={s.signal}>
                <td>
                  {s.signal} {s.unit}
                </td>
                <td class="num">{s.comparedPoints}</td>
                <td class="num">{s.unmatchedPoints}</td>
                {[s.maxAbsDelta, s.rmsDelta, s.meanDelta].map((v, i) => (
                  <td key={i} class="num">
                    {s.comparedPoints ? v.toPrecision(5) : "—"}
                  </td>
                ))}
              </tr>
            ))}
          />
        </div>
      )}
      {result.warnings.map((w) => (
        <p key={w} class="analysis-warning">
          {w}
        </p>
      ))}
      <p>{result.note}</p>
    </>
  );
}

function OperatorFields({
  plugins,
  channels,
}: {
  plugins: PluginSummaryInfo[];
  channels: RunByteChannel[];
}) {
  const [decoder, setDecoder] = useState(
    plugins.length > 0 ? `plugin:${plugins[0].id}` : "can_frame_decoder",
  );
  const [channel, setChannel] = useState(channels[0] ? String(channels[0].channel) : "");
  const isPlugin = decoder.startsWith("plugin:");
  const sync = decoder === "sync_u16_decoder";
  useEffect(() => {
    if (channels.length > 0 && !channels.some((c) => String(c.channel) === channel)) {
      setChannel(String(channels[0].channel));
    }
  }, [channels, channel]);
  return (
    <>
      <label>
        {l("Decoder", "解码算子")}
        <select name="decoder" value={decoder} onChange={(e) => setDecoder(e.currentTarget.value)}>
          {plugins.length > 0 && (
            <optgroup label={l("Plugins", "已发现插件")}>
              {plugins.map((p) => (
                <option key={p.id} value={`plugin:${p.id}`}>
                  {p.name || p.id}
                </option>
              ))}
            </optgroup>
          )}
          <optgroup label={l("Built-in", "内置")}>
            <option value="can_frame_decoder">CAN</option>
            <option value="sync_u16_decoder">AA 55 · sync_u16</option>
            <option value="python">{l("Custom Python manifest…", "自定义 Python 清单…")}</option>
          </optgroup>
        </select>
      </label>
      {(isPlugin || channels.length > 0) && (
        <label htmlFor="analysis-channel">
          {l("Byte channel", "字节流通道")}
          {channels.length > 0 ? (
            <select
              id="analysis-channel"
              name="channel"
              value={channel}
              onChange={(e) => setChannel(e.currentTarget.value)}
            >
              {channels.map((c) => (
                <option key={c.channel} value={String(c.channel)}>
                  ch {c.channel} · {c.name}
                </option>
              ))}
            </select>
          ) : (
            <input
              id="analysis-channel"
              name="channel"
              type="number"
              min="0"
              placeholder="0"
              value={channel}
              onInput={(e) => setChannel(e.currentTarget.value)}
            />
          )}
        </label>
      )}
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
          defaultValue={
            decoder === "python" || isPlugin ? "{}" : JSON.stringify({ channel: sync ? 3 : 2 })
          }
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
          key={`id${decoder}`}
          defaultValue={
            sync ? "sync_u16.value" : decoder === "python" || isPlugin ? "" : "can.torque_nm"
          }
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
  const [result, setResult] = useState<OperatorResult | DiffResult>();
  const [runDir, setRunDir] = useState(dir);
  const [plugins, setPlugins] = useState<PluginSummaryInfo[]>([]);
  const [channels, setChannels] = useState<RunByteChannel[]>([]);
  const { busy, error, setError, run } = useBusyAction();

  useEffect(() => {
    let alive = true;
    void client
      .call<{ plugins?: PluginSummaryInfo[] }>("plugin.list", {})
      .then((res) => {
        if (alive)
          setPlugins(
            (res.plugins ?? []).filter((p) => p.role === "operator" && p.trusted !== false),
          );
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [client]);

  useEffect(() => {
    const trimmed = runDir.trim();
    if (!trimmed) return setChannels([]);
    let alive = true;
    void client.call<{ rttChannels?: RunByteChannel[] }>("run.summary", { dir: trimmed }).then(
      (res) =>
        alive &&
        setChannels((res.rttChannels ?? []).map(({ channel, name }) => ({ channel, name }))),
      () => alive && setChannels([]),
    );
    return () => {
      alive = false;
    };
  }, [client, runDir]);

  const reset = () => {
    setError("");
    setResult(undefined);
  };

  return (
    <ModalShell title={l("Offline analysis", "离线分析")} tag="HLREC v3" onClose={close}>
      <form
        onInput={reset}
        onSubmit={async (e) => {
          e.preventDefault();
          if (busy || client.channel !== "v2") return;
          const data = formRecord(e.currentTarget);
          if (
            data.decoder === "python" &&
            !window.confirm(
              `${l("Run the trusted local Python operator specified by this manifest?", "确认执行此清单指定的可信本地 Python 算子？")}\n${data.manifest}`,
            )
          )
            return;
          reset();
          await run(async () => {
            const out = await analyze(client, data);
            setResult(out);
            if ("derived" in out && onMountDerived) onMountDerived(out);
          });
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
              value={runDir}
              onInput={(e) => setRunDir(e.currentTarget.value)}
              placeholder="/path/to/run_…"
            />
          </label>
          <RunsDatalist id="analysis-runs" runs={runs} />
          {mode === "operator" ? (
            <OperatorFields
              key={plugins.map((p) => p.id).join(",")}
              plugins={plugins}
              channels={channels}
            />
          ) : (
            <DiffFields />
          )}
          <label>
            {l("Time tolerance", "时间容差")} (ms)
            <input type="number" name="toleranceMs" min="0" step="any" required defaultValue="2" />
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
            onFocusTimeline={"derived" in result && onMountDerived ? close : undefined}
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
    </ModalShell>
  );
}

export function showAnalysis(
  client: Client,
  runs: RunEntry[],
  dir = "",
  onMountDerived?: (result: OperatorResult) => void,
) {
  openModalDialog(client, "run-analysis", (_dialog, close) => (
    <Panel client={client} runs={runs} dir={dir} close={close} onMountDerived={onMountDerived} />
  ));
}
