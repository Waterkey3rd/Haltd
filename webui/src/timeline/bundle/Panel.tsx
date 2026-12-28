import { render } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { Client } from "../../client";
import { getLocale } from "../../i18n";
import type { RunEntry } from "../previewHistory";
import {
  type BundleInspectReply,
  type BundleManifestDto,
  buildCompatCliCommand,
  defaultBundleOutputDir,
  exportRedactedBundle,
  formatMissingResource,
  inspectArtifactCompat,
  parseTokens,
  previewBundleRedaction,
  type RedactionReportDto,
} from "./model";
import "../analysis/analysis.css";
import "./bundle.css";

const l = (en: string, zh: string) => (getLocale() === "zh-CN" ? zh : en);

function CompatCard({
  path,
  reply,
  onCopy,
}: {
  path: string;
  reply: BundleInspectReply;
  onCopy: (cmd: string) => void;
}) {
  const zh = getLocale() === "zh-CN";
  const c = reply.compat;
  const cls = c.readability.class;
  const badgeText =
    cls === "fullRecomputable"
      ? l("Full Recomputable", "完全可重算 · fullRecomputable")
      : cls === "partiallyReadable"
        ? l("Partially Readable", "部分可读 · partiallyReadable")
        : l("Unreadable", "不可读 · unreadable");
  const cliCmd = buildCompatCliCommand(path);

  return (
    <div class="bundle-card">
      <div class="bundle-badge-row">
        <span class={`bundle-badge is-${cls}`} data-compat-class={cls}>
          {badgeText}
        </span>
        <span class="mono">
          {c.artifactKind} · v{c.detectedFormatVersion ?? c.readerFormatVersion} · {c.totalSamples}{" "}
          {l("samples", "样本")} · {c.segmentCount} {l("seg(s)", "段")}
        </span>
      </div>

      <p class="bundle-meta">
        {c.inputUntouched
          ? l(
              "Input verified byte-identical (zero disk writes).",
              "原始输入已校验逐字节未改（只读零写盘）。",
            )
          : l(
              "Warning: input files changed during inspection!",
              "警告：检查期间输入文件发生变化！",
            )}
        {reply.manifest
          ? ` · Bundle v${reply.manifest.bundleFormatVersion} · executesCode=${String(reply.manifest.executesCode)}`
          : ""}
      </p>

      {c.readability.class === "partiallyReadable" ? (
        <div class="bundle-defects">
          {c.readability.droppedTailBytes > 0 ? (
            <p class="analysis-warning">
              {l("Truncated tail discarded", "截尾丢弃字节")}: {c.readability.droppedTailBytes} B
            </p>
          ) : null}
          {c.readability.reasons.length > 0 ? (
            <p class="mono">
              {l("Reasons", "原因")}: {c.readability.reasons.join(", ")}
            </p>
          ) : null}
          {c.missingResources.length > 0 ? (
            <ul>
              {c.missingResources.map((m, i) => (
                <li key={`${m.kind}-${i}`}>{formatMissingResource(m, zh)}</li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}

      {c.readability.class === "unreadable" ? (
        <div role="alert">
          <strong>{c.readability.errorKind}</strong>: {c.readability.detail}
        </div>
      ) : null}

      <div class="bundle-cli-row">
        <code class="mono">{cliCmd}</code>
        <button type="button" name="copyCli" onClick={() => onCopy(cliCmd)}>
          {l("Copy CLI", "复制 CLI 复核命令")}
        </button>
      </div>
    </div>
  );
}

function BundlePanel({
  client,
  runs,
  initialDir,
  close,
}: {
  client: Client;
  runs: RunEntry[];
  initialDir: string;
  close: () => void;
}) {
  const [inspectPath, setInspectPath] = useState(initialDir);
  const [sourceDir, setSourceDir] = useState(initialDir);
  const [outputDir, setOutputDir] = useState(defaultBundleOutputDir(initialDir));
  const [tokens, setTokens] = useState("");
  const [stripPaths, setStripPaths] = useState(true);
  const [elfAvailable, setElfAvailable] = useState(false);

  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copiedNote, setCopiedNote] = useState("");
  const [inspectReply, setInspectReply] = useState<BundleInspectReply | null>(null);
  const [inspectedPath, setInspectedPath] = useState("");
  const [previewKey, setPreviewKey] = useState("");
  const [redaction, setRedaction] = useState<RedactionReportDto | null>(null);
  const [exported, setExported] = useState<BundleManifestDto | null>(null);

  const currentExportKey = JSON.stringify({
    sourceDir: sourceDir.trim(),
    stripPaths,
    elfAvailable,
    tokens: parseTokens(tokens),
  });
  const canConfirmExport = Boolean(
    redaction && previewKey === currentExportKey && outputDir.trim(),
  );

  const runInspect = async (target: string) => {
    const trimmed = target.trim();
    if (!trimmed) return;
    setError("");
    setBusy(true);
    try {
      const res = await inspectArtifactCompat(client, trimmed);
      setInspectReply(res);
      setInspectedPath(trimmed);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    if (initialDir.trim()) void runInspect(initialDir);
  }, [initialDir]);

  const onPreviewRedaction = async (e: Event) => {
    e.preventDefault();
    if (busy || client.channel !== "preview") return;
    const fd = new FormData(e.currentTarget as HTMLFormElement);
    const src = String(fd.get("sourceRunDir") ?? sourceDir).trim();
    const tok = String(fd.get("redactTokens") ?? tokens);
    const out = String(fd.get("outputDir") ?? outputDir).trim() || defaultBundleOutputDir(src);
    setSourceDir(src);
    setTokens(tok);
    setOutputDir(out);
    setError("");
    setExported(null);
    setBusy(true);
    try {
      const rep = await previewBundleRedaction(client, {
        sourceRunDir: src,
        elfAvailable,
        stripAbsolutePaths: stripPaths,
        redactTokens: parseTokens(tok),
      });
      setRedaction(rep);
      setPreviewKey(
        JSON.stringify({
          sourceDir: src,
          stripPaths,
          elfAvailable,
          tokens: parseTokens(tok),
        }),
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const onConfirmExport = async () => {
    if (!canConfirmExport || busy) return;
    setError("");
    setBusy(true);
    try {
      const manifest = await exportRedactedBundle(client, {
        sourceRunDir: sourceDir.trim(),
        outputDir: outputDir.trim(),
        elfAvailable,
        stripAbsolutePaths: stripPaths,
        redactTokens: parseTokens(tokens),
      });
      setExported(manifest);
      const inspected = await inspectArtifactCompat(client, outputDir.trim());
      setInspectPath(outputDir.trim());
      setInspectedPath(outputDir.trim());
      setInspectReply(inspected);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const onCopyCli = (cmd: string) => {
    if (navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(cmd).catch(() => undefined);
    }
    setCopiedNote(l(`Copied: ${cmd}`, `已复制命令：${cmd}`));
  };

  return (
    <>
      <header>
        <h2>{l("Offline Bundle v1 & Compat Inspect", "脱敏 Bundle 导出与跨版本兼容诊断")}</h2>
        <span>executesCode=false</span>
        <button type="button" onClick={close}>
          {l("Close", "关闭")}
        </button>
      </header>
      <div class="analysis-body">
        <form onSubmit={onPreviewRedaction}>
          <fieldset disabled={busy}>
            <strong>{l("Step 1–2: Export Redacted Bundle v1", "两步导出脱敏 Bundle v1")}</strong>
            <label>
              {l("Source Run directory", "源 Run 目录")}
              <input
                name="sourceRunDir"
                list="bundle-runs"
                required
                value={sourceDir}
                onInput={(e) => {
                  const v = e.currentTarget.value;
                  setSourceDir(v);
                  if (!outputDir || outputDir === defaultBundleOutputDir(sourceDir)) {
                    setOutputDir(defaultBundleOutputDir(v));
                  }
                }}
                placeholder="/path/to/run_…"
              />
            </label>
            <datalist id="bundle-runs">
              {runs.map((r) => (
                <option key={r.dir} value={r.dir}>
                  {r.runId}
                </option>
              ))}
            </datalist>
            <label>
              {l("Output Bundle directory", "目标 Bundle 目录")}
              <input
                name="outputDir"
                required
                value={outputDir}
                onInput={(e) => setOutputDir(e.currentTarget.value)}
                placeholder="/path/to/bundle_v1"
              />
            </label>
            <label>
              {l("Redact sensitive tokens (comma-separated)", "脱敏敏感词（逗号分隔，如序列号）")}
              <input
                name="redactTokens"
                value={tokens}
                onInput={(e) => setTokens(e.currentTarget.value)}
                placeholder="SN-602710142, host-name"
              />
            </label>
            <label class="analysis-check">
              <input
                type="checkbox"
                checked={stripPaths}
                onChange={(e) => setStripPaths(e.currentTarget.checked)}
              />
              {l("Strip absolute host paths", "脱敏绝对源码路径")}
            </label>
            <label class="analysis-check">
              <input
                type="checkbox"
                checked={elfAvailable}
                onChange={(e) => setElfAvailable(e.currentTarget.checked)}
              />
              {l("Mark ELF available alongside bundle", "标记随包提供 ELF（默认缺 ELF）")}
            </label>
            <button type="submit" name="previewRedaction">
              {l("1. Preview Redaction", "1. 预览脱敏字段")}
            </button>
            <button
              type="button"
              name="confirmExport"
              class="btn-primary"
              disabled={!canConfirmExport || busy}
              onClick={() => void onConfirmExport()}
            >
              {l("2. Confirm & Export Bundle v1", "2. 确认并导出 Bundle v1")}
            </button>
          </fieldset>
        </form>

        <section aria-busy={busy}>
          <form
            class="bundle-inspect-bar"
            onSubmit={(e) => {
              e.preventDefault();
              const raw = String(new FormData(e.currentTarget).get("inspectDir") ?? inspectPath);
              setInspectPath(raw);
              void runInspect(raw);
            }}
          >
            <input
              name="inspectDir"
              list="bundle-runs"
              value={inspectPath}
              onInput={(e) => setInspectPath(e.currentTarget.value)}
              placeholder={l(
                "Run, Bundle, or .hlrec3 path to inspect read-only…",
                "输入 Run / Bundle / .hlrec3 路径执行只读兼容检查…",
              )}
            />
            <button type="submit" name="runInspect" disabled={busy}>
              {l("Compat Inspect", "兼容诊断")}
            </button>
          </form>

          {error ? <div role="alert">{error}</div> : null}
          {copiedNote ? <p class="bundle-meta">{copiedNote}</p> : null}

          {inspectReply ? (
            <CompatCard path={inspectedPath} reply={inspectReply} onCopy={onCopyCli} />
          ) : null}

          {redaction ? (
            <div class="bundle-card" data-redaction-preview>
              <strong>
                {l(
                  `Redaction Preview (${redaction.entries.length} field(s))`,
                  `脱敏字段预览（${redaction.entries.length} 项）`,
                )}
              </strong>
              {redaction.entries.length === 0 ? (
                <p class="bundle-meta">
                  {l(
                    "No sensitive paths or tokens matched; safe to confirm export.",
                    "未命中需替换的敏感路径或口令，可确认导出。",
                  )}
                </p>
              ) : (
                <div class="analysis-scroll">
                  <table>
                    <thead>
                      <tr>
                        <th>{l("Field", "字段")}</th>
                        <th>{l("Original", "原值预览")}</th>
                        <th>{l("Redacted", "脱敏后")}</th>
                        <th>{l("Reason", "规则")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {redaction.entries.map((entry, idx) => (
                        <tr key={`${entry.field}-${idx}`}>
                          <td>{entry.field}</td>
                          <td>{entry.originalPreview}</td>
                          <td>{entry.redactedValue}</td>
                          <td>{entry.reason}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          ) : null}

          {exported ? (
            <div class="bundle-card is-exported" role="status">
              <strong>
                {l("Bundle v1 exported", "Bundle v1 已导出")} ({exported.files.length}{" "}
                {l("files", "个文件")})
              </strong>
              <p class="mono">
                bundleFormatVersion={exported.bundleFormatVersion} · executesCode=
                {String(exported.executesCode)} · redactions={exported.redaction.entries.length}
              </p>
            </div>
          ) : null}
        </section>
      </div>
    </>
  );
}

export function showBundleCompat(client: Client, runs: RunEntry[], dir = ""): void {
  if (client.channel !== "preview") return;
  const dialog = document.createElement("dialog");
  dialog.className = "run-analysis bundle-dialog";
  dialog.onclose = () => {
    render(null, dialog);
    dialog.remove();
  };
  document.body.append(dialog);
  render(
    <BundlePanel client={client} runs={runs} initialDir={dir} close={() => dialog.close()} />,
    dialog,
  );
  dialog.showModal();
}
