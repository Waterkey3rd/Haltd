import {
  formatBytes,
  formatDeltaBytes,
  matchSelectedProbeId,
  regionDelta,
} from "../../infoPanelCore";
import type { InfoSnapshot, InfoWebviewMessage, SessionPulse } from "../../shared/infoProtocol";
import type { FreezePicker } from "./freezePicker";
import { type InfoLocale, tInfo } from "./i18n";
import { ICONS } from "./icons";
import { escapeHtml, OverviewDisclosures } from "./overviewDisclosures";

export { escapeHtml, fillSessionDetails } from "./overviewDisclosures";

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

export interface OverviewCallbacks {
  post: (msg: InfoWebviewMessage) => void;
  onSelectRegion: (regionName: string) => void;
  freezePicker: FreezePicker;
}

function regionColor(name: string, kind: string): string {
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

export function makeIconButton(
  svgHtml: string,
  title: string,
  onClick: () => void,
  extraClass = "",
): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = `hi-icon-btn${extraClass ? ` ${extraClass}` : ""}`;
  btn.title = title;
  btn.setAttribute("aria-label", title);
  btn.innerHTML = svgHtml;
  btn.onclick = onClick;
  return btn;
}

function kvRow(label: string, scope: string, control: HTMLElement): HTMLElement {
  const row = document.createElement("div");
  row.className = "hi-kv-row";
  const lbl = document.createElement("div");
  lbl.className = "hi-kv-label";
  lbl.title = scope;
  lbl.textContent = label;
  const ctrl = document.createElement("div");
  ctrl.className = "hi-kv-control";
  ctrl.append(control);
  row.append(lbl, ctrl);
  return row;
}

function flashHintKey(mode: FlashMode): "flashHintChanged" | "flashHintAlways" | "flashHintNever" {
  return mode === "always"
    ? "flashHintAlways"
    : mode === "never"
      ? "flashHintNever"
      : "flashHintChanged";
}

/**
 * Retained-DOM Overview workbench: mounts once per locale and patches only the
 * specific controls/telemetry blocks whose data changed, preventing UI flicker.
 */
export class OverviewView {
  private mountedLocale: InfoLocale | null = null;
  private latestSnap: InfoSnapshot | null = null;

  private probeSel!: HTMLSelectElement;
  private probeRefreshBtn!: HTMLButtonElement;
  private probeLanBtn!: HTMLButtonElement;
  private currentProbeId = "auto";
  private lastProbeOptsSig = "";

  private deviceBtn!: HTMLButtonElement;
  private deviceNameEl!: HTMLSpanElement;
  private deviceMetaEl!: HTMLSpanElement;

  private elfSel!: HTMLSelectElement;
  private currentElf = "";
  private lastElfOptsSig = "";

  private speedSel!: HTMLSelectElement;
  private lastSpeedOptsSig = "";

  private flashBtns = new Map<FlashMode, HTMLButtonElement>();
  private flashNoteEl!: HTMLDivElement;

  private flagInputs = new Map<DebugFlagKey, HTMLInputElement>();

  private memListEl!: HTMLDivElement;
  private lastMemSig = "";

  private freezeMountEl!: HTMLDivElement;

  private supportRowEl!: HTMLDivElement;
  private lastSupportSig = "";

  private disclosures!: OverviewDisclosures;

  constructor(private readonly cb: OverviewCallbacks) {}

  update(container: HTMLElement, snap: InfoSnapshot, locale: InfoLocale): void {
    this.latestSnap = snap;
    if (this.mountedLocale !== locale || !container.firstElementChild) {
      this.mount(container, locale);
    }
    this.patchProbes(snap, locale);
    this.patchDevice(snap, locale);
    this.patchElf(snap, locale);
    this.patchSpeed(snap, locale);
    this.patchFlash((snap.project?.flash as FlashMode | undefined) ?? "changed", locale);
    this.patchFlags(snap);
    this.patchMemoryBars(snap, locale);
    this.cb.freezePicker.renderInto(
      this.freezeMountEl,
      locale,
      snap.target?.overlay?.freeze ?? [],
      snap.project?.freezeOnHalt ?? [],
      Boolean(snap.target?.overlay),
    );
    this.patchSupport(snap, locale);
    this.disclosures.update(snap, locale);
  }

  updateSession(session: SessionPulse, locale: InfoLocale): void {
    if (this.mountedLocale === locale && this.disclosures) {
      this.disclosures.updateSession(session, locale);
    }
  }

  private mount(container: HTMLElement, locale: InfoLocale): void {
    this.mountedLocale = locale;
    this.lastProbeOptsSig = "";
    this.lastElfOptsSig = "";
    this.lastSpeedOptsSig = "";
    this.lastMemSig = "";
    this.lastSupportSig = "";
    this.flashBtns.clear();
    this.flagInputs.clear();
    container.replaceChildren();

    const grid = document.createElement("div");
    grid.className = "hi-overview-grid";
    grid.append(this.buildControlsSkeleton(locale), this.buildTelemetrySkeleton(locale));

    this.disclosures = new OverviewDisclosures(locale, this.cb.post);
    container.append(grid, this.disclosures.root);
  }

  private buildControlsSkeleton(locale: InfoLocale): HTMLElement {
    const left = document.createElement("section");
    left.className = "hi-pane hi-pane-controls";

    const title = document.createElement("div");
    title.className = "hi-pane-title";
    title.textContent = tInfo(locale, "sectionTarget");

    const rows = document.createElement("div");
    rows.className = "hi-kv-grid";

    // Probe selector + USB refresh + LAN scan
    const probeGroup = document.createElement("div");
    probeGroup.className = "hi-control-row";
    this.probeSel = document.createElement("select");
    this.probeSel.className = "hi-select";
    this.probeSel.setAttribute("aria-label", tInfo(locale, "labelProbe"));
    this.probeSel.onchange = () => {
      const val = this.probeSel.value;
      if (val === "__custom__") {
        this.probeSel.value = this.currentProbeId;
        this.cb.post({ type: "openProbeWizard" });
        return;
      }
      if (val === "auto") {
        this.currentProbeId = "auto";
        this.cb.post({ type: "selectProbe", kind: "auto", selector: "" });
        return;
      }
      const picked = this.latestSnap?.probes.find((p) => p.id === val);
      if (picked) {
        this.currentProbeId = picked.id;
        this.cb.post({ type: "selectProbe", kind: picked.kind, selector: picked.selector });
      }
    };
    this.probeRefreshBtn = makeIconButton(ICONS.refresh(), tInfo(locale, "probeRefreshTitle"), () =>
      this.cb.post({ type: "refreshProbes", lan: false }),
    );
    this.probeLanBtn = makeIconButton(ICONS.lan(), tInfo(locale, "probeLanTitle"), () =>
      this.cb.post({ type: "refreshProbes", lan: true }),
    );
    probeGroup.append(this.probeSel, this.probeRefreshBtn, this.probeLanBtn);
    rows.append(kvRow(tInfo(locale, "labelProbe"), tInfo(locale, "scopeLocal"), probeGroup));

    // Device picker
    this.deviceBtn = document.createElement("button");
    this.deviceBtn.type = "button";
    this.deviceBtn.className = "hi-picker-btn";
    this.deviceBtn.innerHTML = `<span class="hi-picker-main">${ICONS.chip()}<span class="hi-picker-name hi-mono"></span></span><span class="hi-picker-meta hi-muted"></span>${ICONS.chevronDown()}`;
    this.deviceNameEl = this.deviceBtn.querySelector(".hi-picker-name") as HTMLSpanElement;
    this.deviceMetaEl = this.deviceBtn.querySelector(".hi-picker-meta") as HTMLSpanElement;
    this.deviceBtn.onclick = () => this.cb.post({ type: "openDevicePicker" });
    rows.append(kvRow(tInfo(locale, "labelDevice"), tInfo(locale, "scopeProject"), this.deviceBtn));

    // ELF selector + Build & Reload
    const elfGroup = document.createElement("div");
    elfGroup.className = "hi-control-row";
    this.elfSel = document.createElement("select");
    this.elfSel.className = "hi-select hi-mono";
    this.elfSel.setAttribute("aria-label", tInfo(locale, "labelElf"));
    this.elfSel.onchange = () => {
      if (this.elfSel.value === "__browse__") {
        this.elfSel.value = this.currentElf;
        this.cb.post({ type: "browseElf" });
      } else if (this.elfSel.value) {
        this.currentElf = this.elfSel.value;
        this.cb.post({ type: "selectElf", path: this.elfSel.value });
      }
    };
    elfGroup.append(
      this.elfSel,
      makeIconButton(ICONS.build(), tInfo(locale, "buildReload"), () =>
        this.cb.post({ type: "buildAndReload" }),
      ),
    );
    rows.append(kvRow(tInfo(locale, "labelElf"), tInfo(locale, "scopeProject"), elfGroup));

    // SWD Speed
    this.speedSel = document.createElement("select");
    this.speedSel.className = "hi-select hi-mono";
    this.speedSel.setAttribute("aria-label", tInfo(locale, "labelSpeed"));
    this.speedSel.onchange = () => {
      const val = this.speedSel.value === "auto" ? "auto" : Number(this.speedSel.value);
      this.cb.post({ type: "setSpeed", speed: val });
    };
    rows.append(kvRow(tInfo(locale, "labelSpeed"), tInfo(locale, "scopeProject"), this.speedSel));

    // Flash-on-launch policy
    const flashWrap = document.createElement("div");
    flashWrap.className = "hi-flash-block";
    const flashSeg = document.createElement("div");
    flashSeg.className = "hi-segmented";
    flashSeg.setAttribute("role", "group");
    flashSeg.setAttribute("aria-label", tInfo(locale, "labelFlash"));
    const flashDefs: Array<{
      mode: FlashMode;
      labelKey: "flashChanged" | "flashAlways" | "flashNever";
    }> = [
      { mode: "changed", labelKey: "flashChanged" },
      { mode: "always", labelKey: "flashAlways" },
      { mode: "never", labelKey: "flashNever" },
    ];
    for (const def of flashDefs) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-seg-btn";
      btn.textContent = tInfo(locale, def.labelKey);
      btn.title = tInfo(locale, flashHintKey(def.mode));
      btn.onclick = () => {
        this.patchFlash(def.mode, locale);
        this.cb.post({ type: "setFlash", flash: def.mode });
      };
      this.flashBtns.set(def.mode, btn);
      flashSeg.append(btn);
    }
    this.flashNoteEl = document.createElement("div");
    this.flashNoteEl.className = "hi-field-note";
    flashWrap.append(flashSeg, this.flashNoteEl);
    rows.append(kvRow(tInfo(locale, "labelFlash"), tInfo(locale, "scopeProject"), flashWrap));

    // Core debug switches
    const flags = document.createElement("div");
    flags.className = "hi-flags-row";
    const flagDefs: Array<{
      key: DebugFlagKey;
      labelKey: "flagRunToMain" | "flagMaskIrq" | "flagVectorCatch";
    }> = [
      { key: "runToMain", labelKey: "flagRunToMain" },
      { key: "maskInterruptsOnStep", labelKey: "flagMaskIrq" },
      { key: "vectorCatch", labelKey: "flagVectorCatch" },
    ];
    for (const def of flagDefs) {
      const lbl = document.createElement("label");
      lbl.className = "hi-check-label";
      const input = document.createElement("input");
      input.type = "checkbox";
      input.onchange = () =>
        this.cb.post({ type: "setDebugFlag", key: def.key, value: input.checked });
      const txt = document.createElement("span");
      txt.textContent = tInfo(locale, def.labelKey);
      lbl.append(input, txt);
      this.flagInputs.set(def.key, input);
      flags.append(lbl);
    }
    rows.append(kvRow(tInfo(locale, "labelDebug"), tInfo(locale, "scopeProject"), flags));

    left.append(title, rows);
    return left;
  }

  private buildTelemetrySkeleton(locale: InfoLocale): HTMLElement {
    const right = document.createElement("section");
    right.className = "hi-pane hi-pane-telemetry";

    const memHead = document.createElement("div");
    memHead.className = "hi-pane-title-row";
    memHead.innerHTML = `<span class="hi-pane-title">${escapeHtml(tInfo(locale, "memoryTitle"))}</span><span class="hi-muted hi-hint">${escapeHtml(tInfo(locale, "memoryHint"))}</span>`;

    this.memListEl = document.createElement("div");
    this.memListEl.className = "hi-bar-list";

    const freezeBlock = document.createElement("div");
    freezeBlock.className = "hi-subblock";
    const freezeLabel = document.createElement("div");
    freezeLabel.className = "hi-subblock-label";
    freezeLabel.textContent = tInfo(locale, "freezeTitle");
    this.freezeMountEl = document.createElement("div");
    freezeBlock.append(freezeLabel, this.freezeMountEl);

    this.supportRowEl = document.createElement("div");
    this.supportRowEl.className = "hi-support-row";

    right.append(memHead, this.memListEl, freezeBlock, this.supportRowEl);
    return right;
  }

  private patchProbes(snap: InfoSnapshot, locale: InfoLocale): void {
    this.probeRefreshBtn.classList.toggle("is-spin", snap.loadingProbes);
    this.probeLanBtn.classList.toggle("is-active", snap.probesScannedLan);

    const project = snap.project;
    const currentId = matchSelectedProbeId(snap.probes, project?.probeKind, project?.probeSelector);
    this.currentProbeId = currentId;

    const customLabel = currentId.startsWith("custom:")
      ? [project?.probeKind, project?.probeSelector].filter(Boolean).join(" ") || currentId
      : "";
    const optsSig = `${locale}|${customLabel}|${snap.probes.map((p) => `${p.id}=${p.label}`).join(";")}`;
    if (optsSig !== this.lastProbeOptsSig) {
      this.lastProbeOptsSig = optsSig;
      this.probeSel.replaceChildren();
      this.probeSel.append(new Option(tInfo(locale, "probeAuto"), "auto"));
      for (const probe of snap.probes) {
        this.probeSel.append(new Option(probe.label, probe.id));
      }
      if (customLabel) {
        this.probeSel.append(new Option(customLabel, currentId));
      }
      this.probeSel.append(new Option(tInfo(locale, "probeCustom"), "__custom__"));
    }
    if (this.probeSel.value !== currentId) {
      this.probeSel.value = currentId;
    }
  }

  private patchDevice(snap: InfoSnapshot, locale: InfoLocale): void {
    const dev = snap.project?.device;
    const core = snap.target?.core ?? "";
    const title = dev ? (core ? `${dev} (${core})` : dev) : tInfo(locale, "deviceUnset");
    if (this.deviceBtn.title !== title) this.deviceBtn.title = title;
    const nameText = dev || tInfo(locale, "deviceUnset");
    if (this.deviceNameEl.textContent !== nameText) this.deviceNameEl.textContent = nameText;
    this.deviceMetaEl.hidden = !core;
    if (this.deviceMetaEl.textContent !== core) this.deviceMetaEl.textContent = core;
  }

  private patchElf(snap: InfoSnapshot, locale: InfoLocale): void {
    const project = snap.project;
    const elfs = project?.discoveredElfs ?? [];
    const currentElf = project?.elf ?? "";
    this.currentElf = currentElf;

    const optsSig = `${locale}|${currentElf}|${project?.elfExists}|${project?.elfMtimeMs}|${elfs.map((e) => `${e.path}:${e.mtimeMs}`).join(";")}`;
    if (optsSig !== this.lastElfOptsSig) {
      this.lastElfOptsSig = optsSig;
      this.elfSel.replaceChildren();
      const seen = new Set<string>();
      if (currentElf) {
        const found = elfs.find((e) => e.path === currentElf);
        const rel = found?.relPath ?? currentElf.split(/[\\/]/).slice(-2).join("/");
        const age = formatAge(project?.elfMtimeMs);
        const suffix = !project?.elfExists
          ? ` (${tInfo(locale, "elfMissing")})`
          : age
            ? ` (${age})`
            : "";
        this.elfSel.append(new Option(`${rel}${suffix}`, currentElf));
        seen.add(currentElf);
      } else if (elfs.length === 0) {
        this.elfSel.append(new Option(tInfo(locale, "elfNone"), ""));
      }
      for (const item of elfs) {
        if (seen.has(item.path)) continue;
        seen.add(item.path);
        const age = formatAge(item.mtimeMs);
        this.elfSel.append(new Option(`${item.relPath}${age ? ` (${age})` : ""}`, item.path));
      }
      this.elfSel.append(new Option(tInfo(locale, "elfBrowse"), "__browse__"));
    }
    if (currentElf && this.elfSel.value !== currentElf) {
      this.elfSel.value = currentElf;
    }
  }

  private patchSpeed(snap: InfoSnapshot, locale: InfoLocale): void {
    const project = snap.project;
    const curSpeed: number | "auto" = project?.speedAuto ? "auto" : (project?.speedKhz ?? 4000);
    const hasCustom =
      typeof curSpeed === "number" &&
      curSpeed > 0 &&
      !SPEED_OPTIONS.some((opt) => opt.value === curSpeed);
    const optsSig = `${locale}|${hasCustom ? curSpeed : ""}`;
    if (optsSig !== this.lastSpeedOptsSig) {
      this.lastSpeedOptsSig = optsSig;
      this.speedSel.replaceChildren();
      for (const opt of SPEED_OPTIONS) {
        const label = opt.value === "auto" ? tInfo(locale, "speedAuto") : opt.label;
        this.speedSel.append(new Option(label, String(opt.value)));
      }
      if (hasCustom && typeof curSpeed === "number") {
        this.speedSel.append(
          new Option(
            curSpeed >= 1000 ? `${curSpeed / 1000} MHz` : `${curSpeed} kHz`,
            String(curSpeed),
          ),
        );
      }
    }
    const targetVal = String(curSpeed);
    if (this.speedSel.value !== targetVal) {
      this.speedSel.value = targetVal;
    }
  }

  private patchFlash(mode: FlashMode, locale: InfoLocale): void {
    const active: FlashMode = mode === "always" || mode === "never" ? mode : "changed";
    for (const [m, btn] of this.flashBtns) {
      btn.classList.toggle("is-active", m === active);
    }
    const noteText = tInfo(locale, flashHintKey(active));
    if (this.flashNoteEl.textContent !== noteText) {
      this.flashNoteEl.textContent = noteText;
    }
  }

  private patchFlags(snap: InfoSnapshot): void {
    const p = snap.project;
    const desired: Record<DebugFlagKey, boolean> = {
      runToMain: p?.runToMain ?? true,
      maskInterruptsOnStep: p?.maskInterruptsOnStep ?? true,
      vectorCatch: p?.vectorCatch ?? true,
    };
    for (const [key, input] of this.flagInputs) {
      if (input.checked !== desired[key]) {
        input.checked = desired[key];
      }
    }
  }

  private patchMemoryBars(snap: InfoSnapshot, locale: InfoLocale): void {
    const primaryRegions = (snap.memoryMap?.regions ?? [])
      .filter((r) => r.usedBytes > 0 || r.size > 0)
      .slice(0, 5);
    const sig = `${locale}|${snap.loadingMap}|${JSON.stringify(
      primaryRegions.map((r) => [
        r.name,
        r.kind,
        r.usedBytes,
        r.size,
        regionDelta(r.name, r.usedBytes, snap.previousBuild),
      ]),
    )}`;
    if (sig === this.lastMemSig) return;
    this.lastMemSig = sig;

    this.memListEl.replaceChildren();
    if (primaryRegions.length === 0) {
      const empty = document.createElement("div");
      empty.className = "hi-muted hi-mem-empty";
      empty.textContent = snap.loadingMap
        ? tInfo(locale, "memoryLoading")
        : tInfo(locale, "memoryUnavailable");
      this.memListEl.append(empty);
      return;
    }

    for (const r of primaryRegions) {
      const pct = r.size > 0 ? Math.min(100, (r.usedBytes / r.size) * 100) : 0;
      const delta = regionDelta(r.name, r.usedBytes, snap.previousBuild);
      const deltaText = formatDeltaBytes(delta);
      const deltaCls = delta && delta > 0 ? "is-pos" : delta && delta < 0 ? "is-neg" : "";

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-bar-row";
      btn.onclick = () => this.cb.onSelectRegion(r.name);
      btn.innerHTML = `
        <div class="hi-bar-head">
          <span class="hi-bar-name hi-mono">${escapeHtml(r.name)}</span>
          <span class="hi-bar-vals hi-mono">
            ${escapeHtml(formatBytes(r.usedBytes))}${r.size > 0 ? ` / ${escapeHtml(formatBytes(r.size))}` : ""}
            ${r.size > 0 ? `<span class="hi-muted">${pct.toFixed(0)}%</span>` : ""}
            ${deltaText ? `<span class="hi-delta ${deltaCls}">${escapeHtml(deltaText)}</span>` : ""}
          </span>
        </div>
        <div class="hi-bar-track">
          <div class="hi-bar-fill" style="width:${pct.toFixed(2)}%;background:${regionColor(r.name, r.kind)}"></div>
        </div>
      `;
      this.memListEl.append(btn);
    }
  }

  private patchSupport(snap: InfoSnapshot, locale: InfoLocale): void {
    const ovName = snap.target?.overlay?.family ?? tInfo(locale, "supportNone");
    const canFetch = snap.svdStatus === "missing" && Boolean(snap.project?.device);
    const sig = `${locale}|${ovName}|${snap.svdStatus}|${snap.svdResolvedPath ?? ""}|${canFetch}`;
    if (sig === this.lastSupportSig) return;
    this.lastSupportSig = sig;

    this.supportRowEl.replaceChildren();
    const svdLabel =
      snap.svdStatus === "configured"
        ? tInfo(locale, "svdConfigured")
        : snap.svdStatus === "cached"
          ? tInfo(locale, "svdCached")
          : tInfo(locale, "svdMissing");

    const ovPart = document.createElement("span");
    ovPart.className = "hi-support-item";
    ovPart.innerHTML = `<span class="hi-muted">${escapeHtml(tInfo(locale, "supportOverlay"))}</span> <span class="hi-mono">${escapeHtml(ovName)}</span>`;

    const svdPart = document.createElement("span");
    svdPart.className = "hi-support-item";
    svdPart.innerHTML = `<span class="hi-muted">${escapeHtml(tInfo(locale, "supportSvd"))}</span> <span>${escapeHtml(svdLabel)}</span>`;
    if (snap.svdResolvedPath) svdPart.title = snap.svdResolvedPath;

    this.supportRowEl.append(ovPart, svdPart);
    if (canFetch) {
      const fetchBtn = document.createElement("button");
      fetchBtn.type = "button";
      fetchBtn.className = "hi-ghost-btn";
      fetchBtn.innerHTML = `${ICONS.download()}<span>${escapeHtml(tInfo(locale, "fetchSvd"))}</span>`;
      fetchBtn.onclick = () => this.cb.post({ type: "fetchSvd" });
      this.supportRowEl.append(fetchBtn);
    }
  }
}
