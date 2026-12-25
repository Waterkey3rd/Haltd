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

const SPEED_OPTIONS: Array<{ label: string; value: number | "auto" }> = [
  { label: "1 MHz", value: 1000 },
  { label: "2 MHz", value: 2000 },
  { label: "4 MHz", value: 4000 },
  { label: "8 MHz", value: 8000 },
  { label: "12 MHz", value: 12000 },
  { label: "24 MHz", value: 24000 },
  { label: "Auto", value: "auto" },
];

export interface OverviewCallbacks {
  post: (msg: InfoWebviewMessage) => void;
  onSelectRegion: (regionName: string) => void;
  freezePicker: FreezePicker;
}

export function escapeHtml(text: string): string {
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

function kvRow(label: string, scope: string, buildControl: () => HTMLElement): HTMLElement {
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

export function fillSessionDetails(
  container: HTMLElement,
  s: SessionPulse,
  locale: InfoLocale,
  post: (msg: InfoWebviewMessage) => void,
): void {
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

export function renderOverview(
  container: HTMLElement,
  snap: InfoSnapshot,
  locale: InfoLocale,
  cb: OverviewCallbacks,
): void {
  const grid = document.createElement("div");
  grid.className = "hi-overview-grid";
  grid.append(buildControlsPane(snap, locale, cb), buildTelemetryPane(snap, locale, cb));
  container.append(grid);

  const disclosures = document.createElement("div");
  disclosures.className = "hi-disclosures";
  disclosures.append(
    buildHardwareDisclosure(snap, locale),
    buildProvenanceDisclosure(snap, locale, cb.post),
    buildDaemonDisclosure(snap, locale, cb.post),
  );
  container.append(disclosures);
}

function buildControlsPane(
  snap: InfoSnapshot,
  locale: InfoLocale,
  cb: OverviewCallbacks,
): HTMLElement {
  const { post } = cb;
  const project = snap.project;
  const left = document.createElement("section");
  left.className = "hi-pane hi-pane-controls";

  const ctrlHead = document.createElement("div");
  ctrlHead.className = "hi-pane-title";
  ctrlHead.textContent = tInfo(locale, "sectionTarget");
  left.append(ctrlHead);

  const rows = document.createElement("div");
  rows.className = "hi-kv-grid";

  // Probe selector + USB refresh + LAN scan
  rows.append(
    kvRow(tInfo(locale, "labelProbe"), tInfo(locale, "scopeLocal"), () => {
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

      group.append(
        sel,
        makeIconButton(
          ICONS.refresh(),
          tInfo(locale, "probeRefreshTitle"),
          () => post({ type: "refreshProbes", lan: false }),
          snap.loadingProbes ? "is-spin" : "",
        ),
        makeIconButton(
          ICONS.lan(),
          tInfo(locale, "probeLanTitle"),
          () => post({ type: "refreshProbes", lan: true }),
          snap.probesScannedLan ? "is-active" : "",
        ),
      );
      return group;
    }),
  );

  // Device picker
  rows.append(
    kvRow(tInfo(locale, "labelDevice"), tInfo(locale, "scopeProject"), () => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "hi-picker-btn";
      const dev = project?.device;
      const core = snap.target?.core;
      btn.title = dev ? (core ? `${dev} (${core})` : dev) : tInfo(locale, "deviceUnset");
      btn.innerHTML = `<span class="hi-picker-main">${ICONS.chip()}<span class="hi-picker-name hi-mono">${escapeHtml(dev || tInfo(locale, "deviceUnset"))}</span></span>${core ? `<span class="hi-picker-meta hi-muted">${escapeHtml(core)}</span>` : ""}${ICONS.chevronDown()}`;
      btn.onclick = () => post({ type: "openDevicePicker" });
      return btn;
    }),
  );

  // ELF dropdown + Build & Reload
  rows.append(
    kvRow(tInfo(locale, "labelElf"), tInfo(locale, "scopeProject"), () => {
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

      group.append(
        sel,
        makeIconButton(ICONS.build(), tInfo(locale, "buildReload"), () =>
          post({ type: "buildAndReload" }),
        ),
      );
      return group;
    }),
  );

  // SWD Speed
  rows.append(
    kvRow(tInfo(locale, "labelSpeed"), tInfo(locale, "scopeProject"), () => {
      const speedSel = document.createElement("select");
      speedSel.className = "hi-select hi-mono";
      speedSel.setAttribute("aria-label", tInfo(locale, "labelSpeed"));
      const curSpeed: number | "auto" = project?.speedAuto ? "auto" : (project?.speedKhz ?? 4000);
      let matched = false;
      for (const opt of SPEED_OPTIONS) {
        const label = opt.value === "auto" ? tInfo(locale, "speedAuto") : opt.label;
        speedSel.append(new Option(label, String(opt.value)));
        if (opt.value === curSpeed) matched = true;
      }
      if (!matched && typeof curSpeed === "number" && curSpeed > 0) {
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
      return speedSel;
    }),
  );

  // Flash-on-launch policy (dedicated row with clear mode explanation)
  rows.append(
    kvRow(tInfo(locale, "labelFlash"), tInfo(locale, "scopeProject"), () => {
      const wrap = document.createElement("div");
      wrap.className = "hi-flash-block";

      const flashSeg = document.createElement("div");
      flashSeg.className = "hi-segmented";
      flashSeg.setAttribute("role", "group");
      flashSeg.setAttribute("aria-label", tInfo(locale, "labelFlash"));
      const curFlash = project?.flash ?? "changed";
      const flashModes: Array<{
        mode: "changed" | "always" | "never";
        labelKey: "flashChanged" | "flashAlways" | "flashNever";
        hintKey: "flashHintChanged" | "flashHintAlways" | "flashHintNever";
      }> = [
        { mode: "changed", labelKey: "flashChanged", hintKey: "flashHintChanged" },
        { mode: "always", labelKey: "flashAlways", hintKey: "flashHintAlways" },
        { mode: "never", labelKey: "flashNever", hintKey: "flashHintNever" },
      ];
      for (const item of flashModes) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = `hi-seg-btn${curFlash === item.mode ? " is-active" : ""}`;
        b.textContent = tInfo(locale, item.labelKey);
        b.title = tInfo(locale, item.hintKey);
        b.onclick = () => post({ type: "setFlash", flash: item.mode });
        flashSeg.append(b);
      }

      const activeHintKey =
        curFlash === "always"
          ? "flashHintAlways"
          : curFlash === "never"
            ? "flashHintNever"
            : "flashHintChanged";
      const note = document.createElement("div");
      note.className = "hi-field-note";
      note.textContent = tInfo(locale, activeHintKey);

      wrap.append(flashSeg, note);
      return wrap;
    }),
  );

  // Core debug switches
  rows.append(
    kvRow(tInfo(locale, "labelDebug"), tInfo(locale, "scopeProject"), () => {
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
  return left;
}

function buildTelemetryPane(
  snap: InfoSnapshot,
  locale: InfoLocale,
  cb: OverviewCallbacks,
): HTMLElement {
  const project = snap.project;
  const right = document.createElement("section");
  right.className = "hi-pane hi-pane-telemetry";

  const memHead = document.createElement("div");
  memHead.className = "hi-pane-title-row";
  memHead.innerHTML = `<span class="hi-pane-title">${escapeHtml(tInfo(locale, "memoryTitle"))}</span><span class="hi-muted hi-hint">${escapeHtml(tInfo(locale, "memoryHint"))}</span>`;
  right.append(memHead);

  const memList = document.createElement("div");
  memList.className = "hi-bar-list";
  const primaryRegions = (snap.memoryMap?.regions ?? [])
    .filter((r) => r.usedBytes > 0 || r.size > 0)
    .slice(0, 5);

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
      btn.onclick = () => cb.onSelectRegion(r.name);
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

  // Freeze-on-halt strip + symbol-table popover
  const freezeBlock = document.createElement("div");
  freezeBlock.className = "hi-subblock";
  const freezeLabel = document.createElement("div");
  freezeLabel.className = "hi-subblock-label";
  freezeLabel.textContent = tInfo(locale, "freezeTitle");
  const freezeMount = document.createElement("div");
  cb.freezePicker.renderInto(
    freezeMount,
    locale,
    snap.target?.overlay?.freeze ?? [],
    project?.freezeOnHalt ?? [],
    Boolean(snap.target?.overlay),
  );
  freezeBlock.append(freezeLabel, freezeMount);
  right.append(freezeBlock);

  // Support status line (Overlay + SVD)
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
  if (snap.svdResolvedPath) svdPart.title = snap.svdResolvedPath;

  supportRow.append(ovPart, svdPart);
  if (snap.svdStatus === "missing" && project?.device) {
    const fetchBtn = document.createElement("button");
    fetchBtn.type = "button";
    fetchBtn.className = "hi-ghost-btn";
    fetchBtn.innerHTML = `${ICONS.download()}<span>${escapeHtml(tInfo(locale, "fetchSvd"))}</span>`;
    fetchBtn.onclick = () => cb.post({ type: "fetchSvd" });
    supportRow.append(fetchBtn);
  }
  right.append(supportRow);
  return right;
}

function buildHardwareDisclosure(snap: InfoSnapshot, locale: InfoLocale): HTMLDetailsElement {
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

function buildProvenanceDisclosure(
  snap: InfoSnapshot,
  locale: InfoLocale,
  post: (msg: InfoWebviewMessage) => void,
): HTMLDetailsElement {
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
      [
        "speedKhz",
        p.speedAuto ? "auto" : p.speedKhz ? `${p.speedKhz} kHz` : "4000 kHz",
        prov.speedKhz ?? "default",
      ],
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

function buildDaemonDisclosure(
  snap: InfoSnapshot,
  locale: InfoLocale,
  post: (msg: InfoWebviewMessage) => void,
): HTMLDetailsElement {
  const details = document.createElement("details");
  details.className = "hi-disclosure";
  const summary = document.createElement("summary");
  summary.innerHTML = `${ICONS.chevronRight()}<span>${escapeHtml(tInfo(locale, "accDaemon"))}</span>`;
  details.append(summary);

  const body = document.createElement("div");
  body.className = "hi-disclosure-body";
  fillSessionDetails(body, snap.session, locale, post);
  details.append(body);
  return details;
}
