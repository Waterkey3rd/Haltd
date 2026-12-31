import { useState } from "preact/hooks";
import type { Client } from "../client";
import { t } from "../i18n";
import { operator } from "../operator";

export function RttSend({ client }: { client: Client }) {
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState("");
  const credentials = operator.value;
  if (!credentials) return null;
  return (
    <form
      class="ui-row"
      style="padding:4px 8px;flex-wrap:wrap"
      onSubmit={async (e) => {
        e.preventDefault();
        if (busy) return;
        const input = new FormData(e.currentTarget);
        const data = String(input.get("data")) + String(input.get("ending"));
        const bytes = new TextEncoder().encode(data);
        setBusy(true);
        setResult("");
        try {
          const { written } = await client.call<{ written: number }>("stream.send", {
            ...credentials,
            source: "rtt",
            channel: Number(input.get("ch")),
            bytes: Array.from(bytes),
          });
          setResult(t("op.sent", { count: written, total: bytes.length }));
        } catch (err) {
          setResult(String(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      <label>
        {t("op.channel")}{" "}
        <input
          name="ch"
          type="number"
          min="0"
          max="4294967295"
          required
          defaultValue="0"
          style="width:5em"
        />
      </label>
      <input
        class="mono"
        name="data"
        aria-label="RTT"
        placeholder="RTT"
        required
        style="flex:1;min-width:6em"
      />
      <select name="ending" aria-label="EOL">
        <option value={"\n"}>LF</option>
        <option value={"\r\n"}>CRLF</option>
        <option value="">—</option>
      </select>
      <button class="mini-btn" type="submit" disabled={busy}>
        {t("op.send")}
      </button>
      <output>{result}</output>
    </form>
  );
}
