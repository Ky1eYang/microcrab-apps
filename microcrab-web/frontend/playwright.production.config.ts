import { defineConfig } from "@playwright/test";
import base from "./playwright.config";

const port = Number(process.env.MICROCRAB_PREVIEW_PORT ?? "18081");
if (!Number.isInteger(port) || port < 1024 || port > 65535)
  throw new Error(
    "MICROCRAB_PREVIEW_PORT must be an integer from 1024 to 65535",
  );

/** Exercises emitted Worker/compiler asset URLs rather than Vite's source graph.
 * Build client Components and the frontend before invoking this separate gate. */
export default defineConfig({
  ...base,
  testIgnore: [],
  testMatch: [
    "client-plugin-production.spec.ts",
    "client-plugin-editor.spec.ts",
    "settings-ergonomics.spec.ts",
    "settings-redesign.spec.ts",
    "projects.spec.ts",
    "composer-ime.spec.ts",
    "v0116-settings-policy-browser.spec.ts",
    "client-plugin-production-html.spec.ts",
    "client-plugin-packaged-theme.spec.ts",
    "client-plugin-packaged-mcp.spec.ts",
    "client-plugin-workspace.spec.ts",
    "client-plugin-restoration-ui.spec.ts",
    "client-plugin-manager-navigation.spec.ts",
    "prompt-settings.spec.ts",
    "state-omitted-browser.spec.ts",
    "client-plugin-layout.spec.ts",
    "variables-injector.spec.ts",
    "rich-visuals-production.spec.ts",
    "question-markdown-svg.spec.ts",
    "question-markdown-images.spec.ts",
  ],
  // This case deliberately instruments AppStore via Vite's source graph.
  grepInvert:
    /prompt edits preserve authored CRLF bytes and Session admission omits inherited prompt fields/,
  use: { ...base.use, baseURL: `http://127.0.0.1:${port}` },
  webServer: {
    command: `npm run preview -- --port ${port}`,
    url: `http://127.0.0.1:${port}`,
    reuseExistingServer: false,
  },
});
