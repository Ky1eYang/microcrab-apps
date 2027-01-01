import { defineConfig } from "@playwright/test";

/** Exercises real Server-served `--managed` journeys (L1/L2) without Vite.
 * Build the candidate `microcrab-server` binary and frontend dist first, or
 * override paths with `MICROCRAB_MANAGED_SERVER_BIN` /
 * `MICROCRAB_TEST_UNIVERSAL_COMPONENT` / `MICROCRAB_MANAGED_PUBLIC_DIR`. */
export default defineConfig({
  testDir: "./tests",
  testMatch: ["managed-self-hosting.spec.ts"],
  fullyParallel: false,
  workers: 1,
  timeout: 90_000,
  use: {
    viewport: { width: 1440, height: 1000 },
  },
});
