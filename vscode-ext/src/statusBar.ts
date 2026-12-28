import * as vscode from "vscode";
import type { DataClient } from "./dataClient";

import { reviewPreviewControl, reviewPreviewParameter, reviewPreviewTool } from "./debugSession";
import type { PreviewStatus } from "./shared/protocol";

const STATUS_MS = 1000;

export function describeSpeed(speed: unknown): string {
  if (typeof speed === "number") {
    return speed >= 1000 ? `${speed / 1000}MHz` : `${speed}kHz`;
  }
  return "4MHz";
}

export interface Stats {
  hss: { records: number; lost: number; skipped?: number };
}

function probeLabel(probe: unknown): string {
  const kind =
    typeof probe === "string"
      ? probe
      : typeof probe === "object" && probe !== null && "kind" in probe
        ? String((probe as { kind?: unknown }).kind ?? "")
        : "";
  switch (kind.trim().toLowerCase()) {
    case "jlink":
    case "j-link":
      return "J-Link";
    case "xrdap":
    case "xr-dap":
      return "XR-DAP";
    case "probe-rs":
    case "probers":
      return "probe-rs";
    default:
      return "Haltd";
  }
}

export class StatusBar implements vscode.Disposable {
  private readonly item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  private session: vscode.DebugSession | undefined;
  private lastRecords = 0;
  private reviewing = false;
  private cancelPending = false;
  private refreshId = 0;
  cancellation(pending: boolean): void {
    this.cancelPending = pending;
    if (pending) this.render(vscode.l10n.t(" │ Cancel accepted; waiting for stop"));
    else this.render("");
  }
  private readonly reviewed = new Set<number>();
  private readonly reviewedTools = new Set<number>();
  private busyText: string | undefined;
  private readonly timer: NodeJS.Timeout;

  constructor(private readonly client: DataClient) {
    this.item.command = "haltd.showStats";
    this.timer = setInterval(() => void this.refresh(), STATUS_MS);
  }

  connected(session: vscode.DebugSession): void {
    this.refreshId++;
    this.cancelPending = false;
    this.session = session;
    this.reviewed.clear();
    this.reviewedTools.clear();
    this.item.tooltip = undefined;
    this.busyText = undefined;
    this.render("");
    this.item.show();
  }

  busy(text: string): void {
    this.busyText = text;
    this.item.text = `$(sync~spin) ${text}`;
    this.item.show();
  }

  hide(): void {
    const id = ++this.refreshId;
    this.session = undefined;
    this.item.hide();
    // Recovery can terminate DAP before the next regular refresh.
    if (this.client.channel === "preview" && this.client.connected) {
      void this.client
        .call<PreviewStatus>("preview.status")
        .then((status) => {
          if (
            id === this.refreshId &&
            !this.session &&
            status.phaseDetail.kind === "recovery_required"
          ) {
            this.showRecovery(status.phaseDetail.reason ?? "");
          }
        })
        .catch(() => undefined);
    }
  }

  private showRecovery(reason: string): void {
    this.item.text = vscode.l10n.t("$(warning) Haltd: flash blocked; reconnect to recover");
    this.item.tooltip = reason;
    this.item.show();
  }

  private render(detail: string): void {
    if (this.session && !this.busyText) {
      const { device, speed, probe, probeKind } = this.session.configuration;
      this.item.text = `$(plug) ${probeLabel(probeKind ?? probe)} ${device} ● ${describeSpeed(speed)}${detail}`;
    }
  }

  private async refresh(): Promise<void> {
    if (!this.session || !this.client.connected) {
      return;
    }
    const id = ++this.refreshId;
    try {
      if (this.client.channel === "preview") {
        const session = this.session;
        const status = await this.client.call<PreviewStatus>("preview.status");
        if (session !== this.session || id !== this.refreshId) return;
        if (status.phaseDetail.kind === "recovery_required") {
          this.showRecovery(status.phaseDetail.reason ?? "");
          return;
        }
        if (status.phaseDetail.flashBlocked) {
          this.render(vscode.l10n.t(" │ Reload: flash blocked"));
          return;
        }
        if (this.cancelPending || status.phaseDetail.kind === "stepping") {
          this.render(
            this.cancelPending
              ? vscode.l10n.t(" │ Cancel accepted; waiting for stop")
              : vscode.l10n.t(" │ Stepping"),
          );
          return;
        }
        const proposal = status.pendingParams?.[0];
        if (
          status.owner?.role === "dap" &&
          proposal &&
          !this.reviewing &&
          status.phaseDetail.kind === "idle"
        ) {
          this.reviewing = true;
          void reviewPreviewParameter(session, status, proposal)
            .catch((e) => vscode.window.showWarningMessage(String(e)))
            .finally(() => {
              this.reviewing = false;
            });
        }
        const toolRequest = status.pendingToolApprovals?.find(
          (a) => !this.reviewedTools.has(a.approvalId),
        );
        if (
          status.owner?.role === "dap" &&
          toolRequest &&
          !this.reviewing &&
          status.phaseDetail.kind === "idle"
        ) {
          this.reviewing = true;
          this.reviewedTools.add(toolRequest.approvalId);
          void reviewPreviewTool(session, status, toolRequest)
            .catch((error) => vscode.window.showWarningMessage(String(error)))
            .finally(() => {
              this.reviewing = false;
            });
        }
        const request = status.pendingApprovals.find((a) => !this.reviewed.has(a.approvalId));
        if (status.owner?.role === "dap" && request && !this.reviewing) {
          this.reviewing = true;
          this.reviewed.add(request.approvalId);
          void reviewPreviewControl(session, status, request)
            .catch((error) => vscode.window.showWarningMessage(String(error)))
            .finally(() => {
              this.reviewing = false;
            });
        }
      }
      const stats = await this.client.call<Stats>("session.stats");
      if (id !== this.refreshId || this.cancelPending) return;
      const rate = stats.hss.records - this.lastRecords;
      this.lastRecords = stats.hss.records;
      const skip = stats.hss.skipped ?? 0;
      const rateText = rate >= 1000 ? `${(rate / 1000).toFixed(1)}kHz` : `${rate}Hz`;
      const skipText = skip > 0 ? ` ${skip} skip` : "";
      this.render(rate > 0 ? ` │ ${rateText} ${stats.hss.lost} drop${skipText}` : "");
    } catch {
      // Reconnecting; the next tick tries again.
    }
  }

  dispose(): void {
    clearInterval(this.timer);
    this.item.dispose();
  }
}
