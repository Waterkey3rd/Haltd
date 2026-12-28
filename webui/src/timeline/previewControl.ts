import type { Client } from "../client";
import { t } from "../i18n";
import type { PreviewStatus } from "../protocol";

export type ControlIntent = "halt" | "go" | "reset";
export interface PendingControl {
  approvalId: number;
  sessionId: string;
  generation: number;
}

export function phaseWarning({ phaseDetail }: PreviewStatus): string | undefined {
  if (phaseDetail.kind === "recovery_required") {
    return t("tl.preview.recovery", { reason: phaseDetail.reason ?? "" });
  }
  return phaseDetail.flashBlocked ? t("tl.preview.flashBlocked") : undefined;
}

export async function requestControl(
  client: Pick<Client, "channel" | "call">,
  intent: ControlIntent,
): Promise<PendingControl | undefined> {
  if (client.channel === "stable") {
    await client.call(`target.${intent}`);
    return;
  }
  if (client.channel !== "preview") throw new Error(t("tl.status.reconnecting"));
  const status = await client.call<PreviewStatus>("preview.status");
  const warning = phaseWarning(status);
  if (warning) throw new Error(warning);
  const { sessionId, generation } = status;
  // The WebUI may request, never approve. DAP uses haltd/previewDecideApproval.
  const { outcome } = await client.call<{
    outcome: { kind: string; approvalId?: number; detail?: string; reason?: string };
  }>("preview.control.request", {
    _clientId: "timeline",
    _clientRole: "webui",
    sessionId,
    generation,
    intent,
    halt: false,
  });
  if (outcome.kind !== "pending_approval" || outcome.approvalId === undefined) {
    throw new Error(outcome.reason ?? outcome.detail ?? outcome.kind);
  }
  return { sessionId, generation, approvalId: outcome.approvalId };
}

export function controlResult(status: PreviewStatus, pending: PendingControl) {
  if (status.sessionId !== pending.sessionId || status.generation !== pending.generation) {
    return "closed";
  }
  if (status.syncNotifications.some((n) => n.approvalId === pending.approvalId)) return "executed";
  return status.pendingApprovals.some((a) => a.approvalId === pending.approvalId)
    ? "pending"
    : "closed";
}
