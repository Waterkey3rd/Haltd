import { KitIcon } from "../../kit/ui";
import type { InfoSnapshot, InfoWebviewMessage } from "../../shared/infoProtocol";
import { formatBytes, formatDeltaBytes, matchSelectedProbeId, regionDelta } from "./core";
import { type InfoKey, type InfoLocale, tInfo } from "./i18n";
import { FreezePickerStrip, INFO_ICONS, OverviewDisclosures } from "./OverviewSubpanels";

export { INFO_ICONS, SessionDetails } from "./OverviewSubpanels";

const SPEED_OPTIONS: Array<{ label: string; value: number | "auto" }> = [
  { label: "1 MHz", value: 1000 },
  { label: "2 MHz", value: 2000 },
  { label: "4 MHz", value: 4000 },
  { label: "8 MHz", value: 8000 },
  { label: "12 MHz", value: 12000 },
  { label: "24 MHz", value: 24000 },
  { label: "Auto", value: "auto" },
];

type FlashMode = "changed" | "always" | "never";
type DebugFlagKey = "runToMain" | "maskInterruptsOnStep" | "vectorCatch";

export function regionColor(name: string, kind: string): string {
  const lower = name.toLowerCase();
  if (lower.includes("tcm") || lower.includes("ccm")) return "var(--hi-region-tcm)";
  if (kind === "flash") return "var(--hi-region-flash)";
  if (kind === "ram") return "var(--hi-region-ram)";
  return "var(--hi-region-alt)";
}

function formatAge(mtimeMs: number | null | undefined): string {
  if (!mtimeMs) return "";
  const secs = Math.max(0, Math.floor((Date.now() - mtimeMs) / 1000));
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m`;
  if (secs < 86400) return `${Math.floor(secs / 3600)}h`;
  return `${Math.floor(secs / 86400)}d`;
}

export function OverviewView(props: {
  snap: InfoSnapshot;
  locale: InfoLocale;
  post: (msg: InfoWebviewMessage) => void;
  onSelectRegion: (name: string) => void;
}) {
  const { snap, locale, post } = props;
  const p = snap.project;
  const currentProbeId = matchSelectedProbeId(snap.probes, p?.probeKind, p?.probeSelector);
  const customProbeLabel = currentProbeId.startsWith("custom:")
    ? [p?.probeKind, p?.probeSelector].filter(Boolean).join(" ") || currentProbeId
    : "";

  const elfs = p?.discoveredElfs ?? [];
  const currentElf = p?.elf ?? "";
  const curSpeed: number | "auto" = p?.speedAuto ? "auto" : (p?.speedKhz ?? 4000);
  const hasCustomSpeed =
    typeof curSpeed === "number" &&
    curSpeed > 0 &&
    !SPEED_OPTIONS.some((o) => o.value === curSpeed);
  const flashMode: FlashMode = p?.flash === "always" || p?.flash === "never" ? p.flash : "changed";
  const flashHint: InfoKey =
    flashMode === "always"
      ? "flashHintAlways"
      : flashMode === "never"
        ? "flashHintNever"
        : "flashHintChanged";

  const primaryRegions = (snap.memoryMap?.regions ?? [])
    .filter((r) => r.usedBytes > 0 || r.size > 0)
    .slice(0, 5);
  const svdLabel =
    snap.svdStatus === "configured"
      ? tInfo(locale, "svdConfigured")
      : snap.svdStatus === "cached"
        ? tInfo(locale, "svdCached")
        : tInfo(locale, "svdMissing");

  return (
    <div class="hi-view-pane">
      <div class="hi-overview-grid">
        <section class="hi-pane hi-pane-controls">
          <div class="hi-pane-title">{tInfo(locale, "sectionTarget")}</div>
          <div class="hi-kv-grid">
            <div class="hi-kv-row">
              <div class="hi-kv-label" title={tInfo(locale, "scopeLocal")}>
                {tInfo(locale, "labelProbe")}
              </div>
              <div class="hi-kv-control hi-control-row">
                <select
                  class="hi-select"
                  aria-label={tInfo(locale, "labelProbe")}
                  value={currentProbeId}
                  onChange={(e) => {
                    const val = (e.target as HTMLSelectElement).value;
                    if (val === "__custom__") post({ type: "openProbeWizard" });
                    else if (val === "auto")
                      post({ type: "selectProbe", kind: "auto", selector: "" });
                    else {
                      const picked = snap.probes.find((item) => item.id === val);
                      if (picked) {
                        post({ type: "selectProbe", kind: picked.kind, selector: picked.selector });
                      }
                    }
                  }}
                >
                  <option value="auto">{tInfo(locale, "probeAuto")}</option>
                  {snap.probes.map((pr) => (
                    <option key={pr.id} value={pr.id}>
                      {pr.label}
                    </option>
                  ))}
                  {customProbeLabel ? (
                    <option value={currentProbeId}>{customProbeLabel}</option>
                  ) : null}
                  <option value="__custom__">{tInfo(locale, "probeCustom")}</option>
                </select>
                <button
                  type="button"
                  class={`hi-icon-btn${snap.loadingProbes ? " is-spin" : ""}`}
                  title={tInfo(locale, "probeRefreshTitle")}
                  onClick={() => post({ type: "refreshProbes", lan: false })}
                >
                  <KitIcon path={INFO_ICONS.refresh} size={14} class="hi-icon" />
                </button>
                <button
                  type="button"
                  class={`hi-icon-btn${snap.probesScannedLan ? " is-active" : ""}`}
                  title={tInfo(locale, "probeLanTitle")}
                  onClick={() => post({ type: "refreshProbes", lan: true })}
                >
                  <KitIcon path={INFO_ICONS.lan} size={14} />
                </button>
              </div>
            </div>

            <div class="hi-kv-row">
              <div class="hi-kv-label" title={tInfo(locale, "scopeProject")}>
                {tInfo(locale, "labelDevice")}
              </div>
              <div class="hi-kv-control">
                <button
                  type="button"
                  class="hi-picker-btn"
                  onClick={() => post({ type: "openDevicePicker" })}
                >
                  <span class="hi-picker-main">
                    <KitIcon path={INFO_ICONS.chip} size={13} />
                    <span class="hi-picker-name hi-mono">
                      {p?.device || tInfo(locale, "deviceUnset")}
                    </span>
                  </span>
                  {snap.target?.core ? (
                    <span class="hi-picker-meta hi-muted">{snap.target.core}</span>
                  ) : null}
                  <KitIcon path={INFO_ICONS.chevronDown} size={12} />
                </button>
              </div>
            </div>

            <div class="hi-kv-row">
              <div class="hi-kv-label" title={tInfo(locale, "scopeProject")}>
                {tInfo(locale, "labelElf")}
              </div>
              <div class="hi-kv-control hi-control-row">
                <select
                  class="hi-select hi-mono"
                  aria-label={tInfo(locale, "labelElf")}
                  value={currentElf}
                  onChange={(e) => {
                    const val = (e.target as HTMLSelectElement).value;
                    if (val === "__browse__") post({ type: "browseElf" });
                    else if (val) post({ type: "selectElf", path: val });
                  }}
                >
                  {currentElf ? (
                    <option value={currentElf}>
                      {(elfs.find((e) => e.path === currentElf)?.relPath ??
                        currentElf.split(/[\\/]/).slice(-2).join("/")) +
                        (!p?.elfExists
                          ? ` (${tInfo(locale, "elfMissing")})`
                          : formatAge(p?.elfMtimeMs)
                            ? ` (${formatAge(p?.elfMtimeMs)})`
                            : "")}
                    </option>
                  ) : elfs.length === 0 ? (
                    <option value="">{tInfo(locale, "elfNone")}</option>
                  ) : null}
                  {elfs
                    .filter((item) => item.path !== currentElf)
                    .map((item) => (
                      <option key={item.path} value={item.path}>
                        {item.relPath}
                        {formatAge(item.mtimeMs) ? ` (${formatAge(item.mtimeMs)})` : ""}
                      </option>
                    ))}
                  <option value="__browse__">{tInfo(locale, "elfBrowse")}</option>
                </select>
                <button
                  type="button"
                  class="hi-icon-btn"
                  title={tInfo(locale, "buildReload")}
                  onClick={() => post({ type: "buildAndReload" })}
                >
                  <KitIcon path={INFO_ICONS.build} size={14} />
                </button>
              </div>
            </div>

            <div class="hi-kv-row">
              <div class="hi-kv-label" title={tInfo(locale, "scopeProject")}>
                {tInfo(locale, "labelSpeed")}
              </div>
              <div class="hi-kv-control">
                <select
                  class="hi-select hi-mono"
                  aria-label={tInfo(locale, "labelSpeed")}
                  value={String(curSpeed)}
                  onChange={(e) => {
                    const raw = (e.target as HTMLSelectElement).value;
                    post({ type: "setSpeed", speed: raw === "auto" ? "auto" : Number(raw) });
                  }}
                >
                  {SPEED_OPTIONS.map((opt) => (
                    <option key={String(opt.value)} value={String(opt.value)}>
                      {opt.value === "auto" ? tInfo(locale, "speedAuto") : opt.label}
                    </option>
                  ))}
                  {hasCustomSpeed && typeof curSpeed === "number" ? (
                    <option value={String(curSpeed)}>
                      {curSpeed >= 1000 ? `${curSpeed / 1000} MHz` : `${curSpeed} kHz`}
                    </option>
                  ) : null}
                </select>
              </div>
            </div>

            <div class="hi-kv-row">
              <div class="hi-kv-label" title={tInfo(locale, "scopeProject")}>
                {tInfo(locale, "labelFlash")}
              </div>
              <div class="hi-kv-control hi-flash-block">
                <div class="hi-segmented">
                  {(
                    [
                      ["changed", "flashChanged"],
                      ["always", "flashAlways"],
                      ["never", "flashNever"],
                    ] as const
                  ).map(([mode, key]) => (
                    <button
                      key={mode}
                      type="button"
                      class={`hi-seg-btn${flashMode === mode ? " is-active" : ""}`}
                      onClick={() => post({ type: "setFlash", flash: mode })}
                    >
                      {tInfo(locale, key)}
                    </button>
                  ))}
                </div>
                <div class="hi-field-note">{tInfo(locale, flashHint)}</div>
              </div>
            </div>

            <div class="hi-kv-row">
              <div class="hi-kv-label" title={tInfo(locale, "scopeProject")}>
                {tInfo(locale, "labelDebug")}
              </div>
              <div class="hi-kv-control hi-flags-row">
                {(
                  [
                    ["runToMain", "flagRunToMain", p?.runToMain ?? true],
                    ["maskInterruptsOnStep", "flagMaskIrq", p?.maskInterruptsOnStep ?? true],
                    ["vectorCatch", "flagVectorCatch", p?.vectorCatch ?? true],
                  ] as Array<[DebugFlagKey, InfoKey, boolean]>
                ).map(([key, labelKey, checked]) => (
                  <label key={key} class="hi-check-label">
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={(e) =>
                        post({
                          type: "setDebugFlag",
                          key,
                          value: (e.target as HTMLInputElement).checked,
                        })
                      }
                    />
                    <span>{tInfo(locale, labelKey)}</span>
                  </label>
                ))}
              </div>
            </div>
          </div>
        </section>

        <section class="hi-pane hi-pane-telemetry">
          <div class="hi-pane-title-row">
            <span class="hi-pane-title">{tInfo(locale, "memoryTitle")}</span>
            <span class="hi-muted hi-hint">{tInfo(locale, "memoryHint")}</span>
          </div>
          <div class="hi-bar-list">
            {primaryRegions.length === 0 ? (
              <div class="hi-muted">
                {snap.loadingMap
                  ? tInfo(locale, "memoryLoading")
                  : tInfo(locale, "memoryUnavailable")}
              </div>
            ) : (
              primaryRegions.map((r) => {
                const pct = r.size > 0 ? Math.min(100, (r.usedBytes / r.size) * 100) : 0;
                const delta = regionDelta(r.name, r.usedBytes, snap.previousBuild);
                const deltaText = formatDeltaBytes(delta);
                return (
                  <button
                    key={r.name}
                    type="button"
                    class="hi-bar-row"
                    onClick={() => props.onSelectRegion(r.name)}
                  >
                    <div class="hi-bar-head">
                      <span class="hi-bar-name hi-mono">{r.name}</span>
                      <span class="hi-bar-vals hi-mono">
                        <span>
                          {formatBytes(r.usedBytes)}
                          {r.size > 0 ? ` / ${formatBytes(r.size)}` : ""}
                        </span>
                        {r.size > 0 ? <span class="hi-muted">{pct.toFixed(0)}%</span> : null}
                        {deltaText ? (
                          <span class={`hi-delta ${delta && delta > 0 ? "is-pos" : "is-neg"}`}>
                            {deltaText}
                          </span>
                        ) : null}
                      </span>
                    </div>
                    <div class="hi-bar-track">
                      <div
                        class="hi-bar-fill"
                        style={{
                          width: `${pct.toFixed(2)}%`,
                          background: regionColor(r.name, r.kind),
                        }}
                      />
                    </div>
                  </button>
                );
              })
            )}
          </div>

          <div class="hi-subblock">
            <div class="hi-subblock-label">{tInfo(locale, "freezeTitle")}</div>
            <FreezePickerStrip
              locale={locale}
              available={snap.target?.overlay?.freeze ?? []}
              selected={p?.freezeOnHalt ?? []}
              hasOverlay={Boolean(snap.target?.overlay)}
              onChange={(peripherals) => post({ type: "setFreezeOnHalt", peripherals })}
            />
          </div>

          <div class="hi-support-row">
            <span class="hi-support-item">
              <span class="hi-muted">{tInfo(locale, "supportOverlay")}</span>{" "}
              <span class="hi-mono">
                {snap.target?.overlay?.family ?? tInfo(locale, "supportNone")}
              </span>
            </span>
            <span class="hi-support-item" title={snap.svdResolvedPath ?? undefined}>
              <span class="hi-muted">{tInfo(locale, "supportSvd")}</span> <span>{svdLabel}</span>
            </span>
            {snap.svdStatus === "missing" && p?.device ? (
              <button type="button" class="hi-ghost-btn" onClick={() => post({ type: "fetchSvd" })}>
                <KitIcon path={INFO_ICONS.download} size={12} />
                <span>{tInfo(locale, "fetchSvd")}</span>
              </button>
            ) : null}
          </div>
        </section>
      </div>

      <OverviewDisclosures snap={snap} locale={locale} post={post} />
    </div>
  );
}
