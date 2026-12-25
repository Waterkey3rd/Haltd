import { formatBytes } from "../../infoPanelCore";
import type { InfoSnapshot, InfoWebviewMessage, SessionPulse } from "../../shared/infoProtocol";
import { type InfoLocale, tInfo } from "./i18n";
import { ICONS } from "./icons";

export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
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

/**
 * Persistent `<details>` accordions for Hardware, Provenance, and Daemon diagnostics.
 * Preserves open/closed state across snapshot refreshes and only patches bodies on change.
 */
export class OverviewDisclosures {
  readonly root: HTMLDivElement;
  private readonly hwCountEl: HTMLSpanElement;
  private readonly hwBody: HTMLDivElement;
  private readonly provBody: HTMLDivElement;
  private readonly daemonBody: HTMLDivElement;
  private lastHwSig = "";
  private lastProvSig = "";
  private lastDaemonSig = "";

  constructor(
    locale: InfoLocale,
    private readonly post: (msg: InfoWebviewMessage) => void,
  ) {
    this.root = document.createElement("div");
    this.root.className = "hi-disclosures";

    const hw = this.makeAccordion(tInfo(locale, "accHardware"), true);
    this.hwCountEl = hw.countEl!;
    this.hwBody = hw.body;

    const prov = this.makeAccordion(tInfo(locale, "accProvenance"), false);
    this.provBody = prov.body;

    const daemon = this.makeAccordion(tInfo(locale, "accDaemon"), false);
    this.daemonBody = daemon.body;

    this.root.append(hw.details, prov.details, daemon.details);
  }

  private makeAccordion(
    title: string,
    withCount: boolean,
  ): { details: HTMLDetailsElement; body: HTMLDivElement; countEl?: HTMLSpanElement } {
    const details = document.createElement("details");
    details.className = "hi-disclosure";
    const summary = document.createElement("summary");
    summary.innerHTML = `${ICONS.chevronRight()}<span>${escapeHtml(title)}</span>`;
    let countEl: HTMLSpanElement | undefined;
    if (withCount) {
      countEl = document.createElement("span");
      countEl.className = "hi-muted hi-mono";
      summary.append(countEl);
    }
    const body = document.createElement("div");
    body.className = "hi-disclosure-body";
    details.append(summary, body);
    return { details, body, countEl };
  }

  update(snap: InfoSnapshot, locale: InfoLocale): void {
    this.updateHardware(snap, locale);
    this.updateProvenance(snap, locale);
    this.updateDaemon(snap.session, locale);
  }

  updateSession(session: SessionPulse, locale: InfoLocale): void {
    this.updateDaemon(session, locale);
  }

  private updateHardware(snap: InfoSnapshot, locale: InfoLocale): void {
    const target = snap.target;
    const sig = `${locale}:${JSON.stringify(target)}`;
    if (sig === this.lastHwSig) return;
    this.lastHwSig = sig;

    const regCount = target?.memoryRegions.length ?? 0;
    const postCount = target?.overlay?.postConnect.length ?? 0;
    this.hwCountEl.textContent = `${regCount} / ${postCount}`;
    this.hwBody.replaceChildren();
    if (!target) return;

    const table = document.createElement("table");
    table.className = "hi-table";
    table.innerHTML = `<thead><tr><th>${escapeHtml(tInfo(locale, "colRegion"))}</th><th>${escapeHtml(tInfo(locale, "colKind"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colRange"))}</th><th class="hi-num">${escapeHtml(tInfo(locale, "colSize"))}</th></tr></thead>`;
    const tbody = table.createTBody();
    for (const r of target.memoryRegions) {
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
    this.hwBody.append(table);

    if (target.overlay && target.overlay.postConnect.length > 0) {
      const sub = document.createElement("div");
      sub.className = "hi-subhead";
      sub.textContent = tInfo(locale, "postConnectHeading");
      this.hwBody.append(sub);
      for (const reg of target.overlay.postConnect) {
        const line = document.createElement("div");
        line.className = "hi-mono hi-detail-line";
        line.textContent = `${reg.name}  0x${reg.addr.toString(16).toUpperCase().padStart(8, "0")} |= 0x${reg.set.toString(16).toUpperCase().padStart(8, "0")}`;
        this.hwBody.append(line);
      }
    }
    if (target.flashAlgorithms.length > 0) {
      const sub = document.createElement("div");
      sub.className = "hi-subhead";
      sub.textContent = `${tInfo(locale, "flashAlgosHeading")}: ${target.flashAlgorithms.join(", ")}`;
      this.hwBody.append(sub);
    }
  }

  private updateProvenance(snap: InfoSnapshot, locale: InfoLocale): void {
    const p = snap.project;
    const entries: Array<[string, string, string]> = p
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
    const sig = `${locale}:${JSON.stringify(entries)}`;
    if (sig === this.lastProvSig) return;
    this.lastProvSig = sig;

    this.provBody.replaceChildren();
    if (!p) return;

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
    this.provBody.append(table);

    const links = document.createElement("div");
    links.className = "hi-inline-actions";
    const projBtn = document.createElement("button");
    projBtn.type = "button";
    projBtn.className = "hi-link-btn";
    projBtn.textContent = tInfo(locale, "openProjectYaml");
    projBtn.onclick = () => this.post({ type: "openYaml", which: "project" });
    const localBtn = document.createElement("button");
    localBtn.type = "button";
    localBtn.className = "hi-link-btn";
    localBtn.textContent = tInfo(locale, "openLocalYaml");
    localBtn.onclick = () => this.post({ type: "openYaml", which: "local" });
    links.append(projBtn, localBtn);
    this.provBody.append(links);
  }

  private updateDaemon(session: SessionPulse, locale: InfoLocale): void {
    const sig = `${locale}:${JSON.stringify(session)}`;
    if (sig === this.lastDaemonSig) return;
    this.lastDaemonSig = sig;
    fillSessionDetails(this.daemonBody, session, locale, this.post);
  }
}
