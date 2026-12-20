import * as vscode from "vscode";
import type { DataClient } from "./dataClient";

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
  private busyText: string | undefined;
  private readonly timer: NodeJS.Timeout;

  constructor(private readonly client: DataClient) {
    this.item.command = "haltd.showStats";
    this.timer = setInterval(() => void this.refresh(), STATUS_MS);
  }

  connected(session: vscode.DebugSession): void {
    this.session = session;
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
    this.session = undefined;
    this.item.hide();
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
    try {
      const stats = await this.client.call<Stats>("session.stats");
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
