/**
 * Info secondary sections: Session details, Freeze-on-halt peripheral picker,
 * Hardware/Provenance/Daemon disclosures, and 6x5 Pack Verification Matrix.
 */

import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { runHostAction } from "../../core/hostBridge";
import { getLocale } from "../../i18n";
import { KitIcon } from "../../kit/ui";
import type { FreezePeripheralDto } from "../../protocol";
import {
  categorizePeripheral,
  formatBytes,
  groupFreezePeripherals,
  quickFreezePresets,
} from "./core";
import type {
  InfoSnap,
  PackAxisStatusDto,
  PackMatrixDto,
  PackValidationDto,
} from "./MemoryMapView";

export const INFO_ICONS = {
  refresh: "M13 8a5 5 0 1 1-1.35-3.4M13.2 2.6v2.9h-2.9",
  sliders: "M3 4h10M3 8h10M3 12h10M6 2.5v3M10 6.5v3M7 10.5v3",
  fileCode: "M4 2h5.5L13 5.5V14H4V2zM9 2v4h4",
  lan: "M2.5 11.5h11M8 8.5v3M4.5 4h7v4.5h-7z",
  chip: "M5 5h6v6H5zM7 2v3M9 2v3M7 11v3M9 11v3M2 7h3M2 9h3M11 7h3M11 9h3",
  chevronDown: "M4 6l4 4 4-4",
  chevronRight: "M6 4l4 4-4 4",
  build: "M3 13l4-4M10.5 3.5l2 2-5.5 5.5-2-2z",
  plus: "M8 3.5v9M3.5 8h9",
  close: "M4.5 4.5l7 7M11.5 4.5l-7 7",
  check: "M3.5 8.5l3 3 6-6.5",
  search: "M7 2.5a4.5 4.5 0 1 0 0 9 4.5 4.5 0 0 0 0-9zM10.5 10.5L13.5 13.5",
  download: "M8 2.5v7.5M5 7l3 3 3-3M3 12.5h10",
  terminal: "M3 4.5l3.5 3.5L3 11.5M8 11.5h5",
  copy: "M5.5 5.5h7v8h-7zM3.5 10.5h-1v-8h7v1",
  eye: "M2 8s2.5-4 6-4 6 4 6 4-2.5 4-6 4-6-4-6-4zM8 6.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3z",
};

export const lInfo = (en: string, zh: string) => (getLocale() === "zh-CN" ? zh : en);

const AXIS_META: Record<PackAxisStatusDto["status"], [string, string, string]> = {
  verified: ["Verified", "已验证", "is-verified"],
  supportedUnverified: ["Unverified", "待验证", "is-unverified"],
  previewOnly: ["Preview", "仅预览", "is-preview"],
  unsupported: ["Unsupported", "不支持", "is-unsupported"],
};

export function SessionDetails({ s }: { s: InfoSnap["session"] }) {
  const stateText = s.connected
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
  const lines: Array<[string, string]> = [
    [lInfo("Daemon", "守护进程"), `${stateText}${s.probeKind ? ` (${s.probeKind})` : ""}`],
    [lInfo("Capabilities", "探针能力"), caps.length > 0 ? caps.join(", ") : "—"],
    ["serve.log", s.paths?.serveLog ?? "—"],
  ];
  return (
    <>
      {lines.map(([k, v]) => (
        <div key={k} class="hi-detail-kv">
          <span class="hi-muted">{k}</span>
          <span class="hi-mono hi-truncate" title={v}>
            {v}
          </span>
        </div>
      ))}
      <div class="hi-inline-actions">
        <button type="button" class="hi-ghost-btn" onClick={() => runHostAction("openServeLog")}>
          <KitIcon path={INFO_ICONS.terminal} size={13} />
          <span>{lInfo("Open log", "打开日志")}</span>
        </button>
        <button type="button" class="hi-ghost-btn" onClick={() => runHostAction("copyDiagnostics")}>
          <KitIcon path={INFO_ICONS.copy} size={13} />
          <span>{lInfo("Copy diagnostics", "复制诊断")}</span>
        </button>
      </div>
    </>
  );
}

export function FreezePickerStrip({
  available,
  selected,
  hasOverlay,
  onChange,
}: {
  available: FreezePeripheralDto[];
  selected: string[];
  hasOverlay: boolean;
  onChange: (next: string[]) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [pos, setPos] = useState({ left: 8, top: 8, width: 280 });
  const popRef = useRef<HTMLDivElement>(null);
  const btnRef = useRef<HTMLButtonElement>(null);
  const selectedSet = useMemo(() => new Set(selected), [selected]);
  const sorted = useMemo(
    () =>
      [...selectedSet].sort((a, b) =>
        a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" }),
      ),
    [selectedSet],
  );

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node | null;
      if (!popRef.current?.contains(t) && !btnRef.current?.contains(t)) setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  if (!hasOverlay) {
    return (
      <span class="hi-muted">
        {lInfo("No built-in DBGMCU freeze map for this device", "该型号无内置 DBGMCU 冻结表")}
      </span>
    );
  }
  const toggle = (name: string) => {
    const next = new Set(selectedSet);
    if (next.has(name)) next.delete(name);
    else next.add(name);
    onChange([...next]);
  };
  const q = query.trim().toLowerCase();
  const groups = groupFreezePeripherals(
    q
      ? available.filter(
          (p) =>
            p.name.toLowerCase().includes(q) ||
            p.addr.toString(16).includes(q) ||
            categorizePeripheral(p.name).includes(q),
        )
      : available,
  );
  const presets = quickFreezePresets(available);

  return (
    <div class="hi-freeze-strip">
      {sorted.length === 0 ? (
        <span class="hi-muted">{lInfo("None selected", "未配置")}</span>
      ) : (
        sorted.map((name) => (
          <span key={name} class="hi-freeze-item">
            <span class="hi-mono">{name}</span>
            <button
              type="button"
              class="hi-inline-x"
              aria-label={`Remove ${name}`}
              onClick={() => toggle(name)}
            >
              <KitIcon path={INFO_ICONS.close} size={11} />
            </button>
          </span>
        ))
      )}
      <button
        ref={btnRef}
        type="button"
        class="hi-ghost-btn"
        aria-expanded={open}
        onClick={() => {
          if (!open && btnRef.current) {
            const rect = btnRef.current.getBoundingClientRect();
            const width = Math.min(310, Math.max(200, window.innerWidth - 16));
            setPos({
              left: Math.max(8, Math.min(rect.left, window.innerWidth - width - 8)),
              top:
                window.innerHeight - rect.bottom >= 180
                  ? rect.bottom + 4
                  : Math.max(8, rect.top - 260),
              width,
            });
            setQuery("");
          }
          setOpen((v) => !v);
        }}
      >
        <KitIcon path={INFO_ICONS.plus} size={12} />
        <span>{lInfo("Select peripherals", "选择外设")}</span>
      </button>

      {open && (
        <div
          ref={popRef}
          class="hi-symbol-popover"
          role="dialog"
          aria-label={lInfo("Freeze on halt", "停机冻结")}
          style={{ left: `${pos.left}px`, top: `${pos.top}px`, width: `${pos.width}px` }}
        >
          <div class="hi-symbol-search">
            <KitIcon path={INFO_ICONS.search} size={13} />
            <input
              type="text"
              class="hi-symbol-input"
              value={query}
              placeholder={lInfo("Filter peripherals by name or address…", "按名称或地址筛选外设…")}
              onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
              onKeyDown={(e) => e.key === "Escape" && setOpen(false)}
            />
          </div>
          <div class="hi-symbol-presets">
            {presets.watchdogs.length > 0 && (
              <button
                type="button"
                class="hi-link-btn"
                onClick={() => onChange([...new Set([...selectedSet, ...presets.watchdogs])])}
              >
                {lInfo("All watchdogs", "全部看门狗")}
              </button>
            )}
            {presets.advancedTimers.length > 0 && (
              <button
                type="button"
                class="hi-link-btn"
                onClick={() => onChange([...new Set([...selectedSet, ...presets.advancedTimers])])}
              >
                {lInfo("PWM timers (TIM1/8/20)", "高级 PWM 定时器")}
              </button>
            )}
            <button type="button" class="hi-link-btn" onClick={() => onChange([])}>
              {lInfo("Clear all", "清空")}
            </button>
          </div>
          <div class="hi-symbol-list">
            {groups.length === 0 ? (
              <div class="hi-symbol-empty">
                {lInfo("No symbols match the current filter.", "无匹配项")}
              </div>
            ) : (
              groups.map((g) => (
                <div key={g.category}>
                  <div class="hi-symbol-group">
                    {g.category === "watchdog"
                      ? lInfo("Watchdogs", "看门狗")
                      : g.category === "timer"
                        ? lInfo("Timers", "定时器")
                        : lInfo("Comms & Clock", "通信与时钟")}
                  </div>
                  {g.items.map((item) => {
                    const checked = selectedSet.has(item.name);
                    return (
                      <button
                        key={item.name}
                        type="button"
                        class={`hi-symbol-row${checked ? " is-checked" : ""}`}
                        onClick={() => toggle(item.name)}
                      >
                        <span class="hi-check-box">
                          {checked && <KitIcon path={INFO_ICONS.check} size={10} />}
                        </span>
                        <span class="hi-mono">{item.name}</span>
                        <span class="hi-symbol-meta hi-mono">
                          0x{item.addr.toString(16).toUpperCase().padStart(8, "0")} [{item.bit}]
                        </span>
                      </button>
                    );
                  })}
                </div>
              ))
            )}
          </div>
        </div>
      )}
    </div>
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
  const AXES = ["identify", "connect", "uid", "debug", "flash"] as const;
  const tip = (c: PackAxisStatusDto) =>
    c.status === "verified"
      ? c.evidence
      : c.status === "supportedUnverified"
        ? c.gap
        : c.status === "previewOnly"
          ? c.note
          : c.reason;

  return (
    <details class="hi-disclosure hi-pack-matrix" open={defaultOpen}>
      <summary>
        <KitIcon path={INFO_ICONS.chevronRight} size={12} class="hi-chevron" />
        <span>
          {lInfo("Pack & 6×5 Backend Verification Matrix", "Pack 与 6 后端 × 5 轴硬件验证矩阵")}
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
                <th>{lInfo("Backend", "探针后端")}</th>
                <th>{lInfo("v2 Enabled", "v2 启用")}</th>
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
                      {row.v2Enabled ? lInfo("On", "已开") : lInfo("Off", "关闭")}
                    </span>
                  </td>
                  {AXES.map((axis) => {
                    const cell = row[axis];
                    const [en, cn, tone] = AXIS_META[cell.status];
                    return (
                      <td key={axis}>
                        <span class={`hi-axis-pill ${tone}`} title={tip(cell)}>
                          {lInfo(en, cn)}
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
          <button type="submit" class="hi-ghost-btn">
            {lInfo("Validate Pack", "校验 Pack")}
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
              <strong>{lInfo("Pack validation rejected", "Pack 校验拒绝")}</strong>
              <span>{validation.error}</span>
            </div>
          ))}
      </div>
    </details>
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
    <div class="hi-disclosures">
      <details class="hi-disclosure">
        <summary>
          <KitIcon path={INFO_ICONS.chevronRight} size={12} class="hi-chevron" />
          <span>{lInfo("Hardware memory regions & postConnect", "硬件内存区与连接后配置")}</span>
          <span class="hi-muted hi-mono">
            {snap.target?.memoryRegions.length ?? 0} /{" "}
            {snap.target?.overlay?.postConnect.length ?? 0}
          </span>
        </summary>
        <div class="hi-disclosure-body">
          {snap.target && (
            <>
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{lInfo("Region", "分区")}</th>
                    <th>{lInfo("Kind", "类型")}</th>
                    <th class="hi-num">{lInfo("Address range", "地址范围")}</th>
                    <th class="hi-num">{lInfo("Capacity", "容量")}</th>
                  </tr>
                </thead>
                <tbody>
                  {snap.target.memoryRegions.map((r) => (
                    <tr key={`${r.name}-${r.start}`}>
                      <td>{r.name}</td>
                      <td>{r.kind}</td>
                      <td class="hi-num hi-mono hi-muted">
                        0x{r.start.toString(16).padStart(8, "0")} - 0x
                        {r.end.toString(16).padStart(8, "0")}
                      </td>
                      <td class="hi-num hi-mono">{formatBytes(r.size)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
              {snap.target.overlay && snap.target.overlay.postConnect.length > 0 && (
                <>
                  <div class="hi-subhead">
                    {lInfo("Post-connect register writes", "连接后寄存器写入")}
                  </div>
                  {snap.target.overlay.postConnect.map((reg) => (
                    <div key={reg.name} class="hi-mono hi-detail-line">
                      {reg.name} 0x{reg.addr.toString(16).toUpperCase().padStart(8, "0")} |= 0x
                      {reg.set.toString(16).toUpperCase().padStart(8, "0")}
                    </div>
                  ))}
                </>
              )}
              {snap.target.flashAlgorithms.length > 0 && (
                <div class="hi-subhead">
                  {lInfo("Flash algorithms", "Flash 算法")}:{" "}
                  {snap.target.flashAlgorithms.join(", ")}
                </div>
              )}
            </>
          )}
        </div>
      </details>

      <details class="hi-disclosure">
        <summary>
          <KitIcon path={INFO_ICONS.chevronRight} size={12} class="hi-chevron" />
          <span>{lInfo("Effective configuration provenance", "生效配置与来源")}</span>
        </summary>
        <div class="hi-disclosure-body">
          {prov.length > 0 && (
            <>
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{lInfo("Field", "字段")}</th>
                    <th>{lInfo("Value", "生效值")}</th>
                    <th>{lInfo("Source", "来源")}</th>
                  </tr>
                </thead>
                <tbody>
                  {prov.map(([k, v, src]) => (
                    <tr key={k}>
                      <td class="hi-mono">{k}</td>
                      <td class="hi-mono hi-truncate" title={v}>
                        {v}
                      </td>
                      <td class="hi-muted hi-mono">{src}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
              <div class="hi-inline-actions">
                <button
                  type="button"
                  class="hi-link-btn"
                  onClick={() => runHostAction("openYaml", { which: "project" })}
                >
                  {lInfo("Open .haltd/project.yaml", "打开 .haltd/project.yaml")}
                </button>
                <button
                  type="button"
                  class="hi-link-btn"
                  onClick={() => runHostAction("openYaml", { which: "local" })}
                >
                  {lInfo("Open .haltd/local.yaml", "打开 .haltd/local.yaml")}
                </button>
              </div>
            </>
          )}
        </div>
      </details>

      <details class="hi-disclosure">
        <summary>
          <KitIcon path={INFO_ICONS.chevronRight} size={12} class="hi-chevron" />
          <span>{lInfo("Daemon capabilities & diagnostics", "守护进程与诊断")}</span>
        </summary>
        <div class="hi-disclosure-body">
          <SessionDetails s={snap.session} />
        </div>
      </details>

      {snap.packMatrix && (
        <PackMatrixSection
          matrix={snap.packMatrix}
          validation={snap.packValidation}
          onValidate={onValidatePack}
        />
      )}
    </div>
  );
}
