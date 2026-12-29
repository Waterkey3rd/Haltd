import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import type { Plugin } from "vite";
import { defineConfig } from "vitest/config";

const BUILTIN_FFT_STUB_HTML = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>FFT Spectrum</title>
</head>
<body style="margin:0;padding:12px;font:12px system-ui,sans-serif;background:#181a1f;color:#dcdfe4">
Built-in FFT Spectrum Analyzer runs natively inside the Haltd Timeline Inspector Dock.
</body>
</html>`;

const SPA_ROUTE_ENTRIES: ReadonlyArray<{ file: string; surface: string }> = [
  { file: "rtt.html", surface: "console" },
  { file: "watch.html", surface: "watch" },
  { file: "info.html", surface: "info" },
];

function builtinPluginsBundler(): Plugin {
  const rootDir = __dirname;
  return {
    name: "haltd-builtin-plugins",
    writeBundle(options) {
      const outDir = options.dir ? resolve(options.dir) : resolve(rootDir, "dist");
      const targetDir = resolve(outDir, "builtin-plugins/fft");
      mkdirSync(targetDir, { recursive: true });
      writeFileSync(resolve(targetDir, "index.html"), BUILTIN_FFT_STUB_HTML, "utf8");

      // Emit thin SPA HTML mirrors for /rtt, /watch, /info so direct HTTP routes
      // and CI asset checks reuse the single unified SPA bundle with 0 Rust edits.
      const indexHtml = readFileSync(resolve(outDir, "index.html"), "utf8");
      for (const entry of SPA_ROUTE_ENTRIES) {
        const html = indexHtml.replace(
          '<body class="timeline-body">',
          `<body class="timeline-body" data-initial-surface="${entry.surface}">`,
        );
        writeFileSync(resolve(outDir, entry.file), html, "utf8");
      }
    },
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        if (
          req.url === "/plugins/haltd.builtin.fft/ui" ||
          req.url === "/plugins/haltd.builtin.fft/ui/" ||
          req.url === "/plugins/haltd.builtin.fft/ui/index.html"
        ) {
          res.setHeader("Content-Type", "text/html; charset=utf-8");
          res.end(BUILTIN_FFT_STUB_HTML);
          return;
        }
        const pathOnly = req.url?.split("?")[0];
        if (
          pathOnly === "/timeline" ||
          pathOnly === "/rtt" ||
          pathOnly === "/watch" ||
          pathOnly === "/info"
        ) {
          req.url = "/index.html";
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
      input: { index: "index.html" },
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
