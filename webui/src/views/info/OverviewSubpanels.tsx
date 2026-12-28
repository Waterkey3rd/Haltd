import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { KitIcon } from "../../kit/ui";
import type { FreezePeripheralDto } from "../../protocol";
import type { InfoSnapshot, InfoWebviewMessage, SessionPulse } from "../../shared/infoProtocol";
import {
  categorizePeripheral,
  formatBytes,
  groupFreezePeripherals,
  type PeripheralCategory,
  quickFreezePresets,
} from "./core";
import { type InfoKey, type InfoLocale, tInfo } from "./i18n";
import { PackMatrixDisclosure } from "./PackMatrixDisclosure";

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

function catLabel(locale: InfoLocale, category: PeripheralCategory): string {
  const key: InfoKey =
    category === "watchdog" ? "catWatchdog" : category === "timer" ? "catTimer" : "catComms";
  return tInfo(locale, key);
}

export function SessionDetails(props: {
  session: SessionPulse;
  locale: InfoLocale;
  post: (msg: InfoWebviewMessage) => void;
}) {
  const { session: s, locale, post } = props;
  const stateText = s.connected
    ? tInfo(locale, "sessionOnline")
    : s.daemonOnline
      ? tInfo(locale, "sessionDaemonIdle")
      : tInfo(locale, "sessionOffline");
  const caps: string[] = [];
  if (s.capabilities) {
    if (s.capabilities.hss) caps.push(tInfo(locale, "capHss"));
    if (s.capabilities.nativeRtt) caps.push(tInfo(locale, "capNativeRtt"));
    if (s.capabilities.flashBp) caps.push(tInfo(locale, "capFlashBp"));
    if (s.capabilities.hwBreakpoints > 0) {
      caps.push(`${tInfo(locale, "capHwBp")} ${s.capabilities.hwBreakpoints}`);
    }
  }
  const lines: Array<[string, string]> = [
    [tInfo(locale, "daemonState"), `${stateText}${s.probeKind ? ` (${s.probeKind})` : ""}`],
    [tInfo(locale, "daemonCapabilities"), caps.length > 0 ? caps.join(", ") : "—"],
    [tInfo(locale, "daemonServeLog"), s.paths?.serveLog ?? "—"],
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
        <button type="button" class="hi-ghost-btn" onClick={() => post({ type: "openServeLog" })}>
          <KitIcon path={INFO_ICONS.terminal} size={13} />
          <span>{tInfo(locale, "openLog")}</span>
        </button>
        <button
          type="button"
          class="hi-ghost-btn"
          onClick={() => post({ type: "copyDiagnostics" })}
        >
          <KitIcon path={INFO_ICONS.copy} size={13} />
          <span>{tInfo(locale, "copyDiagnostics")}</span>
        </button>
      </div>
    </>
  );
}

export function FreezePickerStrip(props: {
  locale: InfoLocale;
  available: FreezePeripheralDto[];
  selected: string[];
  hasOverlay: boolean;
  onChange: (next: string[]) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [pos, setPos] = useState<{ left: number; top: number; width: number }>({
    left: 8,
    top: 8,
    width: 280,
  });
  const popRef = useRef<HTMLDivElement>(null);
  const btnRef = useRef<HTMLButtonElement>(null);

  const selectedSet = useMemo(() => new Set(props.selected), [props.selected]);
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

  if (!props.hasOverlay) {
    return <span class="hi-muted">{tInfo(props.locale, "freezeNoOverlay")}</span>;
  }

  const toggle = (name: string) => {
    const next = new Set(selectedSet);
    if (next.has(name)) next.delete(name);
    else next.add(name);
    props.onChange([...next]);
  };

  const filtered = props.available.filter((p) => {
    const q = query.trim().toLowerCase();
    if (!q) return true;
    return (
      p.name.toLowerCase().includes(q) ||
      p.addr.toString(16).includes(q) ||
      categorizePeripheral(p.name).includes(q)
    );
  });
  const groups = groupFreezePeripherals(filtered);
  const presets = quickFreezePresets(props.available);

  return (
    <div class="hi-freeze-strip">
      {sorted.length === 0 ? (
        <span class="hi-muted">{tInfo(props.locale, "freezeEmpty")}</span>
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
            const left = Math.max(8, Math.min(rect.left, window.innerWidth - width - 8));
            const top =
              window.innerHeight - rect.bottom >= 180
                ? rect.bottom + 4
                : Math.max(8, rect.top - 260);
            setPos({ left, top, width });
            setQuery("");
          }
          setOpen((v) => !v);
        }}
      >
        <KitIcon path={INFO_ICONS.plus} size={12} />
        <span>{tInfo(props.locale, "freezeAdd")}</span>
      </button>

      {open ? (
        <div
          ref={popRef}
          class="hi-symbol-popover"
          role="dialog"
          aria-label={tInfo(props.locale, "freezeTitle")}
          style={{ left: `${pos.left}px`, top: `${pos.top}px`, width: `${pos.width}px` }}
        >
          <div class="hi-symbol-search">
            <KitIcon path={INFO_ICONS.search} size={13} />
            <input
              type="text"
              class="hi-symbol-input"
              value={query}
              placeholder={tInfo(props.locale, "freezeSearchPlaceholder")}
              onInput={(e) => setQuery((e.target as HTMLInputElement).value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") setOpen(false);
              }}
            />
          </div>
          <div class="hi-symbol-presets">
            {presets.watchdogs.length > 0 ? (
              <button
                type="button"
                class="hi-link-btn"
                onClick={() => props.onChange([...new Set([...selectedSet, ...presets.watchdogs])])}
              >
                {tInfo(props.locale, "freezePresetWatchdogs")}
              </button>
            ) : null}
            {presets.advancedTimers.length > 0 ? (
              <button
                type="button"
                class="hi-link-btn"
                onClick={() =>
                  props.onChange([...new Set([...selectedSet, ...presets.advancedTimers])])
                }
              >
                {tInfo(props.locale, "freezePresetTimers")}
              </button>
            ) : null}
            <button type="button" class="hi-link-btn" onClick={() => props.onChange([])}>
              {tInfo(props.locale, "freezePresetClear")}
            </button>
          </div>
          <div class="hi-symbol-list">
            {groups.length === 0 ? (
              <div class="hi-symbol-empty">{tInfo(props.locale, "treemapEmpty")}</div>
            ) : (
              groups.map((g) => (
                <div key={g.category}>
                  <div class="hi-symbol-group">{catLabel(props.locale, g.category)}</div>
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
                          {checked ? <KitIcon path={INFO_ICONS.check} size={10} /> : null}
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
      ) : null}
    </div>
  );
}

export function OverviewDisclosures(props: {
  snap: InfoSnapshot;
  locale: InfoLocale;
  post: (msg: InfoWebviewMessage) => void;
}) {
  const { snap, locale, post } = props;
  const p = snap.project;
  const provEntries: Array<[string, string, string]> = p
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
          <span>{tInfo(locale, "accHardware")}</span>
          <span class="hi-muted hi-mono">
            {snap.target?.memoryRegions.length ?? 0} /{" "}
            {snap.target?.overlay?.postConnect.length ?? 0}
          </span>
        </summary>
        <div class="hi-disclosure-body">
          {snap.target ? (
            <>
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{tInfo(locale, "colRegion")}</th>
                    <th>{tInfo(locale, "colKind")}</th>
                    <th class="hi-num">{tInfo(locale, "colRange")}</th>
                    <th class="hi-num">{tInfo(locale, "colSize")}</th>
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
              {snap.target.overlay && snap.target.overlay.postConnect.length > 0 ? (
                <>
                  <div class="hi-subhead">{tInfo(locale, "postConnectHeading")}</div>
                  {snap.target.overlay.postConnect.map((reg) => (
                    <div key={reg.name} class="hi-mono hi-detail-line">
                      {reg.name} 0x{reg.addr.toString(16).toUpperCase().padStart(8, "0")} |= 0x
                      {reg.set.toString(16).toUpperCase().padStart(8, "0")}
                    </div>
                  ))}
                </>
              ) : null}
              {snap.target.flashAlgorithms.length > 0 ? (
                <div class="hi-subhead">
                  {tInfo(locale, "flashAlgosHeading")}: {snap.target.flashAlgorithms.join(", ")}
                </div>
              ) : null}
            </>
          ) : null}
        </div>
      </details>

      <details class="hi-disclosure">
        <summary>
          <KitIcon path={INFO_ICONS.chevronRight} size={12} class="hi-chevron" />
          <span>{tInfo(locale, "accProvenance")}</span>
        </summary>
        <div class="hi-disclosure-body">
          {provEntries.length > 0 ? (
            <>
              <table class="hi-table">
                <thead>
                  <tr>
                    <th>{tInfo(locale, "colField")}</th>
                    <th>{tInfo(locale, "colValue")}</th>
                    <th>{tInfo(locale, "colSource")}</th>
                  </tr>
                </thead>
                <tbody>
                  {provEntries.map(([k, v, src]) => (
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
                  onClick={() => post({ type: "openYaml", which: "project" })}
                >
                  {tInfo(locale, "openProjectYaml")}
                </button>
                <button
                  type="button"
                  class="hi-link-btn"
                  onClick={() => post({ type: "openYaml", which: "local" })}
                >
                  {tInfo(locale, "openLocalYaml")}
                </button>
              </div>
            </>
          ) : null}
        </div>
      </details>

      <details class="hi-disclosure">
        <summary>
          <KitIcon path={INFO_ICONS.chevronRight} size={12} class="hi-chevron" />
          <span>{tInfo(locale, "accDaemon")}</span>
        </summary>
        <div class="hi-disclosure-body">
          <SessionDetails session={snap.session} locale={locale} post={post} />
        </div>
      </details>

      {snap.previewPackMatrix ? (
        <PackMatrixDisclosure
          matrix={snap.previewPackMatrix}
          validation={snap.previewPackValidation}
          locale={locale}
          post={post}
        />
      ) : null}
    </div>
  );
}
