import { getLocale } from "../../i18n";
import type { WatchFeedback } from "../../previewWatch";

const labels: Record<string, [string, string]> = {
  pending: ["Awaiting DAP approval", "待主控批准"],
  granted: ["Granted · submit again to write", "已授权 · 请再次提交写入"],
  closed: ["Denied or expired · not written", "已拒绝或过期 · 未写入"],
  param_confirmed: ["Written", "已写入"],
  out_of_range: ["Rejected: out of range", "越界拒绝"],
  rate_limited: ["Rejected: rate limit", "频率超限"],
  expired: ["Grant expired", "授权过期"],
  conflict: ["Version conflict", "版本冲突"],
  busy: ["Busy · not queued", "忙碌 · 未排队"],
  recovery_required: ["Reconnect to recover", "请新建连接恢复"],
  forbidden_region: ["Not ordinary RAM", "非普通 RAM"],
  stale_generation: ["Binding expired", "旧固件授权失效"],
};
export function watchFeedback(row: WatchFeedback, locale = getLocale()) {
  const zh = locale === "zh-CN";
  const result = row.tuning ? (labels[row.tuning]?.[zh ? 1 : 0] ?? row.tuning) : "";
  return [
    row.stale && row.origin ? (zh ? "旧值" : "Stale") : "",
    result,
    row.tuning === "param_confirmed" ? row.confirmed : undefined,
    row.origin,
    row.origin && row.ageNs !== undefined && row.ageNs !== null
      ? `${Math.ceil(row.ageNs / 1e6)} ms`
      : "",
  ]
    .filter((v) => v !== "" && v !== undefined && v !== null)
    .join(" · ");
}
