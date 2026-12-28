import * as vscode from "vscode";
import type { DataClient } from "./dataClient";
import {
  activeUpChannels,
  applyLocalEchoInput,
  type RttChannelInfo,
  terminalTitle,
} from "./rttTerminalCore";

interface ChannelSlot {
  channel: number;
  terminal: vscode.Terminal;
  output: vscode.EventEmitter<string>;
  open: boolean;
  lineBuffer: string;
  previewReadOnlyNotified: boolean;
}

/** Multi-channel interactive RTT terminals built on VS Code's native Pseudoterminal. */
export class RttTerminal {
  private readonly slots = new Map<number, ChannelSlot>();

  constructor(
    private readonly client: DataClient,
    private readonly onError: (error: unknown, context: string) => void,
  ) {
    client.on("rtt", (channel: number, data: Buffer) => {
      const slot = this.slots.get(channel);
      if (slot?.open) {
        slot.output.fire(data.toString("utf8").replace(/\r?\n/g, "\r\n"));
      }
    });
    client.on("open", () => {
      for (const slot of this.slots.values()) {
        if (slot.open) {
          this.subscribe(slot.channel);
        }
      }
    });
  }

  private subscribe(channel: number): void {
    this.client
      .call("rtt.subscribe", { ch: channel })
      .catch((e) => this.onError(e, "RTT Subscribe"));
  }

  private isLocalEchoEnabled(): boolean {
    return vscode.workspace.getConfiguration("haltd").get<boolean>("rtt.localEcho", false);
  }

  async show(channelOverride?: number): Promise<void> {
    if (typeof channelOverride === "number") {
      this.openChannel(channelOverride);
      return;
    }
    let upChannels: ReturnType<typeof activeUpChannels> = [];
    if (this.client.connected) {
      try {
        const res = await this.client.call<{ channels: RttChannelInfo[] }>("rtt.channels");
        upChannels = activeUpChannels(res.channels ?? []);
      } catch {
        // Fall through to default channel 0 when RTT is not active yet.
      }
    }
    if (upChannels.length === 1) {
      this.openChannel(upChannels[0].index, upChannels[0].name);
      return;
    }
    if (upChannels.length > 1) {
      const picked = await vscode.window.showQuickPick(
        upChannels.map((ch) => ({
          label: ch.name
            ? `#${ch.index} ${ch.name}`
            : vscode.l10n.t("Channel {0}", String(ch.index)),
          description: vscode.l10n.t("{0} · {1} B buffer", ch.decoder, String(ch.size)),
          channel: ch,
        })),
        {
          title: vscode.l10n.t("Select RTT Channel"),
          placeHolder: vscode.l10n.t("Choose an RTT up-channel to open in a terminal"),
        },
      );
      if (!picked) {
        return;
      }
      this.openChannel(picked.channel.index, picked.channel.name);
      return;
    }
    this.openChannel(0);
  }

  private openChannel(channel: number, name?: string): void {
    const existing = this.slots.get(channel);
    if (existing && existing.terminal.exitStatus === undefined) {
      existing.terminal.show();
      return;
    }
    const output = new vscode.EventEmitter<string>();
    const slot: ChannelSlot = {
      channel,
      terminal: undefined as unknown as vscode.Terminal,
      output,
      open: false,
      lineBuffer: "",
      previewReadOnlyNotified: false,
    };
    const pty: vscode.Pseudoterminal = {
      onDidWrite: output.event,
      open: () => {
        slot.open = true;
        if (this.client.connected) {
          this.subscribe(channel);
        }
      },
      close: () => {
        slot.open = false;
        this.slots.delete(channel);
        output.dispose();
        if (this.client.connected) {
          this.client.call("rtt.unsubscribe", { ch: channel }).catch(() => undefined);
        }
      },
      handleInput: (data) => {
        if (this.client.channel === "preview") {
          if (!slot.previewReadOnlyNotified) {
            slot.previewReadOnlyNotified = true;
            output.fire(
              `\r\n[${vscode.l10n.t(
                "Haltd preview: RTT terminal input is disabled on the data channel (read-only)",
              )}]\r\n`,
            );
          }
          return;
        }
        if (this.isLocalEchoEnabled()) {
          const step = applyLocalEchoInput(slot.lineBuffer, data);
          slot.lineBuffer = step.nextBuffer;
          if (step.echo) {
            output.fire(step.echo);
          }
          if (step.send !== undefined) {
            this.client
              .call("rtt.write", { ch: channel, data: step.send })
              .catch((e) => this.onError(e, "RTT Write"));
          }
          return;
        }
        const text = data.replace(/\r/g, "\n");
        this.client
          .call("rtt.write", { ch: channel, data: text })
          .catch((e) => this.onError(e, "RTT Write"));
      },
    };
    slot.terminal = vscode.window.createTerminal({ name: terminalTitle(channel, name), pty });
    this.slots.set(channel, slot);
    slot.terminal.show();
  }
}
