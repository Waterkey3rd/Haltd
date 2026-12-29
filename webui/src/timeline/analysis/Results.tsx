import { getLocale, t } from "../../i18n";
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
          {result.cacheHit ? t("tl.analysis.sidecarMounted") : t("tl.analysis.computedMounted")}
        </strong>
        <p class="mono">{d.runId}</p>
        <p>
          {t("tl.analysis.summaryCounts", {
            waveforms: d.waveforms.length,
            spans: d.spans.length,
            rows: totalRows,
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
          <table>
            <thead>
              <tr>
                <th>{t("tl.analysis.signal")}</th>
                <th>{t("tl.analysis.pairs")}</th>
                <th>{t("tl.analysis.unmatched")}</th>
                <th>max |Δ|</th>
                <th>RMS Δ</th>
                <th>{t("tl.analysis.meanDelta")}</th>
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
