import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import { reviewPreviewControl, reviewPreviewParameter, reviewPreviewTool } from "./debugSession";
import type { BrokerStatus } from "./shared/protocol";

export function describeSpeed(speed: unknown): string {
  return typeof speed === "number"
    ? speed >= 1000
      ? `${speed / 1000}MHz`
      : `${speed}kHz`
    : "4MHz";
}

function probeLabel(probe: unknown): string {
  const kind =
    typeof probe === "string"
      ? probe
      : typeof probe === "object" && probe !== null && "kind" in probe
        ? String((probe as { kind?: unknown }).kind ?? "")
        : "";
  const low = kind.trim().toLowerCase();
  if (low === "jlink" || low === "j-link") return "J-Link";
  if (low === "xrdap" || low === "xr-dap") return "XR-DAP";
  if (low === "probe-rs" || low === "probers") return "probe-rs";
  return "Haltd";
}

export class StatusBar implements vscode.Disposable {
  private readonly item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  private session?: vscode.DebugSession;
  private lastRecords = 0;
  private reviewing = false;
  private cancelPending = false;
  private refreshId = 0;
  private readonly reviewed = new Set<number>();
  private readonly reviewedTools = new Set<number>();
  private busyText?: string;
  private readonly timer: NodeJS.Timeout;

  constructor(private readonly client: DataClient) {
    this.item.command = "haltd.showStats";
    this.timer = setInterval(() => void this.refresh(), 1000);
  }

  cancellation(pending: boolean): void {
    this.cancelPending = pending;
    this.render(pending ? vscode.l10n.t(" │ Cancel accepted; waiting for stop") : "");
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
    if (this.client.connected) {
      void this.client
        .call<BrokerStatus>("broker.status")
        .then((s) => {
          if (
            id === this.refreshId &&
            !this.session &&
            s.phaseDetail.kind === "recovery_required"
          ) {
            this.showRecovery(s.phaseDetail.reason ?? "");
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

  private runReview(task: Promise<void>): void {
    this.reviewing = true;
    void task
      .catch((e) => vscode.window.showWarningMessage(String(e)))
      .finally(() => {
        this.reviewing = false;
      });
  }

  private async refresh(): Promise<void> {
    if (!this.session || !this.client.connected) return;
    const id = ++this.refreshId;
    const session = this.session;
    try {
      const status = await this.client.call<BrokerStatus>("broker.status");
      if (session !== this.session || id !== this.refreshId) return;
      if (status.phaseDetail.kind === "recovery_required") {
        return this.showRecovery(status.phaseDetail.reason ?? "");
      }
      if (status.phaseDetail.flashBlocked)
        return this.render(vscode.l10n.t(" │ Reload: flash blocked"));
      if (this.cancelPending || status.phaseDetail.kind === "stepping") {
        return this.render(
          this.cancelPending
            ? vscode.l10n.t(" │ Cancel accepted; waiting for stop")
            : vscode.l10n.t(" │ Stepping"),
        );
      }
      if (status.owner?.role === "dap" && !this.reviewing) {
        const proposal = status.phaseDetail.kind === "idle" ? status.pendingParams?.[0] : undefined;
        const toolReq =
          status.phaseDetail.kind === "idle"
            ? status.pendingToolApprovals?.find((a) => !this.reviewedTools.has(a.approvalId))
            : undefined;
        const ctrlReq = status.pendingApprovals.find((a) => !this.reviewed.has(a.approvalId));
        if (proposal) {
          this.runReview(reviewPreviewParameter(session, status, proposal));
        } else if (toolReq) {
          this.reviewedTools.add(toolReq.approvalId);
          this.runReview(reviewPreviewTool(session, status, toolReq));
        } else if (ctrlReq) {
          this.reviewed.add(ctrlReq.approvalId);
          this.runReview(reviewPreviewControl(session, status, ctrlReq));
        }
      }
      const stats = await this.client.call<{
        hss: { records: number; lost: number; skipped?: number };
      }>("session.stats");
      if (id !== this.refreshId || this.cancelPending) return;
      const rate = stats.hss.records - this.lastRecords;
      this.lastRecords = stats.hss.records;
      const skip = stats.hss.skipped ?? 0;
      const rateText = rate >= 1000 ? `${(rate / 1000).toFixed(1)}kHz` : `${rate}Hz`;
      this.render(
        rate > 0 ? ` │ ${rateText} ${stats.hss.lost} drop${skip > 0 ? ` ${skip} skip` : ""}` : "",
      );
    } catch {
      // Reconnecting; next tick retries.
    }
  }

  dispose(): void {
    clearInterval(this.timer);
    this.item.dispose();
  }
}
