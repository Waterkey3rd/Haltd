import { useEffect, useState } from "preact/hooks";
import type { Client } from "../../client";
import { t } from "../../i18n";
import { operator } from "../../operator";
import type { TimelineStore } from "../store";

type Peripheral = { name: string; description: string; base: string };
type Field = { name: string; bits: string; value: string | null; description: string };
type Register = {
  name: string;
  address: string;
  value: string;
  sideEffects: boolean;
  description: string;
  fields: Field[];
};

export function registerSvd(store: TimelineStore) {
  return store.registry.registerExtension({
    id: "haltd.svd",
    inspectorTabs: [
      {
        id: "svd",
        order: 16,
        tall: true,
        title: () => "SVD",
        render: () =>
          operator.value ? (
            <SvdTree key={operator.value.generation} client={store.client} />
          ) : (
            <div class="drawer-empty">{t("op.help")}</div>
          ),
      },
    ],
  });
}

function SvdTree({ client }: { client: Client }) {
  const [items, setItems] = useState<Peripheral[]>([]);
  const [filter, setFilter] = useState("");
  const [selected, select] = useState("");
  const [registers, setRegisters] = useState<Register[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(true);
  const credentials = operator.value;
  useEffect(() => {
    let active = true;
    setBusy(true);
    client
      .call<{ peripherals: Peripheral[] }>("svd.list", { ...credentials })
      .then(
        (reply) => {
          if (active) setItems(reply.peripherals);
        },
        (err) => {
          if (active) setError(String(err));
        },
      )
      .finally(() => {
        if (active) setBusy(false);
      });
    return () => {
      active = false;
    };
  }, [client, credentials]);
  async function read(peripheral: string, force?: string) {
    if (busy || (force && !window.confirm(t("op.warn", { name: `${peripheral}.${force}` }))))
      return;
    setBusy(true);
    setError("");
    if (selected !== peripheral) setRegisters([]);
    select(peripheral);
    try {
      const reply = await client.call<{ registers: Register[] }>("svd.read", {
        ...credentials,
        peripheral,
        force,
      });
      setRegisters(reply.registers);
    } catch (err) {
      setRegisters([]);
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div class="svd-browser">
      <aside class="ui-col">
        <input
          type="search"
          placeholder={t("op.filter")}
          aria-label={t("op.filter")}
          value={filter}
          onInput={(e) => setFilter(e.currentTarget.value)}
        />
        {items
          .filter((p) => p.name.toLowerCase().includes(filter.trim().toLowerCase()))
          .map((p) => (
            <button
              type="button"
              class="mini-btn ui-row"
              key={p.name}
              title={p.description}
              disabled={busy}
              aria-pressed={selected === p.name}
              onClick={() => void read(p.name)}
            >
              {p.name}
              <span class="spacer" />
              <span class="muted mono">{p.base}</span>
            </button>
          ))}
      </aside>
      <section aria-busy={busy}>
        {selected && (
          <div class="ui-row">
            <strong>{selected}</strong>
            <button
              class="mini-btn"
              type="button"
              disabled={busy}
              onClick={() => void read(selected)}
            >
              {t("op.refresh")}
            </button>
          </div>
        )}
        {error && <div role="alert">{error}</div>}
        {!busy && !error && !items.length && t("op.none")}
        {busy && "…"}
        {registers.map((r) => (
          <details key={r.address + r.name}>
            <summary title={r.description}>
              <span class="mono muted">{r.address}</span> <b>{r.name}</b>{" "}
              <span class="mono">{r.value}</span>
              {r.sideEffects && (
                <button
                  class="mini-btn"
                  type="button"
                  onClick={(e) => {
                    e.preventDefault();
                    void read(selected, r.name);
                  }}
                >
                  {t("op.force")}
                </button>
              )}
            </summary>
            <div class="muted">{r.description}</div>
            {r.fields.map((f) => (
              <div class="svd-field" key={f.name}>
                <span class="mono muted">{f.bits}</span>
                <b>{f.name}</b>
                <span class="mono">{f.value ?? "—"}</span>
                <span class="muted">{f.description}</span>
              </div>
            ))}
          </details>
        ))}
      </section>
    </div>
  );
}
