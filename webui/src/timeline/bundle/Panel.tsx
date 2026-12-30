import { useEffect, useState } from "preact/hooks";
import type { Client } from "../../client";
import { getLocale } from "../../i18n";
import { SimpleTable } from "../../kit/ui";
import type { RunEntry } from "../../protocol";
import { l, ModalShell, openModalDialog, RunsDatalist, useBusyAction } from "../analysis/modalKit";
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

const COMPAT_BADGE = {
  fullRecomputable: ["ok", "Full Recomputable", "完全可重算 · fullRecomputable"],
  partiallyReadable: ["warn", "Partially Readable", "部分可读 · partiallyReadable"],
  unreadable: ["err", "Unreadable", "不可读 · unreadable"],
} as const;

function CompatCard(p: { path: string; reply: BundleInspectReply; onCopy: (cmd: string) => void }) {
  const zh = getLocale() === "zh-CN";
  const c = p.reply.compat;
  const cls = c.readability.class;
  const [tone, en, cn] = COMPAT_BADGE[cls];
  const cliCmd = buildCompatCliCommand(p.path);
  return (
    <div class="modal-card-box">
      <div class="ui-row" style="flex-wrap:wrap;gap:8px">
        <span class={`ui-pill ${tone} is-${cls}`} data-compat-class={cls}>
          {l(en, cn)}
        </span>
        <span class="mono">
          {c.artifactKind} · v{c.detectedFormatVersion ?? c.readerFormatVersion} · {c.totalSamples}{" "}
          {l("samples", "样本")} · {c.segmentCount} {l("seg(s)", "段")}
        </span>
      </div>
      <p class="muted" style="font-size:12px;margin:0">
        {c.inputUntouched
          ? l(
              "Input verified byte-identical (zero disk writes).",
              "原始输入已校验逐字节未改（只读零写盘）。",
            )
          : l(
              "Warning: input files changed during inspection!",
              "警告：检查期间输入文件发生变化！",
            )}
        {p.reply.manifest
          ? ` · Bundle v${p.reply.manifest.bundleFormatVersion} · executesCode=${String(p.reply.manifest.executesCode)}`
          : ""}
      </p>
      {c.readability.class === "partiallyReadable" && (
        <div class="modal-list-block">
          {c.readability.droppedTailBytes > 0 && (
            <p class="analysis-warning">
              {l("Truncated tail discarded", "截尾丢弃字节")}: {c.readability.droppedTailBytes} B
            </p>
          )}
          {c.readability.reasons.length > 0 && (
            <p class="mono">
              {l("Reasons", "原因")}: {c.readability.reasons.join(", ")}
            </p>
          )}
          {c.missingResources.length > 0 && (
            <ul>
              {c.missingResources.map((m, i) => (
                <li key={`${m.kind}-${i}`}>{formatMissingResource(m, zh)}</li>
              ))}
            </ul>
          )}
        </div>
      )}
      {c.readability.class === "unreadable" && (
        <div role="alert">
          <strong>{c.readability.errorKind}</strong>: {c.readability.detail}
        </div>
      )}
      <div class="ui-row bundle-cli-row">
        <code class="mono">{cliCmd}</code>
        <button type="button" name="copyCli" onClick={() => p.onCopy(cliCmd)}>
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
  const [copiedNote, setCopiedNote] = useState("");
  const [inspectReply, setInspectReply] = useState<BundleInspectReply | null>(null);
  const [inspectedPath, setInspectedPath] = useState("");
  const [previewKey, setPreviewKey] = useState("");
  const [redaction, setRedaction] = useState<RedactionReportDto | null>(null);
  const [exported, setExported] = useState<BundleManifestDto | null>(null);
  const { busy, error, run } = useBusyAction();

  const makeKey = (src: string, tok: string) =>
    JSON.stringify({ sourceDir: src, stripPaths, elfAvailable, tokens: parseTokens(tok) });
  const canConfirm = Boolean(
    redaction && previewKey === makeKey(sourceDir.trim(), tokens) && outputDir.trim(),
  );

  const runInspect = (target: string) => {
    const trimmed = target.trim();
    if (!trimmed) return;
    void run(async () => {
      setInspectReply(await inspectArtifactCompat(client, trimmed));
      setInspectedPath(trimmed);
    });
  };
  useEffect(() => {
    if (initialDir.trim()) runInspect(initialDir);
  }, [initialDir]);

  return (
    <ModalShell
      title={l("Offline Bundle v1 & Compat Inspect", "脱敏 Bundle 导出与跨版本兼容诊断")}
      tag="executesCode=false"
      onClose={close}
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          if (busy || client.channel !== "v2") return;
          const fd = new FormData(e.currentTarget);
          const src = String(fd.get("sourceRunDir") ?? sourceDir).trim();
          const tok = String(fd.get("redactTokens") ?? tokens);
          const out =
            String(fd.get("outputDir") ?? outputDir).trim() || defaultBundleOutputDir(src);
          setSourceDir(src);
          setTokens(tok);
          setOutputDir(out);
          setExported(null);
          void run(async () => {
            setRedaction(
              await previewBundleRedaction(client, {
                sourceRunDir: src,
                elfAvailable,
                stripAbsolutePaths: stripPaths,
                redactTokens: parseTokens(tok),
              }),
            );
            setPreviewKey(makeKey(src, tok));
          });
        }}
      >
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
                if (!outputDir || outputDir === defaultBundleOutputDir(sourceDir))
                  setOutputDir(defaultBundleOutputDir(v));
              }}
              placeholder="/path/to/run_…"
            />
          </label>
          <RunsDatalist id="bundle-runs" runs={runs} />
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
            disabled={!canConfirm || busy}
            onClick={() => {
              if (!canConfirm || busy) return;
              void run(async () => {
                const out = outputDir.trim();
                setExported(
                  await exportRedactedBundle(client, {
                    sourceRunDir: sourceDir.trim(),
                    outputDir: out,
                    elfAvailable,
                    stripAbsolutePaths: stripPaths,
                    redactTokens: parseTokens(tokens),
                  }),
                );
                setInspectReply(await inspectArtifactCompat(client, out));
                setInspectPath(out);
                setInspectedPath(out);
              });
            }}
          >
            {l("2. Confirm & Export Bundle v1", "2. 确认并导出 Bundle v1")}
          </button>
        </fieldset>
      </form>

      <section aria-busy={busy}>
        <form
          class="modal-inline-form"
          style="margin-bottom:12px"
          onSubmit={(e) => {
            e.preventDefault();
            const raw = String(new FormData(e.currentTarget).get("inspectDir") ?? inspectPath);
            setInspectPath(raw);
            runInspect(raw);
          }}
        >
          <input
            name="inspectDir"
            list="bundle-runs"
            style="flex:1"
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
        {error && <div role="alert">{error}</div>}
        {copiedNote && (
          <p class="muted" style="font-size:12px;margin:0">
            {copiedNote}
          </p>
        )}
        {inspectReply && (
          <CompatCard
            path={inspectedPath}
            reply={inspectReply}
            onCopy={(cmd) => {
              void navigator.clipboard?.writeText(cmd).catch(() => undefined);
              setCopiedNote(l(`Copied: ${cmd}`, `已复制命令：${cmd}`));
            }}
          />
        )}
        {redaction && (
          <div class="modal-card-box" data-redaction-preview>
            <strong>
              {l(
                `Redaction Preview (${redaction.entries.length} field(s))`,
                `脱敏字段预览（${redaction.entries.length} 项）`,
              )}
            </strong>
            {redaction.entries.length === 0 ? (
              <p class="muted" style="font-size:12px;margin:0">
                {l(
                  "No sensitive paths or tokens matched; safe to confirm export.",
                  "未命中需替换的敏感路径或口令，可确认导出。",
                )}
              </p>
            ) : (
              <div class="analysis-scroll">
                <SimpleTable
                  class="mono"
                  cols={[
                    { label: l("Field", "字段") },
                    { label: l("Original", "原值预览") },
                    { label: l("Redacted", "脱敏后") },
                    { label: l("Reason", "规则") },
                  ]}
                  rows={redaction.entries.map((entry, idx) => (
                    <tr key={`${entry.field}-${idx}`}>
                      <td>{entry.field}</td>
                      <td>{entry.originalPreview}</td>
                      <td>{entry.redactedValue}</td>
                      <td>{entry.reason}</td>
                    </tr>
                  ))}
                />
              </div>
            )}
          </div>
        )}
        {exported && (
          <div class="modal-card-box is-exported" role="status">
            <strong>
              {l("Bundle v1 exported", "Bundle v1 已导出")} ({exported.files.length}{" "}
              {l("files", "个文件")})
            </strong>
            <p class="mono">
              bundleFormatVersion={exported.bundleFormatVersion} · executesCode=
              {String(exported.executesCode)} · redactions={exported.redaction.entries.length}
            </p>
          </div>
        )}
      </section>
    </ModalShell>
  );
}

export function showBundleCompat(client: Client, runs: RunEntry[], dir = ""): void {
  openModalDialog(client, "run-analysis bundle-dialog", (_dialog, close) => (
    <BundlePanel client={client} runs={runs} initialDir={dir} close={close} />
  ));
}
