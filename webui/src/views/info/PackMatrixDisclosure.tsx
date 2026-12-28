import { useState } from "preact/hooks";
import { KitIcon } from "../../kit/ui";
import type {
  InfoWebviewMessage,
  PackAxisStatusDto,
  PackSupportMatrixDto,
  PackValidationResultDto,
} from "../../shared/infoProtocol";
import type { InfoLocale } from "./i18n";
import "./packMatrix.css";

const CHEVRON_RIGHT = "M6 4l4 4-4 4";

function axisDetail(cell: PackAxisStatusDto): { badge: string; tone: string; tip: string } {
  switch (cell.status) {
    case "verified":
      return { badge: "Verified", tone: "is-verified", tip: cell.evidence };
    case "supportedUnverified":
      return { badge: "Unverified", tone: "is-unverified", tip: cell.gap };
    case "previewOnly":
      return { badge: "Preview", tone: "is-preview", tip: cell.note };
    case "unsupported":
      return { badge: "Unsupported", tone: "is-unsupported", tip: cell.reason };
  }
}

function localizedBadge(status: PackAxisStatusDto["status"], zh: boolean): string {
  if (!zh)
    return axisDetail({ status, evidence: "", gap: "", note: "", reason: "" } as PackAxisStatusDto)
      .badge;
  switch (status) {
    case "verified":
      return "已验证";
    case "supportedUnverified":
      return "待验证";
    case "previewOnly":
      return "仅预览";
    case "unsupported":
      return "不支持";
  }
}

export function PackMatrixDisclosure(props: {
  matrix: PackSupportMatrixDto;
  validation?: PackValidationResultDto | null;
  locale: InfoLocale;
  post: (msg: InfoWebviewMessage) => void;
  defaultOpen?: boolean;
}) {
  const { matrix, validation, locale, post, defaultOpen } = props;
  const zh = locale === "zh-CN";
  const [packPath, setPackPath] = useState("");

  return (
    <details class="hi-disclosure hi-pack-matrix" open={defaultOpen}>
      <summary>
        <KitIcon path={CHEVRON_RIGHT} size={12} class="hi-chevron" />
        <span>
          {zh
            ? "Pack 与 6 后端 × 5 轴硬件验证矩阵 (Preview)"
            : "Pack & 6×5 Backend Verification Matrix (Preview)"}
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
                <th>{zh ? "预览" : "Preview"}</th>
                <th>identify</th>
                <th>connect</th>
                <th>uid</th>
                <th>debug</th>
                <th>flash</th>
              </tr>
            </thead>
            <tbody>
              {matrix.rows.map((row) => {
                const axes: Array<[string, PackAxisStatusDto]> = [
                  ["identify", row.identify],
                  ["connect", row.connect],
                  ["uid", row.uid],
                  ["debug", row.debug],
                  ["flash", row.flash],
                ];
                return (
                  <tr key={row.backend} title={row.notes}>
                    <td>
                      <div class="hi-pack-name">{row.displayName}</div>
                      <div class="hi-pack-note">{row.notes}</div>
                    </td>
                    <td>
                      <span
                        class={`hi-axis-pill ${row.previewChannelEnabled ? "is-verified" : "is-unsupported"}`}
                      >
                        {row.previewChannelEnabled ? (zh ? "已开" : "On") : zh ? "关闭" : "Off"}
                      </span>
                    </td>
                    {axes.map(([axis, cell]) => {
                      const info = axisDetail(cell);
                      return (
                        <td key={axis}>
                          <span class={`hi-axis-pill ${info.tone}`} title={info.tip}>
                            {localizedBadge(cell.status, zh)}
                          </span>
                        </td>
                      );
                    })}
                  </tr>
                );
              })}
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

        {validation ? (
          validation.ok && validation.pack ? (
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
          )
        ) : null}
      </div>
    </details>
  );
}
