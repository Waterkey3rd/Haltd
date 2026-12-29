import { t } from "../i18n";
import type { LogLine } from "./lineRing";

export type LogLevel = "error" | "warn" | "info" | "debug" | "other";
export type LevelFilter = "all" | "error" | "warn" | "info" | "debug";

// biome-ignore lint/suspicious/noControlCharactersInRegex: strip ANSI escape codes
const ANSI_RE = /\x1b\[[0-9;?]*[ -/]*[@-~]/g;

export function stripAnsi(text: string): string {
  return text.replace(ANSI_RE, "");
}

export function detectLogLevel(plain: string): LogLevel {
  const s = plain.trimStart();
  if (
    /^\[?\s*(?:ERR|ERROR|FATAL|CRIT)\b/i.test(s) ||
    /^(?:\[[^\]]+\]\s*)?E(?:\s|\||\s*\(\d+\)|\s+\S+:\d+)/.test(s)
  ) {
    return "error";
  }
  if (
    /^\[?\s*(?:WRN|WARN|WARNING)\b/i.test(s) ||
    /^(?:\[[^\]]+\]\s*)?W(?:\s|\||\s*\(\d+\)|\s+\S+:\d+)/.test(s)
  ) {
    return "warn";
  }
  if (
    /^\[?\s*(?:INF|INFO)\b/i.test(s) ||
    /^(?:\[[^\]]+\]\s*)?I(?:\s|\||\s*\(\d+\)|\s+\S+:\d+)/.test(s)
  ) {
    return "info";
  }
  if (
    /^\[?\s*(?:DBG|DEBUG|TRACE|VERBOSE)\b/i.test(s) ||
    /^(?:\[[^\]]+\]\s*)?[DV](?:\s|\||\s*\(\d+\)|\s+\S+:\d+)/.test(s)
  ) {
    return "debug";
  }
  return "other";
}

export interface FilterSpec {
  level: LevelFilter;
  query: string;
  regex: boolean;
}

export interface FilterResult {
  visible: LogLine[];
  regexError: string | null;
}

export function filterLogLines(lines: LogLine[], spec: FilterSpec): FilterResult {
  let re: RegExp | null = null;
  const trimmed = spec.query.trim();
  if (trimmed && spec.regex) {
    try {
      re = new RegExp(trimmed, "i");
    } catch (err) {
      return {
        visible: [],
        regexError: err instanceof Error ? err.message : String(err),
      };
    }
  }
  const needle = trimmed.toLowerCase();
  const visible = lines.filter((line) => {
    if (spec.level !== "all" && line.level !== spec.level) return false;
    if (!trimmed) return true;
    if (re) return re.test(line.plain);
    return line.plain.toLowerCase().includes(needle);
  });
  return { visible, regexError: null };
}

export function explainRttError(
  error: string | null | undefined,
  state: string,
  targetConnected = false,
): string {
  if (!error) {
    if (state === "stopped" || state === "idle") {
      return targetConnected ? t("rtt.errNoCb") : t("rtt.errDisconnected");
    }
    return `RTT ${state}`;
  }
  const lower = error.toLowerCase();
  if (
    lower.includes("control block") ||
    lower.includes("_segger_rtt") ||
    lower.includes("not found")
  ) {
    return t("rtt.errNoCb");
  }
  if (lower.includes("unsupported") || lower.includes("native rtt")) {
    return t("rtt.errUnsupported");
  }
  return `RTT: ${error}`;
}
