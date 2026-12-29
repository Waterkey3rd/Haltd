import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import { KitIcon, StandaloneNav } from "../../kit/ui";
import type {
  InfoHostMessage,
  InfoSnapshot,
  InfoToast,
  InfoWebviewMessage,
} from "../../shared/infoProtocol";
import { resolveLocale, tInfo } from "./i18n";
import { MemoryMapView } from "./MemoryMapView";
import { INFO_ICONS, OverviewView, SessionDetails } from "./OverviewView";
import { PackMatrixDisclosure } from "./PackMatrixDisclosure";
import type { InfoTransport } from "./transport";

export function InfoApp(props: { transport: InfoTransport }) {
  const { transport } = props;
  const [snap, setSnap] = useState<InfoSnapshot | null>(null);
  const [activeView, setActiveView] = useState<"overview" | "memmap">("overview");
  const [regionFilter, setRegionFilter] = useState<string | null>(null);
  const [toast, setToast] = useState<InfoToast | null>(null);
  const [pulseOpen, setPulseOpen] = useState(false);
  const [pulsePos, setPulsePos] = useState<{ left: number; top: number }>({ left: 8, top: 36 });

  const pulseBtnRef = useRef<HTMLButtonElement>(null);
  const pulsePopRef = useRef<HTMLDivElement>(null);
  const toastTimerRef = useRef<number | undefined>(undefined);

  const post = useCallback((msg: InfoWebviewMessage) => transport.post(msg), [transport]);

  useEffect(() => {
    const off = transport.onMessage((msg: InfoHostMessage) => {
      if (msg.type === "snapshot") {
        setSnap(msg.data);
      } else if (msg.type === "session") {
        setSnap((prev) => (prev ? { ...prev, session: msg.data } : prev));
      } else if (msg.type === "toast") {
        setToast(msg.data);
        if (toastTimerRef.current !== undefined) window.clearTimeout(toastTimerRef.current);
        toastTimerRef.current = window.setTimeout(() => setToast(null), 3500);
      } else if (msg.type === "view") {
        setActiveView(msg.view);
      }
    });
    post({ type: "ready" });
    return off;
  }, [transport, post]);

  useEffect(() => {
    if (!pulseOpen) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!pulsePopRef.current?.contains(target) && !pulseBtnRef.current?.contains(target)) {
        setPulseOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [pulseOpen]);

  const locale = resolveLocale(snap?.locale);
  const s = snap?.session;
  const pulseLabel = s?.connected
    ? [s.probeKind || "Probe", s.device, s.speedKhz ? `${s.speedKhz / 1000} MHz` : null]
        .filter(Boolean)
        .join(" ")
    : s?.daemonOnline
      ? tInfo(locale, "sessionDaemonIdle")
      : tInfo(locale, "sessionOffline");

  return (
    <>
      {transport.isStandalone && !transport.hideNav ? <StandaloneNav active="info" /> : null}

      <header class="hi-header">
        <nav class="hi-nav">
          {(["overview", "memmap"] as const).map((view) => (
            <button
              key={view}
              type="button"
              class={`hi-nav-tab${activeView === view ? " is-active" : ""}`}
              onClick={() => setActiveView(view)}
            >
              {tInfo(locale, view === "overview" ? "tabOverview" : "tabMemoryMap")}
            </button>
          ))}
        </nav>

        <button
          ref={pulseBtnRef}
          type="button"
          class={`hi-pulse-btn${s?.connected ? " is-live" : s?.daemonOnline ? " is-idle" : ""}`}
          onClick={() => {
            if (!pulseOpen && pulseBtnRef.current) {
              const r = pulseBtnRef.current.getBoundingClientRect();
              setPulsePos({
                left: Math.max(8, Math.min(r.left, window.innerWidth - 304)),
                top: r.bottom + 4,
              });
            }
            setPulseOpen((v) => !v);
          }}
        >
          <span class="hi-dot">●</span>
          <span class="hi-mono">{pulseLabel}</span>
        </button>

        {toast ? (
          <div class={`hi-toast${toast.tone === "error" ? " is-error" : ""}`}>
            <span>{toast.message}</span>
            {toast.canUndo ? (
              <button
                type="button"
                class="hi-link-btn"
                onClick={() => {
                  setToast(null);
                  post({ type: "undoLastWrite" });
                }}
              >
                {tInfo(locale, "undo")}
              </button>
            ) : null}
          </div>
        ) : null}

        <div class="hi-header-actions">
          <button
            type="button"
            class="hi-icon-btn"
            title={tInfo(locale, "refreshAll")}
            onClick={() => post({ type: "refreshAll" })}
          >
            <KitIcon path={INFO_ICONS.refresh} size={14} />
          </button>
          {!transport.isStandalone ? (
            <>
              <button
                type="button"
                class="hi-icon-btn"
                title={tInfo(locale, "configureWizard")}
                onClick={() => post({ type: "openConfigureWizard" })}
              >
                <KitIcon path={INFO_ICONS.sliders} size={14} />
              </button>
              <button
                type="button"
                class="hi-icon-btn"
                title={tInfo(locale, "openProjectYaml")}
                onClick={() => post({ type: "openYaml", which: "project" })}
              >
                <KitIcon path={INFO_ICONS.fileCode} size={14} />
              </button>
            </>
          ) : null}
        </div>
      </header>

      <main class="hi-main">
        {!snap?.workspaceRoot ? (
          <div class="hi-view-pane">
            <div class="hi-empty-state">{tInfo(locale, "noWorkspace")}</div>
            {snap?.previewPackMatrix ? (
              <PackMatrixDisclosure
                matrix={snap.previewPackMatrix}
                validation={snap.previewPackValidation}
                locale={locale}
                post={post}
                defaultOpen
              />
            ) : null}
          </div>
        ) : activeView === "memmap" ? (
          <MemoryMapView
            snap={snap}
            locale={locale}
            regionFilter={regionFilter}
            onRegionFilter={setRegionFilter}
            onJumpToSource={(file, line) => post({ type: "jumpToSource", file, line })}
            onAddToLiveWatch={(expr) => post({ type: "addToLiveWatch", expr })}
          />
        ) : (
          <OverviewView
            snap={snap}
            locale={locale}
            post={post}
            onSelectRegion={(name) => {
              setRegionFilter(name);
              setActiveView("memmap");
            }}
          />
        )}
      </main>

      {pulseOpen && snap ? (
        <div
          ref={pulsePopRef}
          class="hi-session-popover"
          style={{ left: `${pulsePos.left}px`, top: `${pulsePos.top}px` }}
        >
          <SessionDetails session={snap.session} locale={locale} post={post} />
        </div>
      ) : null}
    </>
  );
}
