export interface RttChannelInfo {
  index: number;
  name: string;
  direction: string;
  size: number;
  decoder: string;
}

export interface RttChannelChoice {
  index: number;
  name: string;
  decoder: string;
  size: number;
}

export function activeUpChannels(channels: RttChannelInfo[]): RttChannelChoice[] {
  return channels
    .filter((ch) => ch.direction === "up" && ch.size > 0)
    .map((ch) => ({
      index: ch.index,
      name: ch.name.trim(),
      decoder: ch.decoder,
      size: ch.size,
    }));
}

export function terminalTitle(index: number, name?: string): string {
  const clean = name?.trim();
  if (index === 0 && !clean) {
    return "RTT";
  }
  return clean ? `RTT #${index} ${clean}` : `RTT #${index}`;
}

export interface LocalEchoStep {
  nextBuffer: string;
  echo: string;
  send: string | undefined;
}

/**
 * Pure line-buffered local echo state machine for interactive target shells.
 * Handles CR/LF submission, Backspace/DEL editing, and Ctrl+C cancellation.
 */
export function applyLocalEchoInput(buffer: string, input: string): LocalEchoStep {
  let next = buffer;
  let echo = "";
  const linesToSend: string[] = [];

  for (const ch of input) {
    if (ch === "\r" || ch === "\n") {
      echo += "\r\n";
      linesToSend.push(`${next}\n`);
      next = "";
    } else if (ch === "\x7f" || ch === "\b") {
      if (next.length > 0) {
        next = next.slice(0, -1);
        echo += "\b \b";
      }
    } else if (ch === "\x03") {
      echo += "^C\r\n";
      next = "";
      linesToSend.push("\x03");
    } else if (ch >= " " || ch === "\t") {
      next += ch;
      echo += ch;
    }
  }

  return {
    nextBuffer: next,
    echo,
    send: linesToSend.length > 0 ? linesToSend.join("") : undefined,
  };
}
