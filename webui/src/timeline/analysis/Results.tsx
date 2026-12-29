import { getLocale } from "../../i18n";
import type { DiffResult, OperatorResult } from "./model";

export function local(en: string, zh: string) {
  return getLocale() === "zh-CN" ? zh : en;
}

export function Results({
  result,
  onFocusTimeline,
}: {
  result: OperatorResult | DiffResult;
  onFocusTimeline?: () => void;
}) {
  if ("derived" in result) {
    const { derived: d } = result;
    const totalRows = d.tables.reduce((sum, tbl) => sum + tbl.rows.length, 0);
    return (
      <>
        <strong>
          {result.cacheHit
            ? local("Sidecar cache hit · Mounted on Timeline", "侧车缓存命中 · 已挂载到主时间轴")
            : local("Computed · Mounted on Timeline", "已计算 · 已挂载到主时间轴")}
        </strong>
        <p class="mono">{d.runId}</p>
        <p>
          {local(
            `Waveforms: ${d.waveforms.length} · Spans: ${d.spans.length} · Table rows: ${totalRows} · Diagnostics: ${d.diagnostics.length}`,
            `波形：${d.waveforms.length} · 区间：${d.spans.length} · 表格行：${totalRows} · 诊断卡：${d.diagnostics.length}`,
          )}
        </p>
        {onFocusTimeline && (
          <button type="button" class="btn-primary" onClick={onFocusTimeline}>
            {local("View on Main Timeline", "切到主时间轴查看")}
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
            {c.note}
          </article>
        ))}
      </>
    );
  }
  return (
    <>
      {result.correlationNotCausation && (
        <strong>{local("Correlation does not imply causation.", "相关不代表因果。")}</strong>
      )}
      {result.status.status === "rejected" ? (
        <div role="alert">
          <p>
            {local("Comparison refused", "无法比较")}：{result.status.reason.kind}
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
          <table>
            <thead>
              <tr>
                <th>{local("Signal", "信号")}</th>
                <th>{local("Pairs", "配对数")}</th>
                <th>{local("Unmatched", "未匹配")}</th>
                <th>max |Δ|</th>
                <th>RMS Δ</th>
                <th>{local("Mean Δ", "平均 Δ")}</th>
              </tr>
            </thead>
            <tbody>
              {result.signals.map((s) => (
                <tr key={s.signal}>
                  <td>
                    {s.signal} {s.unit}
                  </td>
                  <td>{s.comparedPoints}</td>
                  <td>{s.unmatchedPoints}</td>
                  {[s.maxAbsDelta, s.rmsDelta, s.meanDelta].map((v, i) => (
                    <td key={i}>{s.comparedPoints ? v.toPrecision(5) : "—"}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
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
