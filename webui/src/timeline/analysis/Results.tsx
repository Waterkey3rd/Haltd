import { useEffect, useRef, useState } from "preact/hooks";
import { getLocale } from "../../i18n";
import type { DiffResult, FrameTable, OperatorResult, Trace } from "./model";

export function local(en: string, zh: string) {
  return getLocale() === "zh-CN" ? zh : en;
}
const colors = ["--accent", "--cursor-s", "--cursor-b", "--success"];
const color = (n: number) => colors[n % colors.length];

function Overlay({ derived }: { derived: OperatorResult["derived"] }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const { waveforms, spans } = derived;
  useEffect(() => {
    const element = canvas.current;
    if (!element) return;
    const ctx = element.getContext("2d");
    if (!ctx) return;
    const { width: w, height: h } = element;
    const style = getComputedStyle(element);
    ctx.clearRect(0, 0, w, h);
    let start = Infinity,
      end = -Infinity;
    for (const series of waveforms)
      for (const { tNs } of series.points) {
        start = Math.min(start, tNs);
        end = Math.max(end, tNs);
      }
    for (const span of spans) {
      start = Math.min(start, span.startNs);
      end = Math.max(end, span.endNs);
    }
    if (!Number.isFinite(start)) return;
    const x = (t: number) => 12 + ((t - start) * (w - 24)) / Math.max(1, end - start);
    ctx.fillStyle = style.getPropertyValue("--border");
    for (let i = 0; i <= 10; i++) ctx.fillRect(12 + ((w - 24) * i) / 10, 0, 1, h - 32);
    for (let i = 0; i <= 4; i++) ctx.fillRect(12, 12 + ((h - 56) * i) / 4, w - 24, 1);
    ctx.fillStyle = style.getPropertyValue("--danger");
    ctx.globalAlpha = 0.32;
    for (const s of spans)
      ctx.fillRect(x(s.startNs), 0, Math.max(5, x(s.endNs) - x(s.startNs)), h - 32);
    ctx.globalAlpha = 1;
    ctx.font = "19px monospace";
    ctx.fillStyle = style.getPropertyValue("--text");
    ctx.fillText("0 ms", 12, h - 7);
    ctx.textAlign = "right";
    ctx.fillText(`${(end - start) / 1e6} ms`, w - 12, h - 7);
    ctx.textAlign = "left";
    waveforms.forEach((series, n) => {
      const [lo, hi] = range(series);
      const y = (v: number) => (hi === lo ? (h - 32) / 2 : 12 + ((hi - v) * (h - 56)) / (hi - lo));
      ctx.strokeStyle = ctx.fillStyle = style.getPropertyValue(color(n));
      ctx.lineWidth = 2.5;
      ctx.beginPath();
      let previous: number | undefined;
      for (const pt of series.points) {
        if (pt.invalid || pt.value === null || pt.tentative) {
          previous = undefined;
          continue;
        }
        const px = x(pt.tNs),
          py = y(pt.value);
        if (previous === pt.clockEpoch) ctx.lineTo(px, py);
        else ctx.moveTo(px, py);
        previous = pt.clockEpoch;
        if (series.points.length < 100) ctx.fillRect(px - 3, py - 3, 6, 6);
      }
      ctx.stroke();
    });
  }, [waveforms, spans]);
  return (
    <figure>
      <figcaption>
        {local("Shared time · independent ranges", "共用时间轴，各曲线独立量程")}
      </figcaption>
      <canvas
        ref={canvas}
        width={1200}
        height={344}
        aria-label={local("Derived waveforms and anomaly intervals", "衍生波形及异常区间")}
      />
      {waveforms.map((s, i) => (
        <div key={s.id} style={{ color: `var(${color(i)})` }}>
          {s.name}　{range(s).join(" … ")} {s.unit}
        </div>
      ))}
      {spans.map((s) => (
        <p key={s.id} class="analysis-warning">
          {s.label} · {s.startNs}–{s.endNs} ns · {s.detail}
        </p>
      ))}
    </figure>
  );
}
function range(trace: Trace) {
  let lo = Infinity,
    hi = -Infinity;
  for (const pt of trace.points)
    if (pt.value !== null && !pt.invalid && !pt.tentative) {
      lo = Math.min(lo, pt.value);
      hi = Math.max(hi, pt.value);
    }
  return Number.isFinite(lo) ? [lo, hi] : [0, 0];
}

function Frames({ table }: { table: FrameTable }) {
  const [page, setPage] = useState(0);
  const size = 50,
    start = page * size;
  return (
    <details open>
      <summary>
        {table.name} ({table.rows.length})
      </summary>
      <div class="analysis-scroll">
        <table>
          <thead>
            <tr>
              <th>t (ns)</th>
              {table.columns.map((k) => (
                <th key={k}>{k}</th>
              ))}
            </tr>
          </thead>
          <tbody>
            {table.rows.slice(start, start + size).map((r, index) => (
              <tr key={start + index}>
                <td>{r.tNs}</td>
                {table.columns.map((k) => (
                  <td key={k}>{JSON.stringify(r.cells[k]) ?? "—"}</td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {table.rows.length > size && (
        <div>
          <button type="button" disabled={!page} onClick={() => setPage(page - 1)}>
            ←
          </button>{" "}
          {page + 1} / {Math.ceil(table.rows.length / size)}{" "}
          <button
            type="button"
            disabled={start + size >= table.rows.length}
            onClick={() => setPage(page + 1)}
          >
            →
          </button>
        </div>
      )}
    </details>
  );
}

export function Results({ result }: { result: OperatorResult | DiffResult }) {
  if ("derived" in result) {
    const { derived: d } = result;
    return (
      <>
        <strong>
          {result.cacheHit
            ? local("Sidecar cache hit", "侧车缓存命中")
            : local("Computed", "已计算")}
        </strong>
        <p class="mono">{d.runId}</p>
        {(d.waveforms.length > 0 || d.spans.length > 0) && <Overlay derived={d} />}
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
        {d.tables.map((t) => (
          <Frames key={t.id} table={t} />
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
