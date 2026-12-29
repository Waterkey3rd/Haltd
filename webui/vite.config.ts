import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { build as esbuild } from "esbuild";
import type { Plugin } from "vite";
import { defineConfig } from "vitest/config";

async function buildBuiltinFftHtml(rootDir: string): Promise<string> {
  const entry = resolve(rootDir, "src/plugins/fft/main.ts");
  const cssPath = resolve(rootDir, "src/plugins/fft/fft.css");
  const bundled = await esbuild({
    entryPoints: [entry],
    bundle: true,
    write: false,
    format: "iife",
    target: "es2022",
    minify: true,
  });
  const js = bundled.outputFiles[0]?.text ?? "";
  const css = readFileSync(cssPath, "utf8");
  return `<!doctype html>
<html lang="en" data-theme="dark">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>FFT Spectrum</title>
<style>${css}</style>
</head>
<body>
<div class="fft-root">
  <div class="fft-toolbar">
    <select id="fft-series" class="fft-select" title="Signal for FFT"></select>
    <select id="fft-range" class="fft-select" title="Analysis time window">
      <option value="visible">Visible</option>
      <option value="cursors">Cursor A..B</option>
    </select>
    <select id="fft-n" class="fft-select" title="FFT points">
      <option value="0">N: Auto</option>
      <option value="1024">N: 1024</option>
      <option value="2048">N: 2048</option>
      <option value="4096">N: 4096</option>
      <option value="8192">N: 8192</option>
      <option value="16384">N: 16384</option>
    </select>
    <select id="fft-window" class="fft-select" title="Window function">
      <option value="hann">Hann</option>
      <option value="flattop">Flat-top</option>
      <option value="blackman_harris">Blackman-H</option>
      <option value="rect">Rect</option>
    </select>
    <select id="fft-scale" class="fft-select" title="Amplitude scale">
      <option value="db">dB</option>
      <option value="linear">Linear</option>
    </select>
    <select id="fft-freq-axis" class="fft-select" title="Frequency axis">
      <option value="linear">Freq: Lin</option>
      <option value="log">Freq: Log</option>
    </select>
    <button type="button" id="fft-peak-hold" class="mini-btn" aria-pressed="false">Peak Hold</button>
    <button type="button" id="fft-peak-clear" class="mini-btn">Reset</button>
    <button type="button" id="fft-refresh" class="mini-btn">Refresh</button>
    <span class="spacer"></span>
    <span class="chip"><span class="chip-label">f0</span><span id="fft-f0-val">—</span></span>
    <span class="chip"><span class="chip-label">THD</span><span id="fft-thd-val">—</span></span>
    <span class="chip"><span class="chip-label">fs</span><span id="fft-fs-val">—</span></span>
    <span class="chip"><span class="chip-label">Δf</span><span id="fft-df-val">—</span></span>
    <span class="chip"><span class="chip-label">Avg</span><span id="fft-avg-val">—</span></span>
    <span id="fft-status" class="fft-status" hidden></span>
  </div>
  <div id="fft-plot-wrap" class="fft-plot-wrap"></div>
</div>
<script>${js}</script>
</body>
</html>`;
}

function builtinPluginsBundler(): Plugin {
  const rootDir = __dirname;
  return {
    name: "haltd-builtin-plugins",
    async writeBundle(options) {
      const outDir = options.dir ? resolve(options.dir) : resolve(rootDir, "dist");
      const targetDir = resolve(outDir, "builtin-plugins/fft");
      mkdirSync(targetDir, { recursive: true });
      const html = await buildBuiltinFftHtml(rootDir);
      writeFileSync(resolve(targetDir, "index.html"), html, "utf8");
    },
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        if (
          req.url === "/plugins/haltd.builtin.fft/ui" ||
          req.url === "/plugins/haltd.builtin.fft/ui/" ||
          req.url === "/plugins/haltd.builtin.fft/ui/index.html"
        ) {
          const html = await buildBuiltinFftHtml(rootDir);
          res.setHeader("Content-Type", "text/html; charset=utf-8");
          res.end(html);
          return;
        }
        next();
      });
    },
  };
}

export default defineConfig({
  base: "/",
  plugins: [builtinPluginsBundler()],
  esbuild: {
    jsx: "automatic",
    jsxImportSource: "preact",
  },
  build: {
    outDir: "dist",
    assetsDir: "assets",
    emptyOutDir: true,
    chunkSizeWarningLimit: 800,
    rollupOptions: {
      input: { index: "index.html", rtt: "rtt.html", watch: "watch.html", info: "info.html" },
    },
  },
  test: {
    coverage: {
      provider: "v8",
      reporter: ["text", "json-summary", "lcov"],
      reportsDirectory: "coverage",
      include: ["src/**/*.{ts,tsx}"],
      exclude: ["src/**/*.test.{ts,tsx}"],
    },
  },
});
