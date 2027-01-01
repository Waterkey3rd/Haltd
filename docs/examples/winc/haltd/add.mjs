// Winc supplies the unsaved buffer on stdin. Only the resulting expression
// crosses the local RPC boundary. Never put the ticket or source in argv.
import { readFileSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { extractLeftChainAtOffset } from "../../../../sdk/editor/exprExtractCore.mts";

function offset(src, line, column) {
  if (![line, column].every((n) => Number.isSafeInteger(n) && n > 0)) return -1;
  let i = 0;
  for (let row = 1; row < line; row++) {
    i = src.indexOf("\n", i) + 1;
    if (!i) return -1;
  }
  // Winc counts Unicode scalars, JS indexes UTF-16 code units.
  for (let col = 1; col < column; col++) {
    if (i >= src.length || src[i] === "\n" || src[i] === "\r") return -1;
    i += src.codePointAt(i) > 0xffff ? 2 : 1;
  }
  return i;
}

async function run(view, ...position) {
  const src = readFileSync(0, "utf8");
  const [line, col, endLine, endCol] = position.map(Number);
  const a = offset(src, line, col);
  const b = offset(src, endLine, endCol);
  if (a < 0 || b < a) throw Error("Invalid Winc selection");
  const expr = a === b ? extractLeftChainAtOffset(src, a)?.expr : src.slice(a, b).trim();
  if (!expr) throw Error("Place the cursor on a variable or select an expression");
  if (Buffer.byteLength(expr) > 4096) throw Error("Expression exceeds 4096 bytes");

  const port = Number(process.env.HALTD_PORT || 47210);
  async function rpc(method, params = {}) {
    const response = await fetch(`http://127.0.0.1:${port}/api/rpc`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: 1, method, params }),
      redirect: "error",
      signal: AbortSignal.timeout(2500),
    });
    const { result, error } = await response.json();
    if (error) throw Error(error.message);
    return result;
  }
  const { cacheRoot } = await rpc("paths.info");
  const file = join(cacheRoot, `workbench-${port}.json`);
  const { workspace, ticket } = JSON.parse(readFileSync(file, "utf8"));
  if (realpathSync(workspace) !== realpathSync("."))
    throw Error("The paired workbench belongs to another project");
  if (!/^[0-9a-f]{64}$/.test(ticket)) throw Error("Invalid workbench ticket");
  await rpc("workbench.add", { ticket, view, expr });
}

run(...process.argv.slice(2)).catch((err) => {
  console.error(
    err.code === "ENOENT" || err.cause?.code === "ECONNREFUSED"
      ? "Start Haltd debugging and open the paired WebUI first"
      : err.message,
  );
  process.exitCode = 1;
});
