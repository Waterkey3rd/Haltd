import { type ComponentChildren, render, type VNode } from "preact";
import { useState } from "preact/hooks";
import type { Client } from "../../client";
import { getLocale } from "../../i18n";
import type { RunEntry } from "../../protocol";
import "./analysis.css";

export const l = (en: string, zh: string): string => (getLocale() === "zh-CN" ? zh : en);
export const errMsg = (err: unknown): string => (err instanceof Error ? err.message : String(err));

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

export function ModalShell({
  title,
  tag,
  onClose,
  children,
}: {
  title: string;
  tag: string;
  onClose: () => void;
  children: ComponentChildren;
}) {
  return (
    <>
      <header>
        <h2>{title}</h2>
        <span>{tag}</span>
        <button type="button" onClick={onClose}>
          {l("Close", "关闭")}
        </button>
      </header>
      <div class="analysis-body">{children}</div>
    </>
  );
}

export function RunsDatalist({ id, runs }: { id: string; runs: readonly RunEntry[] }) {
  return (
    <datalist id={id}>
      {runs.map((r) => (
        <option key={r.dir} value={r.dir}>
          {r.runId}
        </option>
      ))}
    </datalist>
  );
}
