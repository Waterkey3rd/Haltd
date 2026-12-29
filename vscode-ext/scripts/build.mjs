import path from "node:path";
import * as esbuild from "esbuild";

const extRoot = path.resolve(import.meta.dirname, "..");

const result = esbuild.buildSync({
  entryPoints: [path.join(extRoot, "src/extension.ts")],
  bundle: true,
  platform: "node",
  format: "cjs",
  external: ["vscode", "bufferutil", "utf-8-validate"],
  outfile: path.join(extRoot, "dist/extension.js"),
  sourcemap: true,
  metafile: true,
});

for (const [outFile, info] of Object.entries(result.metafile.outputs)) {
  const kb = (info.bytes / 1024).toFixed(1);
  console.log(`  ${outFile}  ${kb}kb`);
}
