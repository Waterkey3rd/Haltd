import path from "node:path";
import * as esbuild from "esbuild";

const extRoot = path.resolve(import.meta.dirname, "..");
const nodePaths = [path.join(extRoot, "node_modules")];

const builds = [
  {
    label: "extension",
    options: {
      entryPoints: [path.join(extRoot, "src/extension.ts")],
      bundle: true,
      platform: "node",
      format: "cjs",
      external: ["vscode", "bufferutil", "utf-8-validate"],
      outfile: path.join(extRoot, "dist/extension.js"),
      sourcemap: true,
      metafile: true,
    },
  },
  {
    label: "liveWatchApp",
    options: {
      entryPoints: [path.join(extRoot, "../webui/src/views/liveWatch/main.tsx")],
      bundle: true,
      platform: "browser",
      format: "iife",
      jsx: "automatic",
      jsxImportSource: "preact",
      nodePaths,
      outfile: path.join(extRoot, "dist/liveWatchApp.js"),
      sourcemap: true,
      metafile: true,
    },
  },
  {
    label: "infoApp",
    options: {
      entryPoints: [path.join(extRoot, "../webui/src/views/info/main.tsx")],
      bundle: true,
      platform: "browser",
      format: "iife",
      jsx: "automatic",
      jsxImportSource: "preact",
      nodePaths,
      outfile: path.join(extRoot, "dist/infoApp.js"),
      sourcemap: true,
      metafile: true,
    },
  },
];

for (const item of builds) {
  const result = esbuild.buildSync(item.options);
  for (const [outFile, info] of Object.entries(result.metafile.outputs)) {
    const kb = (info.bytes / 1024).toFixed(1);
    console.log(`  ${outFile}  ${kb}kb`);
  }
}
