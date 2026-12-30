import { type ComponentChildren, render, type VNode } from "preact";
import { useState } from "preact/hooks";
import type { Client } from "../../client";
import { getLocale } from "../../i18n";
import type { RunEntry } from "../../protocol";
import "./analysis.css";

export const l = (en: string, zh: string): string => (getLocale() === "zh-CN" ? zh : en);
export const errMsg = (err: unknown): string => (err instanceof Error ? err.message : String(err));

export function formRecord(form: HTMLFormElement): Record<string, string> {
  const out: Record<string, string> = {};
  new FormData(form).forEach((v, k) => {
    out[k] = String(v);
  });
  return out;
}

export function openDialog(
  className: string,
  renderContent: (dialog: HTMLDialogElement, close: () => void) => VNode,
): void {
  const dialog = Object.assign(document.createElement("dialog"), { className });
  dialog.onclose = () => {
    render(null, dialog);
    dialog.remove();
  };
  document.body.append(dialog);
  render(
    renderContent(dialog, () => dialog.close()),
    dialog,
  );
  dialog.showModal();
}

export function openModalDialog(
  client: Client,
  className: string,
  renderContent: (dialog: HTMLDialogElement, close: () => void) => VNode,
): void {
  if (client.channel === "v2") openDialog(className, renderContent);
}

export function useBusyAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const run = async (fn: () => Promise<void>) => {
    setError("");
    setBusy(true);
    try {
      await fn();
    } catch (err) {
      setError(errMsg(err));
    } finally {
      setBusy(false);
    }
  };
  return { busy, setBusy, error, setError, run };
}

export const ModalShell = (p: {
  title: string;
  tag: string;
  onClose: () => void;
  children: ComponentChildren;
}) => (
  <>
    <header>
      <h2>{p.title}</h2>
      <span>{p.tag}</span>
      <button type="button" onClick={p.onClose}>
        {l("Close", "关闭")}
      </button>
    </header>
    <div class="analysis-body">{p.children}</div>
  </>
);

export const RunsDatalist = (p: { id: string; runs: readonly RunEntry[] }) => (
  <datalist id={p.id}>
    {p.runs.map((r) => (
      <option key={r.dir} value={r.dir}>
        {r.runId}
      </option>
    ))}
  </datalist>
);
