import { expect, test, type Page } from "@playwright/test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import type { BundledPlugin } from "../src/plugins/registry";

// An isolated preview can select its own assembled plugin directory without
// publishing to the default location. Always compare the actual response to
// both the intended index and the exact immutable bytes on disk.
export async function packagedPlugin(page: Page, id: string) {
  const directory =
    test.info().config.metadata.packagedPluginDir ??
    resolve(import.meta.dirname, "../public/plugins");
  const response = await page.request.get("/plugins/current.json");
  expect(response.ok()).toBe(true);
  const index: { version: number; plugins: BundledPlugin[] } =
    await response.json();
  expect(index).toEqual(
    JSON.parse(readFileSync(resolve(directory, "current.json"), "utf8")),
  );
  const matches = index.plugins.filter((entry) => entry.id === id);
  expect(
    matches,
    "Expected exactly one packaged Component for " + id,
  ).toHaveLength(1);
  const plugin = matches[0];
  expect(plugin.sha256).toMatch(/^[a-f0-9]{64}$/);
  expect(plugin.file).toBe([id, plugin.sha256, "plugin.wasm"].join("/"));
  const served = await page.request.get("/plugins/" + plugin.file);
  expect(served.ok()).toBe(true);
  const bytes = await served.body();
  expect(bytes.equals(readFileSync(resolve(directory, plugin.file)))).toBe(
    true,
  );
  expect(createHash("sha256").update(bytes).digest("hex")).toBe(plugin.sha256);
  expect([...bytes.subarray(0, 8)]).toEqual([0, 97, 115, 109, 13, 0, 1, 0]);
  return { index, plugin, bytes, directory };
}
