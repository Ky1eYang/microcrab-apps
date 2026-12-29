import { createHash } from "node:crypto";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";
import react from "@vitejs/plugin-react";
import { defineConfig, loadEnv, type Plugin } from "vite";
import { version } from "./package.json";

const PRECOMPRESS_EXTENSIONS = new Set([
  ".html",
  ".js",
  ".mjs",
  ".css",
  ".svg",
  ".json",
  ".wasm",
]);

/** Emit .br and .gz sidecars after generateBundle identity hashing and disk writes. */
function precompressAssets(): Plugin {
  let outDir = "";
  return {
    name: "microcrab-precompress-assets",
    apply: "build",
    configResolved(config) {
      outDir = path.resolve(config.root, config.build.outDir);
    },
    closeBundle() {
      if (!outDir) return;
      const walk = (dir: string) => {
        for (const entry of readdirSync(dir, { withFileTypes: true })) {
          const full = path.join(dir, entry.name);
          if (entry.isDirectory()) {
            if (entry.name === ".vite" && dir === outDir) continue;
            walk(full);
            continue;
          }
          if (entry.name.endsWith(".br") || entry.name.endsWith(".gz")) continue;
          if (!PRECOMPRESS_EXTENSIONS.has(path.extname(entry.name).toLowerCase())) continue;
          const raw = readFileSync(full);
          if (raw.length < 512) continue;
          const br = brotliCompressSync(raw, {
            params: { [constants.BROTLI_PARAM_QUALITY]: 11 },
          });
          if (br.length < raw.length) {
            writeFileSync(`${full}.br`, br);
          }
          const gz = gzipSync(raw, { level: 9 });
          if (gz.length < raw.length) {
            writeFileSync(`${full}.gz`, gz);
          }
        }
      };
      walk(outDir);
    },
  };
}

/** Bind the fingerprint to the HTML that loaded this UI, not a mutable sidecar. */
function frontendBuildIdentity(): Plugin {
  return {
    name: "microcrab-frontend-build-identity",
    apply: "build",
    generateBundle: {
      order: "post",
      handler(_, bundle) {
        const index = bundle["index.html"];
        if (
          index?.type !== "asset" ||
          typeof index.source !== "string" ||
          !index.source.includes("</head>")
        )
          this.error("Cannot attach frontend build identity: missing HTML head");
        const digest = createHash("sha256");
        for (const name of Object.keys(bundle).sort()) {
          const entry = bundle[name];
          const bytes = Buffer.from(entry.type === "chunk" ? entry.code : entry.source);
          // Frame both name and payload length so boundaries are unambiguous.
          digest.update(JSON.stringify([name, bytes.length]) + "\n").update(bytes);
        }
        index.source = index.source.replace(
          "</head>",
          `  <meta name="microcrab-frontend-sha256" content="${digest.digest("hex")}" />\n  </head>`,
        );
      },
    },
  };
}

const browserWasmTools = () => ({
  name: "browser-wasm-tools-memory-only",
  enforce: "pre" as const,
  transform(_source: string, id: string) {
    if (
      id
        .replaceAll("\\", "/")
        .split("?")[0]
        ?.endsWith("/@bytecodealliance/jco-transpile/dist/preopens.js")
    )
      return {
        code: 'export function ensureWitFilesystemPreopen() { throw new Error("Browser component packaging only accepts in-memory bytes; filesystem WIT paths are unavailable"); }',
        map: null,
      };
  },
});

const demoStripClientPlugins = (): Plugin => {
  const clientPluginsStub = fileURLToPath(
    new URL("./src/demo-stubs/client-plugins.ts", import.meta.url),
  );
  const noopPluginsStub = fileURLToPath(
    new URL("./src/demo-stubs/noop-plugins.tsx", import.meta.url),
  );
  const strippedUiSuffixes = [
    "/src/plugins/PluginsPage.tsx",
    "/src/plugins/ExpandedPluginPage.tsx",
    "/src/plugins/PluginSidebar.tsx",
    "/src/plugins/PluginWorkspaceDialog.tsx",
    "/src/features/dashboard/views/PluginsView.tsx",
  ];
  return {
    name: "microcrab-demo-strip-client-plugins",
    enforce: "pre",
    async resolveId(source, importer, options) {
      if (!importer || source.startsWith("\0")) return null;
      const resolved = await this.resolve(source, importer, {
        ...options,
        skipSelf: true,
      });
      if (!resolved) return null;
      const normalized = resolved.id.replaceAll("\\", "/");
      if (normalized.endsWith("/src/state/client-plugins.ts")) {
        return clientPluginsStub;
      }
      if (strippedUiSuffixes.some((suffix) => normalized.endsWith(suffix))) {
        return noopPluginsStub;
      }
      return null;
    },
  };
};

export default defineConfig(({ mode }) => {
  const isDemo = mode === "demo";
  const env = loadEnv(mode, fileURLToPath(new URL(".", import.meta.url)), "");
  const target = env.MICROCRAB_API_TARGET || "http://127.0.0.1:4096";
  const proxy = { "/api": { target, ws: true, changeOrigin: false } };
  return {
    plugins: [
      ...(isDemo ? [demoStripClientPlugins()] : []),
      react(),
      browserWasmTools(),
      frontendBuildIdentity(),
      precompressAssets(),
    ],
    define: {
      __MICROCRAB_FRONTEND_VERSION__: JSON.stringify(version),
      __MICROCRAB_DISABLE_PLUGINS__: JSON.stringify(isDemo),
    },
    base: "./",
    // jco's compiler loads sibling .wasm files through import.meta.url. Flattening
    // this module into the dependency cache changes that URL into an HTML fallback.
    optimizeDeps: {
      exclude: [
        "@bytecodealliance/jco",
        "@bytecodealliance/jco/component",
        "@bytecodealliance/jco-transpile",
        "@bytecodealliance/jco-transpile/component",
        "@bytecodealliance/jco-transpile/wasm-tools",
      ],
    },
    worker: { format: "es", plugins: () => [browserWasmTools()] },
    build: {
      manifest: true,
      rollupOptions: {
        output: {
          manualChunks(id) {
            const normalized = id.replaceAll("\\", "/");
            if (!normalized.includes("/node_modules/")) return undefined;
            if (/\/node_modules\/(react|react-dom|scheduler)\//.test(normalized)) {
              return "react";
            }
            if (
              /\/node_modules\/(react-markdown|remark-gfm|remark-math|remark-parse|unified|micromark|mdast|hast|unist|vfile|property-information|space-separated-tokens|comma-separated-tokens|decode-named-character-reference|character-entities)/.test(
                normalized,
              )
            ) {
              return "markdown";
            }
            if (/\/node_modules\/(@codemirror|@lezer)\//.test(normalized)) {
              return "codemirror";
            }
            return undefined;
          },
        },
      },
    },
    server: {
      strictPort: true,
      watch: { ignored: ["**/*.tmpdir/**"] },
      proxy,
    },
    preview: { strictPort: true, proxy },
  };
});
