import "./infoApp.css";
import { formatBytes, formatDeltaBytes, matchSelectedProbeId, regionDelta } from "../infoPanelCore";
import type {
  InfoHostMessage,
  InfoSnapshot,
  InfoToast,
  InfoWebviewMessage,
  SessionPulse,
} from "../shared/infoProtocol";
import { FreezePicker } from "./info/freezePicker";
import { type InfoLocale, resolveLocale, tInfo } from "./info/i18n";
import { ICONS } from "./info/icons";
import { MemoryMapView } from "./info/memoryMapView";

interface VsCodeApi {
  postMessage(message: InfoWebviewMessage): void;
}

declare function acquireVsCodeApi(): VsCodeApi;

const vscodeApi = acquireVsCodeApi();
const post = (msg: InfoWebviewMessage): void => vscodeApi.postMessage(msg);

const SPEED_OPTIONS: Array<{ label: string; value: number | "auto" }> = [
  { label: "4 MHz", value: 4000 },
  { label: "8 MHz", value: 8000 },
  { label: "12 MHz", value: 12000 },
  { label: "24 MHz", value: 24000 },
  { label: "Auto", value: "auto" },
];

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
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

class InfoApp {
  private snapshot: InfoSnapshot | null = null;
  private activeView: "overview" | "memmap" = "overview";
  private sessionPopoverOpen = false;
  private toastTimer: number | undefined;

  private readonly root = document.getElementById("app") as HTMLElement;
  private readonly freezePicker: FreezePicker;
  private readonly memoryMapView: MemoryMapView;
  private toastEl: HTMLElement | null = null;
  private pulseBtn: HTMLButtonElement | null = null;
  private pulsePopover: HTMLDivElement | null = null;

  constructor() {
    this.freezePicker = new FreezePicker({
      onChange: (peripherals) => post({ type: "setFreezeOnHalt", peripherals }),
    });
    this.memoryMapView = new MemoryMapView({
      onJumpToSource: (file, line) => post({ type: "jumpToSource", file, line }),
      onAddToLiveWatch: (expr) => post({ type: "addToLiveWatch", expr }),
    });

    window.addEventListener("message", (event: MessageEvent<InfoHostMessage>) => {
      const msg = event.data;
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "snapshot") {
        this.snapshot = msg.data;
        this.render();
      } else if (msg.type === "session" && this.snapshot) {
        this.snapshot = { ...this.snapshot, session: msg.data };
        this.updateSessionPulse();
      } else if (msg.type === "toast") {
        this.showToast(msg.data);
      } else if (msg.type === "view") {
        this.activeView = msg.view;
        this.render();
      }
    });

    document.addEventListener("mousedown", (e) => {
      if (!this.sessionPopoverOpen) return;
      const target = e.target as Node | null;
      if (this.pulsePopover?.contains(target) || this.pulseBtn?.contains(target)) return;
      this.closeSessionPopover();
    });

    post({ type: "ready" });
  }

  private get locale(): InfoLocale {
    return resolveLocale(this.snapshot?.locale);
  }

  private render(): void {
    const snap = this.snapshot;
    if (!snap) return;
    const locale = this.locale;

    this.root.replaceChildren();
    this.closeSessionPopover();

    // 1-row Instrument Header Bar
    const header = document.createElement("header");
    header.className = "hi-header";

    const nav = document.createElement("nav");
    nav.className = "hi-nav";
    for (const view of ["overview", "memmap"] as const) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `hi-nav-tab${this.activeView === view ? " is-active" : ""}`;
      btn.textContent = tInfo(locale, view === "overview" ? "tabOverview" : "tabMemoryMap");
      btn.onclick = () => {
        if (this.activeView === view) return;
        this.activeView = view;
        this.freezePicker.close();
        this.render();
      };
      nav.append(btn);
    }

    const pulseBtn = document.createElement("button");
    pulseBtn.type = "button";
    pulseBtn.className = "hi-pulse-btn";
    pulseBtn.onclick = () => this.toggleSessionPopover();
    this.pulseBtn = pulseBtn;

    const toastEl = document.createElement("div");
    toastEl.className = "hi-toast";
    toastEl.hidden = true;
    this.toastEl = toastEl;

    const actions = document.createElement("div");
    actions.className = "hi-header-actions";
    actions.append(
      this.iconButton(ICONS.refresh(), tInfo(locale, "refreshAll"), () =>
        post({ type: "refreshAll" }),
      ),
      this.iconButton(ICONS.sliders(), tInfo(locale, "configureWizard"), () =>
        post({ type: "openConfigureWizard" }),
      ),
      this.iconButton(ICONS.fileCode(), tInfo(locale, "openProjectYaml"), () =>
        post({ type: "openYaml", which: "project" }),
      ),
    );

    header.append(nav, pulseBtn, toastEl, actions);

    const main = document.createElement("main");
    main.className = "hi-main";

    this.root.append(header, main);
    this.updateSessionPulse();

    if (!snap.workspaceRoot) {
      main.innerHTML = `<div class="hi-empty-state">${escapeHtml(tInfo(locale, "noWorkspace"))}</div>`;
      return;
    }

    if (this.activeView === "memmap") {
      this.memoryMapView.render(main, snap, locale);
    } else {
      this.renderOverview(main, snap, locale);
    }
  }

  private renderOverview(container: HTMLElement, snap: InfoSnapshot, locale: InfoLocale): void {
    const project = snap.project;
    const grid = document.createElement("div");
    grid.className = "hi-overview-grid";

    // Left Column: High-frequency controls (zero inputs, zero Save button)
    const left = document.createElement("section");
    left.className = "hi-pane hi-pane-controls";

    const ctrlHead = document.createElement("div");
    ctrlHead.className = "hi-pane-title";
    ctrlHead.textContent = tInfo(locale, "sectionTarget");
    left.append(ctrlHead);

    const rows = document.createElement("div");
    rows.className = "hi-kv-grid";

    // Row 1: Probe auto-picker + Refresh + LAN scan
    rows.append(
      this.kvRow(tInfo(locale, "labelProbe"), tInfo(locale, "scopeLocal"), () => {
        const group = document.createElement("div");
        group.className = "hi-control-row";
        const sel = document.createElement("select");
        sel.className = "hi-select";
        sel.setAttribute("aria-label", tInfo(locale, "labelProbe"));

        const currentId = matchSelectedProbeId(
          snap.probes,
          project?.probeKind,
          project?.probeSelector,
        );
        sel.append(new Option(tInfo(locale, "probeAuto"), "auto"));
        for (const probe of snap.probes) {
          sel.append(new Option(probe.label, probe.id));
        }
        if (currentId.startsWith("custom:")) {
          const display = [project?.probeKind, project?.probeSelector].filter(Boolean).join(" ");
          sel.append(new Option(display || currentId, currentId));
        }
        sel.append(new Option(tInfo(locale, "probeCustom"), "__custom__"));
        sel.value = currentId;

        sel.onchange = () => {
          if (sel.value === "__custom__") {
            sel.value = currentId;
            post({ type: "openProbeWizard" });
            return;
          }
          if (sel.value === "auto") {
            post({ type: "selectProbe", kind: "auto", selector: "" });
            return;
          }
          const picked = snap.probes.find((p) => p.id === sel.value);
          if (picked) {
            post({ type: "selectProbe", kind: picked.kind, selector: picked.selector });
          }
        };

        const refreshBtn = this.iconButton(
          ICONS.refresh(),
          tInfo(locale, "probeRefreshTitle"),
          () => post({ type: "refreshProbes", lan: false }),
          snap.loadingProbes ? "is-spin" : "",
        );
        const lanBtn = this.iconButton(
          ICONS.lan(),
          tInfo(locale, "probeLanTitle"),
          () => post({ type: "refreshProbes", lan: true }),
          snap.probesScannedLan ? "is-active" : "",
        );
        group.append(sel, refreshBtn, lanBtn);
        return group;
      }),
    );

    // Row 2: Device picker trigger
    rows.append(
      this.kvRow(tInfo(locale, "labelDevice"), tInfo(locale, "scopeProject"), () => {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "hi-picker-btn";
        const dev = project?.device;
        const core = snap.target?.core;
        btn.innerHTML = `<span class="hi-picker-main">${ICONS.chip()}<span class="hi-mono">${escapeHtml(dev || tInfo(locale, "deviceUnset"))}</span></span>${core ? `<span class="hi-muted">${escapeHtml(core)}</span>` : ""}${ICONS.chevronDown()}`;
        btn.onclick = () => post({ type: "openDevicePicker" });
        return btn;
      }),
    );

    // Row 3: ELF selector
    rows.append(
      this.kvRow(tInfo(locale, "labelElf"), tInfo(locale, "scopeProject"), () => {
        const group = document.createElement("div");
        group.className = "hi-control-row";
        const sel = document.createElement("select");
        sel.className = "hi-select hi-mono";
        sel.setAttribute("aria-label", tInfo(locale, "labelElf"));

        const elfs = project?.discoveredElfs ?? [];
        const currentElf = project?.elf ?? "";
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
          sel.append(new Option(`${rel}${suffix}`, currentElf));
          seen.add(currentElf);
        } else if (elfs.length === 0) {
          sel.append(new Option(tInfo(locale, "elfNone"), ""));
        }
        for (const item of elfs) {
          if (seen.has(item.path)) continue;
          seen.add(item.path);
          const age = formatAge(item.mtimeMs);
          sel.append(new Option(`${item.relPath}${age ? ` (${age})` : ""}`, item.path));
        }
        sel.append(new Option(tInfo(locale, "elfBrowse"), "__browse__"));
        if (currentElf) sel.value = currentElf;

        sel.onchange = () => {
          if (sel.value === "__browse__") {
            sel.value = currentElf;
            post({ type: "browseElf" });
          } else if (sel.value) {
            post({ type: "selectElf", path: sel.value });
          }
        };

        const buildBtn = this.iconButton(ICONS.build(), tInfo(locale, "buildReload"), () =>
          post({ type: "buildAndReload" }),
        );
        group.append(sel, buildBtn);
        return group;
      }),
    );

    // Row 4: SWD Speed & Flash policy side-by-side
    rows.append(
      this.kvRow(tInfo(locale, "labelSpeed"), tInfo(locale, "scopeProject"), () => {
        const row = document.createElement("div");
        row.className = "hi-inline-split";

        const speedSel = document.createElement("select");
        speedSel.className = "hi-select hi-select-compact hi-mono";
        speedSel.setAttribute("aria-label", tInfo(locale, "labelSpeed"));
        const curSpeed = project?.speedKhz ?? 4000;
        let matched = false;
        for (const opt of SPEED_OPTIONS) {
          const label = opt.value === "auto" ? tInfo(locale, "speedAuto") : opt.label;
          speedSel.append(new Option(label, String(opt.value)));
          if (opt.value === curSpeed) matched = true;
        }
        if (!matched && curSpeed) {
          speedSel.append(
            new Option(
              curSpeed >= 1000 ? `${curSpeed / 1000} MHz` : `${curSpeed} kHz`,
              String(curSpeed),
            ),
          );
        }
        speedSel.value = String(curSpeed);
        speedSel.onchange = () => {
          const val = speedSel.value === "auto" ? "auto" : Number(speedSel.value);
          post({ type: "setSpeed", speed: val });
        };

        const flashSeg = document.createElement("div");
        flashSeg.className = "hi-segmented";
        flashSeg.title = tInfo(locale, "labelFlash");
        const curFlash = project?.flash ?? "changed";
        for (const mode of ["changed", "always", "never"] as const) {
          const b = document.createElement("button");
          b.type = "button";
          b.className = `hi-seg-btn${curFlash === mode ? " is-active" : ""}`;
          b.textContent = tInfo(
            locale,
            mode === "changed" ? "flashChanged" : mode === "always" ? "flashAlways" : "flashNever",
          );
          b.onclick = () => post({ type: "setFlash", flash: mode });
          flashSeg.append(b);
        }

        row.append(speedSel, flashSeg);
        return row;
      }),
    );

    // Row 5: Core debug switches
    rows.append(
      this.kvRow(tInfo(locale, "labelDebug"), tInfo(locale, "scopeProject"), () => {
        const flags = document.createElement("div");
        flags.className = "hi-flags-row";
        const defs: Array<{
          key: "runToMain" | "maskInterruptsOnStep" | "vectorCatch";
          label: string;
          checked: boolean;
        }> = [
          {
            key: "runToMain",
            label: tInfo(locale, "flagRunToMain"),
            checked: project?.runToMain ?? true,
          },
          {
            key: "maskInterruptsOnStep",
            label: tInfo(locale, "flagMaskIrq"),
            checked: project?.maskInterruptsOnStep ?? true,
          },
          {
            key: "vectorCatch",
            label: tInfo(locale, "flagVectorCatch"),
            checked: project?.vectorCatch ?? true,
          },
        ];
        for (const def of defs) {
          const lbl = document.createElement("label");
          lbl.className = "hi-check-label";
          const input = document.createElement("input");
          input.type = "checkbox";
          input.checked = def.checked;
          input.onchange = () => post({ type: "setDebugFlag", key: def.key, value: input.checked });
          const txt = document.createElement("span");
          txt.textContent = def.label;
          lbl.append(input, txt);
          flags.append(lbl);
        }
        return flags;
      }),
    );

    left.append(rows);

    // Right Column: Memory Telemetry (focal point) + Freeze-on-halt + Support status
    const right = document.createElement("section");
    right.className = "hi-pane hi-pane-telemetry";

    const memHead = document.createElement("div");
    memHead.className = "hi-pane-title-row";
    memHead.innerHTML = `<span class="hi-pane-title">${escapeHtml(tInfo(locale, "memoryTitle"))}</span><span class="hi-muted hi-hint">${escapeHtml(tInfo(locale, "memoryHint"))}</span>`;
    right.append(memHead);

    const memList = document.createElement("div");
    memList.className = "hi-bar-list";
    const regions = snap.memoryMap?.regions ?? [];
    const primaryRegions = regions.filter((r) => r.usedBytes > 0 || r.size > 0).slice(0, 5);
    if (primaryRegions.length === 0) {
      const empty = document.createElement("div");
      empty.className = "hi-muted hi-mem-empty";
      empty.textContent = snap.loadingMap
        ? tInfo(locale, "memoryLoading")
        : tInfo(locale, "memoryUnavailable");
      memList.append(empty);
    } else {
      for (const r of primaryRegions) {
        const pct = r.size > 0 ? Math.min(100, (r.usedBytes / r.size) * 100) : 0;
        const delta = regionDelta(r.name, r.usedBytes, snap.previousBuild);
        const deltaText = formatDeltaBytes(delta);
        const deltaCls = delta && delta > 0 ? "is-pos" : delta && delta < 0 ? "is-neg" : "";

        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "hi-bar-row";
        btn.onclick = () => {
          this.activeView = "memmap";
          this.memoryMapView.selectRegion(r.name);
          this.render();
        };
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
        memList.append(btn);
      }
    }
    right.append(memList);

    // Freeze on halt strip + symbol-table popover
    const freezeBlock = document.createElement("div");
    freezeBlock.className = "hi-subblock";
    const freezeLabel = document.createElement("div");
    freezeLabel.className = "hi-subblock-label";
    freezeLabel.textContent = tInfo(locale, "freezeTitle");
    const freezeMount = document.createElement("div");
    this.freezePicker.renderInto(
      freezeMount,
      locale,
      snap.target?.overlay?.freeze ?? [],
      project?.freezeOnHalt ?? [],
      Boolean(snap.target?.overlay),
    );
    freezeBlock.append(freezeLabel, freezeMount);
    right.append(freezeBlock);

    // Quiet Support Status Line (Overlay + SVD)
    const supportRow = document.createElement("div");
    supportRow.className = "hi-support-row";
    const ovName = snap.target?.overlay?.family ?? tInfo(locale, "supportNone");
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
    if (snap.svdResolvedPath) {
      svdPart.title = snap.svdResolvedPath;
    }

    supportRow.append(ovPart, svdPart);
    if (snap.svdStatus === "missing" && project?.device) {
      const fetchBtn = document.createElement("button");
      fetchBtn.type = "button";
      fetchBtn.className = "hi-ghost-btn";
      fetchBtn.innerHTML = `${ICONS.download()}<span>${escapeHtml(tInfo(locale, "fetchSvd"))}</span>`;
      fetchBtn.onclick = () => post({ type: "fetchSvd" });
      supportRow.append(fetchBtn);
    }
    right.append(supportRow);

    grid.append(left, right);
    container.append(grid);

    // Tier 2: Progressive Disclosure Accordions (collapsed by default)
    const disclosures = document.createElement("div");
    disclosures.className = "hi-disclosures";
    disclosures.append(
      this.buildHardwareDisclosure(snap, locale),
      this.buildProvenanceDisclosure(snap, locale),
      this.buildDaemonDisclosure(snap, locale),
    );
    container.append(disclosures);
  }

  private buildHardwareDisclosure(snap: InfoSnapshot, locale: InfoLocale): HTMLDetailsElement {
    const details = document.createElement("details");
    details.className = "hi-disclosure";
    const regCount = snap.target?.memoryRegions.length ?? 0;
    const postCount = snap.target?.overlay?.postConnect.length ?? 0;
    const summary = document.createElement("summary");
    summary.innerHTML = `${ICONS.chevronRight()}<span>${escapeHtml(tInfo(locale, "accHardware"))}</span><span class="hi-muted hi-mono">${regCount} / ${postCount}</span>`;
    details.append(summary);

    const body = document.createElement("div");
    body.className = "hi-disclosure-body";
    if (snap.target) {
      const table = document.createElement("table");
      table.className = "hi-table";
      table.innerHTML = `<thead><tr><th>${escapeHtml(tInfo(locale, "colRegion"))}</th><th>${escapeHtml(tInfo(locale, "colKind"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colRange"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colSize"))}</th></tr></thead>`;
      const tbody = table.createTBody();
      for (const r of snap.target.memoryRegions) {
        const tr = tbody.insertRow();
        tr.insertCell().textContent = r.name;
        tr.insertCell().textContent = r.kind;
        const rangeCell = tr.insertCell();
        rangeCell.className = "hi-num hi-mono hi-muted";
        rangeCell.textContent = `0x${r.start.toString(16).padStart(8, "0")} - 0x${r.end.toString(16).padStart(8, "0")}`;
        const sizeCell = tr.insertCell();
        sizeCell.className = "hi-num hi-mono";
        sizeCell.textContent = formatBytes(r.size);
      }
      body.append(table);

      if (snap.target.overlay && snap.target.overlay.postConnect.length > 0) {
        const sub = document.createElement("div");
        sub.className = "hi-subhead";
        sub.textContent = tInfo(locale, "postConnectHeading");
        body.append(sub);
        for (const reg of snap.target.overlay.postConnect) {
          const line = document.createElement("div");
          line.className = "hi-mono hi-detail-line";
          line.textContent = `${reg.name}  0x${reg.addr.toString(16).toUpperCase().padStart(8, "0")} |= 0x${reg.set.toString(16).toUpperCase().padStart(8, "0")}`;
          body.append(line);
        }
      }
      if (snap.target.flashAlgorithms.length > 0) {
        const sub = document.createElement("div");
        sub.className = "hi-subhead";
        sub.textContent = `${tInfo(locale, "flashAlgosHeading")}: ${snap.target.flashAlgorithms.join(", ")}`;
        body.append(sub);
      }
    }
    details.append(body);
    return details;
  }

  private buildProvenanceDisclosure(snap: InfoSnapshot, locale: InfoLocale): HTMLDetailsElement {
    const details = document.createElement("details");
    details.className = "hi-disclosure";
    const summary = document.createElement("summary");
    summary.innerHTML = `${ICONS.chevronRight()}<span>${escapeHtml(tInfo(locale, "accProvenance"))}</span>`;
    details.append(summary);

    const body = document.createElement("div");
    body.className = "hi-disclosure-body";
    const p = snap.project;
    if (p) {
      const prov = p.provenance ?? {};
      const entries: Array<[string, string, string]> = [
        ["device", p.device ?? "—", prov.device ?? "default"],
        ["elf", p.elf ?? "—", prov.elf ?? "default"],
        [
          "probe",
          [p.probeKind, p.probeSelector].filter(Boolean).join(" ") || "auto",
          prov.probe ?? "default",
        ],
        ["interface", p.interface ?? "SWD", prov.interface ?? "default"],
        ["speedKhz", p.speedKhz ? `${p.speedKhz} kHz` : "4000 kHz", prov.speedKhz ?? "default"],
        ["flash", p.flash ?? "changed", prov.flash ?? "default"],
        ["svd", p.svd ?? snap.svdResolvedPath ?? "—", prov.svd ?? "auto"],
        ["buildCommand", p.buildCommand ?? "—", prov.buildCommand ?? "default"],
      ];
      const table = document.createElement("table");
      table.className = "hi-table";
      table.innerHTML = `<thead><tr><th>${escapeHtml(tInfo(locale, "colField"))}</th><th>${escapeHtml(tInfo(locale, "colValue"))}</th><th>${escapeHtml(tInfo(locale, "colSource"))}</th></tr></thead>`;
      const tbody = table.createTBody();
      for (const [k, v, src] of entries) {
        const tr = tbody.insertRow();
        const kCell = tr.insertCell();
        kCell.className = "hi-mono";
        kCell.textContent = k;
        const vCell = tr.insertCell();
        vCell.className = "hi-mono hi-truncate";
        vCell.textContent = v;
        vCell.title = v;
        const sCell = tr.insertCell();
        sCell.className = "hi-muted hi-mono";
        sCell.textContent = src;
      }
      body.append(table);

      const links = document.createElement("div");
      links.className = "hi-inline-actions";
      const projBtn = document.createElement("button");
      projBtn.type = "button";
      projBtn.className = "hi-link-btn";
      projBtn.textContent = tInfo(locale, "openProjectYaml");
      projBtn.onclick = () => post({ type: "openYaml", which: "project" });
      const localBtn = document.createElement("button");
      localBtn.type = "button";
      localBtn.className = "hi-link-btn";
      localBtn.textContent = tInfo(locale, "openLocalYaml");
      localBtn.onclick = () => post({ type: "openYaml", which: "local" });
      links.append(projBtn, localBtn);
      body.append(links);
    }
    details.append(body);
    return details;
  }

  private buildDaemonDisclosure(snap: InfoSnapshot, locale: InfoLocale): HTMLDetailsElement {
    const details = document.createElement("details");
    details.className = "hi-disclosure";
    const summary = document.createElement("summary");
    summary.innerHTML = `${ICONS.chevronRight()}<span>${escapeHtml(tInfo(locale, "accDaemon"))}</span>`;
    details.append(summary);

    const body = document.createElement("div");
    body.className = "hi-disclosure-body";
    this.fillSessionDetails(body, snap.session, locale);
    details.append(body);
    return details;
  }

  private fillSessionDetails(container: HTMLElement, s: SessionPulse, locale: InfoLocale): void {
    container.replaceChildren();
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
    for (const [k, v] of lines) {
      const row = document.createElement("div");
      row.className = "hi-detail-kv";
      row.innerHTML = `<span class="hi-muted">${escapeHtml(k)}</span><span class="hi-mono hi-truncate" title="${escapeHtml(v)}">${escapeHtml(v)}</span>`;
      container.append(row);
    }

    const actions = document.createElement("div");
    actions.className = "hi-inline-actions";
    const logBtn = document.createElement("button");
    logBtn.type = "button";
    logBtn.className = "hi-ghost-btn";
    logBtn.innerHTML = `${ICONS.terminal()}<span>${escapeHtml(tInfo(locale, "openLog"))}</span>`;
    logBtn.onclick = () => post({ type: "openServeLog" });

    const diagBtn = document.createElement("button");
    diagBtn.type = "button";
    diagBtn.className = "hi-ghost-btn";
    diagBtn.innerHTML = `${ICONS.copy()}<span>${escapeHtml(tInfo(locale, "copyDiagnostics"))}</span>`;
    diagBtn.onclick = () => post({ type: "copyDiagnostics" });

    actions.append(logBtn, diagBtn);
    container.append(actions);
  }

  private updateSessionPulse(): void {
    const btn = this.pulseBtn;
    const snap = this.snapshot;
    if (!btn || !snap) return;
    const s = snap.session;
    const locale = this.locale;
    btn.className = `hi-pulse-btn${s.connected ? " is-live" : s.daemonOnline ? " is-idle" : ""}`;
    const label = s.connected
      ? [s.probeKind || "Probe", s.device, s.speedKhz ? `${s.speedKhz / 1000} MHz` : null]
          .filter(Boolean)
          .join(" ")
      : s.daemonOnline
        ? tInfo(locale, "sessionDaemonIdle")
        : tInfo(locale, "sessionOffline");
    btn.innerHTML = `${ICONS.dot(s.connected)}<span class="hi-mono">${escapeHtml(label)}</span>`;
    if (this.pulsePopover) {
      this.fillSessionDetails(this.pulsePopover, s, locale);
    }
  }

  private toggleSessionPopover(): void {
    if (this.sessionPopoverOpen) {
      this.closeSessionPopover();
      return;
    }
    const snap = this.snapshot;
    const anchor = this.pulseBtn;
    if (!snap || !anchor) return;
    this.sessionPopoverOpen = true;
    const pop = document.createElement("div");
    pop.className = "hi-session-popover";
    this.fillSessionDetails(pop, snap.session, this.locale);
    document.body.append(pop);
    const rect = anchor.getBoundingClientRect();
    pop.style.top = `${rect.bottom + 4}px`;
    pop.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 310))}px`;
    this.pulsePopover = pop;
  }

  private closeSessionPopover(): void {
    this.sessionPopoverOpen = false;
    this.pulsePopover?.remove();
    this.pulsePopover = null;
  }

  private showToast(toast: InfoToast): void {
    if (!this.toastEl) return;
    if (this.toastTimer) window.clearTimeout(this.toastTimer);
    this.toastEl.hidden = false;
    this.toastEl.className = `hi-toast${toast.tone === "error" ? " is-error" : ""}`;
    this.toastEl.replaceChildren();

    const msg = document.createElement("span");
    msg.textContent = toast.message;
    this.toastEl.append(msg);

    if (toast.canUndo) {
      const undoBtn = document.createElement("button");
      undoBtn.type = "button";
      undoBtn.className = "hi-link-btn";
      undoBtn.textContent = tInfo(this.locale, "undo");
      undoBtn.onclick = () => {
        if (this.toastEl) this.toastEl.hidden = true;
        post({ type: "undoLastWrite" });
      };
      this.toastEl.append(undoBtn);
    }

    this.toastTimer = window.setTimeout(() => {
      if (this.toastEl) this.toastEl.hidden = true;
    }, 3500);
  }

  private kvRow(label: string, scope: string, buildControl: () => HTMLElement): HTMLElement {
    const row = document.createElement("div");
    row.className = "hi-kv-row";
    const lbl = document.createElement("div");
    lbl.className = "hi-kv-label";
    lbl.title = scope;
    lbl.textContent = label;
    const ctrl = document.createElement("div");
    ctrl.className = "hi-kv-control";
    ctrl.append(buildControl());
    row.append(lbl, ctrl);
    return row;
  }

  private iconButton(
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
}

new InfoApp();
