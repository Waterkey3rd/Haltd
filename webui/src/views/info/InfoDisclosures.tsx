/**
 * Info secondary sections: Session details, Hardware/Provenance disclosures, and 6x5 Pack Matrix.
 */

import { useState } from "preact/hooks";
import { runHostAction } from "../../core/hostBridge";
import { Disclosure, KIT_ICONS, KitIcon, SimpleTable } from "../../kit/ui";
import { formatBytes } from "./core";
import {
  type InfoSnap,
  lInfo,
  type PackAxisStatusDto,
  type PackMatrixDto,
  type PackValidationDto,
} from "./MemoryMapView";

const AXIS_META: Record<PackAxisStatusDto["status"], [string, string, string]> = {
  verified: ["Verified", "已验证", "ok"],
  supportedUnverified: ["Unverified", "待验证", "warn"],
  previewOnly: ["Preview", "仅预览", "info"],
  unsupported: ["Unsupported", "不支持", "err"],
};
const AXES = ["identify", "connect", "uid", "debug", "flash"] as const;
const axisTip = (c: PackAxisStatusDto) =>
  c.status === "verified"
    ? c.evidence
    : c.status === "supportedUnverified"
      ? c.gap
      : c.status === "previewOnly"
        ? c.note
        : c.reason;

export function SessionDetails({ s }: { s: InfoSnap["session"] }) {
  const state = s.connected
    ? lInfo("Connected", "已连接")
    : s.daemonOnline
      ? lInfo("Daemon ready", "守护进程就绪")
      : lInfo("Offline", "离线");
  const caps = s.capabilities
    ? [
        s.capabilities.hss && "HSS",
        s.capabilities.nativeRtt && lInfo("Native RTT", "原生 RTT"),
        s.capabilities.flashBp && "FlashBP",
        s.capabilities.hwBreakpoints > 0 &&
          `${lInfo("HW BP", "硬件断点")} ${s.capabilities.hwBreakpoints}`,
      ].filter(Boolean)
    : [];
  const rows: Array<[string, string]> = [
    [lInfo("Daemon", "守护进程"), `${state}${s.probeKind ? ` (${s.probeKind})` : ""}`],
    [lInfo("Capabilities", "探针能力"), caps.length > 0 ? caps.join(", ") : "—"],
    ["serve.log", s.paths?.serveLog ?? "—"],
  ];
  return (
    <>
      {rows.map(([k, v]) => (
        <div key={k} class="hi-detail-kv">
          <span class="muted">{k}</span>
          <span class="mono trunc" title={v}>
            {v}
          </span>
        </div>
      ))}
      <div class="ui-row" style="flex-wrap:wrap;gap:6px 10px;margin-top:8px">
        <button type="button" class="ui-btn" onClick={() => runHostAction("openServeLog")}>
          <KitIcon path={KIT_ICONS.terminal} size={13} />
          {lInfo("Open log", "打开日志")}
        </button>
        <button type="button" class="ui-btn" onClick={() => runHostAction("copyDiagnostics")}>
          <KitIcon path={KIT_ICONS.copy} size={13} />
          {lInfo("Copy diagnostics", "复制诊断")}
        </button>
      </div>
    </>
  );
}

export function PackMatrixSection({
  matrix,
  validation,
  onValidate,
  defaultOpen,
}: {
  matrix: PackMatrixDto;
  validation: PackValidationDto | null;
  onValidate: (path: string) => void;
  defaultOpen?: boolean;
}) {
  const [packPath, setPackPath] = useState("");
  return (
    <Disclosure
      title={lInfo("Pack & 6×5 Backend Verification Matrix", "Pack 与 6 后端 × 5 轴硬件验证矩阵")}
      meta={`v${matrix.schemaVersion} · ${matrix.rows.length}×5`}
      defaultOpen={defaultOpen}
    >
      <p class="muted" style="margin:0 0 8px;font-size:11px;line-height:1.45">
        {matrix.policyNote}
      </p>
      <div style="overflow-x:auto;margin-bottom:10px">
        <SimpleTable
          cols={[
            { label: lInfo("Backend", "探针后端") },
            { label: lInfo("v2 Enabled", "v2 启用") },
            ...AXES.map((label) => ({ label })),
          ]}
          rows={matrix.rows.map((row) => (
            <tr key={row.backend} title={row.notes}>
              <td style="vertical-align:top">
                <div style="font-weight:600;white-space:nowrap">{row.displayName}</div>
                <div class="muted" style="font-size:10.5px;max-width:280px;line-height:1.35">
                  {row.notes}
                </div>
              </td>
              <td style="vertical-align:top">
                <span class={`ui-pill ${row.v2Enabled ? "ok" : "err"}`}>
                  {row.v2Enabled ? lInfo("On", "已开") : lInfo("Off", "关闭")}
                </span>
              </td>
              {AXES.map((axis) => {
                const [en, cn, tone] = AXIS_META[row[axis].status];
                return (
                  <td key={axis} style="vertical-align:top">
                    <span class={`ui-pill ${tone}`} title={axisTip(row[axis])}>
                      {lInfo(en, cn)}
                    </span>
                  </td>
                );
              })}
            </tr>
          ))}
        />
      </div>
      <form
        class="ui-row hi-pack-validate"
        onSubmit={(e) => {
          e.preventDefault();
          if (packPath.trim()) onValidate(packPath.trim());
        }}
      >
        <input
          type="text"
          name="packPath"
          value={packPath}
          placeholder={lInfo(
            "Declarative Pack manifest JSON path (.FLM rejected)…",
            "输入声明式 Pack 清单 JSON 路径（拒绝 .FLM）…",
          )}
          onInput={(e) => setPackPath((e.target as HTMLInputElement).value)}
        />
        <button type="submit" class="ui-btn">
          {lInfo("Validate Pack", "校验 Pack")}
        </button>
      </form>
      {validation &&
        (validation.ok && validation.pack ? (
          <div class="ui-col hi-pack-result is-ok" role="status">
            <strong>
              {validation.pack.id} v{validation.pack.version} ({validation.pack.family})
            </strong>
            <span class="mono">
              {validation.pack.chipCount} chips · {validation.pack.regionCount} regions · blake3{" "}
              {validation.pack.packDigestBlake3.slice(0, 16)}…
            </span>
          </div>
        ) : (
          <div class="ui-col hi-pack-result is-err" role="alert">
            <strong>{lInfo("Pack validation rejected", "Pack 校验拒绝")}</strong>
            <span>{validation.error}</span>
          </div>
        ))}
    </Disclosure>
  );
}

export function InfoDisclosures({
  snap,
  onValidatePack,
}: {
  snap: InfoSnap;
  onValidatePack: (path: string) => void;
}) {
  const p = snap.project;
  const prov: Array<[string, string, string]> = p
    ? [
        ["device", p.device ?? "—", p.provenance?.device ?? "default"],
        ["elf", p.elf ?? "—", p.provenance?.elf ?? "default"],
        [
          "probe",
          [p.probeKind, p.probeSelector].filter(Boolean).join(" ") || "auto",
          p.provenance?.probe ?? "default",
        ],
        ["interface", p.interface ?? "SWD", p.provenance?.interface ?? "default"],
        [
          "speedKhz",
          p.speedAuto ? "auto" : p.speedKhz ? `${p.speedKhz} kHz` : "4000 kHz",
          p.provenance?.speedKhz ?? "default",
        ],
        ["flash", p.flash ?? "changed", p.provenance?.flash ?? "default"],
        ["svd", p.svd ?? snap.svdResolvedPath ?? "—", p.provenance?.svd ?? "auto"],
        ["buildCommand", p.buildCommand ?? "—", p.provenance?.buildCommand ?? "default"],
      ]
    : [];

  return (
    <>
      <Disclosure
        title={lInfo("Hardware memory regions & postConnect", "硬件内存区与连接后配置")}
        meta={`${snap.target?.memoryRegions.length ?? 0} / ${snap.target?.overlay?.postConnect.length ?? 0}`}
      >
        {snap.target && (
          <>
            <SimpleTable
              class="hi-fixed-table"
              cols={[
                { label: lInfo("Region", "分区") },
                { label: lInfo("Kind", "类型") },
                { label: lInfo("Address range", "地址范围"), class: "num" },
                { label: lInfo("Capacity", "容量"), class: "num" },
              ]}
              rows={snap.target.memoryRegions.map((r) => (
                <tr key={`${r.name}-${r.start}`}>
                  <td>{r.name}</td>
                  <td>{r.kind}</td>
                  <td class="num mono muted">
                    0x{r.start.toString(16).padStart(8, "0")} - 0x
                    {r.end.toString(16).padStart(8, "0")}
                  </td>
                  <td class="num mono">{formatBytes(r.size)}</td>
                </tr>
              ))}
            />
            {snap.target.overlay && snap.target.overlay.postConnect.length > 0 && (
              <>
                <div class="muted" style="margin-top:8px;font-size:11px">
                  {lInfo("Post-connect register writes", "连接后寄存器写入")}
                </div>
                {snap.target.overlay.postConnect.map((reg) => (
                  <div key={reg.name} class="mono" style="font-size:11px;padding:1px 0">
                    {reg.name} 0x{reg.addr.toString(16).toUpperCase().padStart(8, "0")} |= 0x
                    {reg.set.toString(16).toUpperCase().padStart(8, "0")}
                  </div>
                ))}
              </>
            )}
            {snap.target.flashAlgorithms.length > 0 && (
              <div class="muted" style="margin-top:8px;font-size:11px">
                {lInfo("Flash algorithms", "Flash 算法")}: {snap.target.flashAlgorithms.join(", ")}
              </div>
            )}
          </>
        )}
      </Disclosure>

      <Disclosure title={lInfo("Effective configuration provenance", "生效配置与来源")}>
        {prov.length > 0 && (
          <>
            <SimpleTable
              class="hi-fixed-table"
              cols={[
                { label: lInfo("Field", "字段") },
                { label: lInfo("Value", "生效值") },
                { label: lInfo("Source", "来源") },
              ]}
              rows={prov.map(([k, v, src]) => (
                <tr key={k}>
                  <td class="mono">{k}</td>
                  <td class="mono trunc" title={v}>
                    {v}
                  </td>
                  <td class="muted mono">{src}</td>
                </tr>
              ))}
            />
            <div class="ui-row" style="gap:10px;margin-top:8px">
              {(["project", "local"] as const).map((which) => (
                <button
                  key={which}
                  type="button"
                  class="ui-link"
                  onClick={() => runHostAction("openYaml", { which })}
                >
                  {lInfo(`Open .haltd/${which}.yaml`, `打开 .haltd/${which}.yaml`)}
                </button>
              ))}
            </div>
          </>
        )}
      </Disclosure>

      <Disclosure title={lInfo("Daemon capabilities & diagnostics", "守护进程与诊断")}>
        <SessionDetails s={snap.session} />
      </Disclosure>

      {snap.packMatrix && (
        <PackMatrixSection
          matrix={snap.packMatrix}
          validation={snap.packValidation}
          onValidate={onValidatePack}
        />
      )}
    </>
  );
}
