import * as vscode from "vscode";
import type { DataClient } from "./dataClient";

const RTT_TERMINAL_CHANNEL = 0;

/** RTT channel 0 as an interactive terminal. */
export class RttTerminal {
  private terminal: vscode.Terminal | undefined;
  private readonly output = new vscode.EventEmitter<string>();
  private open = false;

  constructor(
    private readonly client: DataClient,
    private readonly onError: (error: unknown, context: string) => void,
  ) {
    client.on("rtt", (channel: number, data: Buffer) => {
      if (channel === RTT_TERMINAL_CHANNEL && this.open) {
        this.output.fire(data.toString("utf8").replace(/\r?\n/g, "\r\n"));
      }
    });
    client.on("open", () => {
      if (this.open) {
        this.subscribe();
      }
    });
  }

  private subscribe(): void {
    this.client
      .call("rtt.subscribe", { ch: RTT_TERMINAL_CHANNEL })
      .catch((e) => this.onError(e, "RTT Subscribe"));
  }

  show(): void {
    if (this.terminal && this.terminal.exitStatus === undefined) {
      this.terminal.show();
      return;
    }
    const pty: vscode.Pseudoterminal = {
      onDidWrite: this.output.event,
      open: () => {
        this.open = true;
        if (this.client.connected) {
          this.subscribe();
        }
      },
      close: () => {
        this.open = false;
        if (this.client.connected) {
          this.client.call("rtt.unsubscribe", { ch: RTT_TERMINAL_CHANNEL }).catch(() => undefined);
        }
      },
      handleInput: (data) => {
        const text = data.replace(/\r/g, "\n");
        this.client
          .call("rtt.write", { ch: RTT_TERMINAL_CHANNEL, data: text })
          .catch((e) => this.onError(e, "RTT Write"));
      },
    };
    this.terminal = vscode.window.createTerminal({ name: "RTT", pty });
    this.terminal.show();
  }
}
