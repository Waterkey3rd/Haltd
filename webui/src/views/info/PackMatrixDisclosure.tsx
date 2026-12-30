import { useState } from "preact/hooks";
import { KitIcon } from "../../kit/ui";
import type {
  InfoWebviewMessage,
  PackAxisStatusDto,
  PackSupportMatrixDto,
  PackValidationResultDto,
} from "../../shared/infoProtocol";
import type { InfoLocale } from "./i18n";

const AXIS_META: Record<PackAxisStatusDto["status"], [string, string, string]> = {
  verified: ["Verified", "已验证", "is-verified"],
  supportedUnverified: ["Unverified", "待验证", "is-unverified"],
  previewOnly: ["Preview", "仅预览", "is-preview"],
  unsupported: ["Unsupported", "不支持", "is-unsupported"],
};

const axisTip = (c: PackAxisStatusDto) =>
  c.status === "verified"
    ? c.evidence
    : c.status === "supportedUnverified"
      ? c.gap
      : c.status === "previewOnly"
        ? c.note
        : c.reason;

export function PackMatrixDisclosure({
  matrix,
  validation,
  locale,
  post,
  defaultOpen,
}: {
  matrix: PackSupportMatrixDto;
  validation?: PackValidationResultDto | null;
  locale: InfoLocale;
  post: (msg: InfoWebviewMessage) => void;
  defaultOpen?: boolean;
}) {
  const zh = locale === "zh-CN";
  const [packPath, setPackPath] = useState("");
  const AXES = ["identify", "connect", "uid", "debug", "flash"] as const;

  return (
    <details class="hi-disclosure hi-pack-matrix" open={defaultOpen}>
      <summary>
        <KitIcon path="M6 4l4 4-4 4" size={12} class="hi-chevron" />
        <span>
          {zh ? "Pack 与 6 后端 × 5 轴硬件验证矩阵" : "Pack & 6×5 Backend Verification Matrix"}
        </span>
        <span class="hi-muted hi-mono">
          v{matrix.schemaVersion} · {matrix.rows.length}×5
        </span>
      </summary>
      <div class="hi-disclosure-body">
        <p class="hi-pack-policy">{matrix.policyNote}</p>
        <div class="hi-pack-scroll">
          <table class="hi-table hi-pack-table">
            <thead>
              <tr>
                <th>{zh ? "探针后端" : "Backend"}</th>
                <th>{zh ? "v2 启用" : "v2 Enabled"}</th>
                {AXES.map((a) => (
                  <th key={a}>{a}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {matrix.rows.map((row) => (
                <tr key={row.backend} title={row.notes}>
                  <td>
                    <div class="hi-pack-name">{row.displayName}</div>
                    <div class="hi-pack-note">{row.notes}</div>
                  </td>
                  <td>
                    <span
                      class={`hi-axis-pill ${row.v2Enabled ? "is-verified" : "is-unsupported"}`}
                    >
                      {row.v2Enabled ? (zh ? "已开" : "On") : zh ? "关闭" : "Off"}
                    </span>
                  </td>
                  {AXES.map((axis) => {
                    const cell = row[axis];
                    const [en, cn, tone] = AXIS_META[cell.status];
                    return (
                      <td key={axis}>
                        <span class={`hi-axis-pill ${tone}`} title={axisTip(cell)}>
                          {zh ? cn : en}
                        </span>
                      </td>
                    );
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>

        <form
          class="hi-pack-validate"
          onSubmit={(e) => {
            e.preventDefault();
            const raw = String(new FormData(e.currentTarget).get("packPath") ?? packPath).trim();
            if (raw) post({ type: "validatePack", path: raw });
          }}
        >
          <input
            type="text"
            name="packPath"
            value={packPath}
            placeholder={
              zh
                ? "输入声明式 Pack 清单 JSON 路径（拒绝 .FLM）…"
                : "Declarative Pack manifest JSON path (.FLM rejected)…"
            }
            onInput={(e) => setPackPath(e.currentTarget.value)}
          />
          <button type="submit" class="hi-ghost-btn">
            {zh ? "校验 Pack" : "Validate Pack"}
          </button>
        </form>

        {validation &&
          (validation.ok && validation.pack ? (
            <div class="hi-pack-result is-ok" role="status">
              <strong>
                {validation.pack.id} v{validation.pack.version} ({validation.pack.family})
              </strong>
              <span class="hi-mono">
                {validation.pack.chipCount} chips · {validation.pack.regionCount} regions · blake3{" "}
                {validation.pack.packDigestBlake3.slice(0, 16)}…
              </span>
            </div>
          ) : (
            <div class="hi-pack-result is-err" role="alert">
              <strong>{zh ? "Pack 校验拒绝" : "Pack validation rejected"}</strong>
              <span>{validation.error}</span>
            </div>
          ))}
      </div>
    </details>
  );
}
