import { expect, test } from "@playwright/test";
import { createHash } from "node:crypto";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";

test.setTimeout(180_000);

test("current Components execute their declared typed surfaces and tools", async ({
  page,
}) => {
  const maintained = await maintainedPluginBundle(page);
  const componentPaths = maintained.plugins.map(
    ({ file }) => `/plugins/${file}`,
  );
  await page.route("**/abi-fixture", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<!doctype html><title>Plugin ABI fixture</title>",
    }),
  );
  await page.goto("/abi-fixture");
  const evidence = await page.evaluate(async (paths) => {
    const modulePath = "/src/plugins/component.ts";
    const { inspectComponent, instantiate, authorizeKind } = await import(
      modulePath
    );
    const results = [];
    for (const path of paths) {
      const response = await fetch(path);
      if (!response.ok) throw new Error("Missing current Component " + path);
      const bytes = new Uint8Array(await response.arrayBuffer());
      const inspection = await inspectComponent(bytes);
      const effects: string[] = [];
      const host: Record<string, unknown> = {};
      const v = "0.4.0";
      host[`microcrab:client-plugin/view-types@${v}`] = {};
      for (const cap of [
        "session-state",
        "session-state-write",
        "net",
        "conversation",
        "resources",
      ])
        host[`microcrab:client-plugin/${cap}@${v}`] = {
          request: (kind: string) => {
            authorizeKind(inspection.imports, kind);
            effects.push(kind);
            return effects.length;
          },
        };
      const { guest, manifest } = await instantiate(inspection, host);
      if (manifest.id !== path.split("/")[2])
        throw new Error("Component identity mismatch");
      const context = (target: string, locale = "en") =>
        JSON.stringify({
          schema_version: 1,
          server_origin: location.origin,
          owner_id: "abi-test",
          session_id: null,
          locale,
          instance_generation: 1,
          surface: { surface_id: "abi-" + target, target },
        });
      const init = JSON.parse(guest.init(context("sidebar")));
      const vars = JSON.stringify(init.vars_patch ?? {});
      const beforeRender = effects.length;
      const view = (target: string, locale = "en") => {
        const output = guest.renderView(target, vars, context(target, locale));
        if (output.error) throw new Error(output.error);
        return { mode: output.mode, content: JSON.parse(output.content) };
      };
      const entry = {
        id: manifest.id,
        targets: manifest.targets,
        providesTools: inspection.providesTools,
        sidebar: view("sidebar"),
        setting: view("setting-page"),
        expanded: view("expanded-page"),
        tab: view("session-tab"),
        zh: view("sidebar", "zh-CN"),
        renderEffects: effects.slice(beforeRender),
      };
      if (manifest.id === "microcrab.mcp-bridge") {
        const ctx = JSON.stringify({
          tool_invocation: {
            invocation_id: "real-abi-tool",
            session_id: "session",
            artifact: "a".repeat(64),
          },
        });
        const tool = JSON.parse(
          guest.startTool!(JSON.stringify({ action: "list" }), ctx),
        );
        const cancel = JSON.parse(guest.cancelTool!(ctx));
        results.push({ ...entry, tool, cancel });
      } else results.push(entry);
    }
    return results;
  }, componentPaths);
  expect(evidence.map((e) => e.id)).toEqual(
    maintained.plugins.map((p) => p.id),
  );
  const state = evidence.find((e) => e.id === "microcrab.variables-injector")!;
  expect(state.targets).toEqual(["sidebar", "expanded-page"]);
  expect(state.setting).toEqual({ mode: "native-json", content: null });
  expect(state.sidebar.mode).toBe("webview-html");
  expect(state.expanded.mode).toBe("webview-html");
  expect(JSON.stringify(state.sidebar.content)).toContain(
    "Select a conversation to inspect its session state.",
  );
  expect(JSON.stringify(state.zh.content)).toContain(
    "请选择一个会话以查看其状态。",
  );
  expect(state.renderEffects).toEqual([]);
  const mcp = evidence.find((e) => e.id === "microcrab.mcp-bridge")!;
  expect(mcp.targets).toEqual(["sidebar", "setting-page"]);
  expect(mcp.setting).toMatchObject({
    mode: "webview-html",
    content: { view_state: { $ref: "settings" } },
  });
  expect(mcp.sidebar).toMatchObject({
    mode: "webview-html",
    content: { view_state: { $ref: "sidebar" } },
  });
  expect(mcp.expanded.content).toBeNull();
  expect(mcp.tab.content).toBeNull();
  expect(mcp.providesTools).toBe(true);
  expect(mcp).toMatchObject({
    tool: { tool_completion: { status: "pending" } },
  });
  expect(mcp).not.toHaveProperty("cancel.error");
  expect(mcp).not.toHaveProperty("cancel.tool_completion");
  const fixture = evidence.find((e) => e.id === "microcrab.fixture")!;
  expect(fixture.setting.content.type).toBe("column");
});

for (const rejected of [
  "untrusted:client-plugin/view-types@0.4.0",
  "microcrab:client-plugin/view-types@0.2.0",
  "microcrab:client-plugin/view-types@0.3.0",
]) {
  test(
    "unsupported import " +
      rejected +
      " preserves installed bytes and owner choices",
    async ({ page }) => {
      const index = await maintainedPluginBundle(page);
      const id = "microcrab.variables-injector";
      const replacement = index.plugins.find((plugin) => plugin.id === id)!;
      // Change one import in the current Component without altering its framing.
      const invalidPath = "/plugins/unsupported-import.wasm";
      await page.route("**/abi-fixture", (route) =>
        route.fulfill({
          contentType: "text/html",
          body: "<!doctype html><title>ABI rejection</title>",
        }),
      );
      await page.goto("/abi-fixture");
      const bytes = Buffer.from(
        await page.evaluate(
          async (file) =>
            Array.from(
              new Uint8Array(
                await (await fetch("/plugins/" + file)).arrayBuffer(),
              ),
            ),
          replacement.file,
        ),
      );
      const offset = bytes.indexOf("microcrab:client-plugin/view-types@0.4.0");
      expect(offset).toBeGreaterThan(0);
      bytes.write(rejected, offset, "ascii");
      const hash = createHash("sha256").update(bytes).digest("hex");
      await page.route("**" + invalidPath, (route) =>
        route.fulfill({ contentType: "application/wasm", body: bytes }),
      );
      await page.route("**/plugins/current.json", (route) =>
        route.fulfill({
          json: {
            version: 1,
            plugins: [{ ...replacement, supersedes: [hash] }],
          },
        }),
      );
      const actual = await page.evaluate(
        async ({ id, invalidPath }) => {
          const registryPath = "/src/plugins/registry.ts";
          const storePath = "/src/plugins/store.ts";
          const { PluginRegistry } = await import(registryPath);
          const { PluginStore } = await import(storePath);
          const ownerId = `retained-abi-${crypto.randomUUID()}`;
          const store = new PluginStore(
            JSON.stringify([location.origin, ownerId]),
          );
          const bytes = new Uint8Array(
            await (await fetch(invalidPath)).arrayBuffer(),
          );
          const preferences = {
            sessions: { preserved: { [id]: false } },
            tombstones: [],
          };
          await store.put({
            manifest: {
              schema_version: 1,
              id,
              name: "Unsupported import",
              version: "0.4.0",
              targets: ["sidebar"],
            },
            imports: [],
            bytes,
            enabledByDefault: true,
            priority: 7,
            status: "disabled",
          });
          await store.savePreferences(preferences);
          await store.writeKV(id, "retained", "owner-value");
          let effects = 0;
          const registry = new PluginRegistry({
            serverOrigin: location.origin,
            ownerId,
            effectHandler: async () => {
              effects++;
              return null;
            },
          });
          try {
            await registry.initialize();
            const installed = registry
              .getSnapshot()
              .find((plugin: any) => plugin.manifest.id === id);
            let error = "";
            try {
              await registry.render(id, "sidebar");
            } catch (cause) {
              error = String(cause);
            }
            const persisted = (await store.plugins()).find(
              (plugin: any) => plugin.manifest.id === id,
            );
            return {
              error:
                error ||
                registry
                  .getSnapshot()
                  .find((plugin: any) => plugin.manifest.id === id)?.error,
              unchanged:
                installed.bytes.length === bytes.length &&
                installed.bytes.every(
                  (byte: number, i: number) => byte === bytes[i],
                ) &&
                persisted.bytes.length === bytes.length &&
                persisted.bytes.every(
                  (byte: number, i: number) => byte === bytes[i],
                ),
              preferences: await store.preferences(),
              kv: await store.kv(id),
              enabledByDefault: persisted.enabledByDefault,
              priority: persisted.priority,
              effects,
            };
          } finally {
            registry.dispose();
            store.close();
          }
        },
        { id, invalidPath },
      );
      expect(actual.error).toContain(
        "unsupported Component import: " + rejected,
      );
      expect(actual.unchanged).toBe(true);
      expect(actual.preferences).toEqual({
        sessions: { preserved: { [id]: false } },
        tombstones: [],
      });
      expect(actual.kv).toEqual({ retained: "owner-value" });
      expect(actual.enabledByDefault).toBe(true);
      expect(actual.priority).toBe(7);
      expect(actual.effects).toBe(0);
    },
  );
}
