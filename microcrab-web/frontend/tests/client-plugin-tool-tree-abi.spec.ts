import { createServer, type ServerResponse } from "node:http";
import { expect, test } from "@playwright/test";
import { maintainedPluginBundle, readBuiltPlugin } from "./plugin-bundle-fixture";

test.setTimeout(30_000);

async function mountFixtureRoutes(page: import("@playwright/test").Page) {
  const localBytes = readBuiltPlugin("local-tool-tree");
  const netBytes = readBuiltPlugin("network-tool-tree");
  const dualBytes = readBuiltPlugin("dual-network-tool-tree");
  const badSigBytes = readBuiltPlugin("bad-sig-tool-tree");
  await page.route("**/tool-tree-fixture.html", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<!doctype html><title>Tool-tree ABI 0.4.1</title>",
    }),
  );
  for (const [name, body] of [
    ["local-tool-tree.wasm", localBytes],
    ["network-tool-tree.wasm", netBytes],
    ["dual-network-tool-tree.wasm", dualBytes],
    ["bad-sig-tool-tree.wasm", badSigBytes],
  ] as const) {
    await page.route(`**/plugins/${name}`, (route) =>
      route.fulfill({
        contentType: "application/wasm",
        body,
        headers: { "cache-control": "no-store" },
      }),
    );
  }
  return { localBytes, netBytes, dualBytes, badSigBytes };
}

test("ABI 0.4.1 linkage, retained 0.4.0 coexistence, and rejection of mixed/unknown/partial Components", async ({
  page,
}) => {
  const maintained = await maintainedPluginBundle(page);
  const { netBytes } = await mountFixtureRoutes(page);
  await page.goto("/tool-tree-fixture.html");

  const result = await page.evaluate(
    async ({ maintainedPlugins }) => {
      const { inspectComponent, instantiate } = await import(
        "/src/plugins/component.ts"
      );
      const { PluginRegistry } = await import("/src/plugins/registry.ts");

      const loadBytes = async (url: string) =>
        new Uint8Array(await (await fetch(url)).arrayBuffer());

      const localBytes = await loadBytes("/plugins/local-tool-tree.wasm");
      const netBytes = await loadBytes("/plugins/network-tool-tree.wasm");
      const badSigBytes = await loadBytes("/plugins/bad-sig-tool-tree.wasm");
      const localInsp = await inspectComponent(localBytes);
      const netInsp = await inspectComponent(netBytes);

      let badSigError = "";
      try {
        await inspectComponent(badSigBytes);
      } catch (e) {
        badSigError = e instanceof Error ? e.message : String(e);
      }

      const retainedChecks = [];
      for (const p of maintainedPlugins) {
        const bytes = await loadBytes(`/plugins/${p.file}`);
        const insp = await inspectComponent(bytes);
        retainedChecks.push({
          id: p.id,
          abi: insp.abi,
          providesLegacyTools: insp.providesLegacyTools,
          providesToolTree: insp.providesToolTree,
          providesTools: insp.providesTools,
        });
      }

      // Reject mixed @0.4.0 and @0.4.1 imports in a single Component.
      const mixed = netBytes.slice();
      const needle = new TextEncoder().encode(
        "microcrab:client-plugin/net@0.4.1",
      );
      const replacement = new TextEncoder().encode(
        "microcrab:client-plugin/net@0.4.0",
      );
      let mixedIdx = -1;
      for (let i = 0; i <= mixed.length - needle.length; i++) {
        let ok = true;
        for (let j = 0; j < needle.length; j++) {
          if (mixed[i + j] !== needle[j]) {
            ok = false;
            break;
          }
        }
        if (ok) {
          mixedIdx = i;
          break;
        }
      }
      if (mixedIdx < 0) throw new Error("net@0.4.1 import not found");
      mixed.set(replacement, mixedIdx);
      let mixedError = "";
      try {
        await inspectComponent(mixed);
      } catch (e) {
        mixedError = e instanceof Error ? e.message : String(e);
      }

      // Reject unknown ABI version (@0.4.2).
      const unknown = localBytes.slice();
      const vtNeedle = new TextEncoder().encode(
        "microcrab:client-plugin/view-types@0.4.1",
      );
      const vtRep = new TextEncoder().encode(
        "microcrab:client-plugin/view-types@0.4.2",
      );
      let vtIdx = -1;
      for (let i = 0; i <= unknown.length - vtNeedle.length; i++) {
        let ok = true;
        for (let j = 0; j < vtNeedle.length; j++) {
          if (unknown[i + j] !== vtNeedle[j]) {
            ok = false;
            break;
          }
        }
        if (ok) {
          vtIdx = i;
          break;
        }
      }
      if (vtIdx < 0) throw new Error("view-types@0.4.1 import not found");
      unknown.set(vtRep, vtIdx);
      let unknownError = "";
      try {
        await inspectComponent(unknown);
      } catch (e) {
        unknownError = e instanceof Error ? e.message : String(e);
      }

      // Reject partial tool-tree export missing required methods on instantiate.
      const brokenInsp = {
        ...localInsp,
        files: localInsp.files.map(([name, bytes]: [string, Uint8Array]) => {
          if (name !== "plugin.js") return [name, bytes] as [string, Uint8Array];
          const text = new TextDecoder().decode(bytes);
          const patched = text.replace(
            'return { toolTree: toolTree041, init, manifest, "microcrab:client-plugin/tool-tree@0.4.1": toolTree041,',
            'return { toolTree: toolTree041, init, manifest, "microcrab:client-plugin/tool-tree@0.4.1": { start: toolTree041.start },',
          );
          if (patched === text)
            throw new Error("Could not patch tool-tree export in plugin.js");
          return [name, new TextEncoder().encode(patched)] as [string, Uint8Array];
        }),
      };
      let partialError = "";
      try {
        await instantiate(brokenInsp, {
          "microcrab:client-plugin/view-types@0.4.1": {},
        });
      } catch (e) {
        partialError = e instanceof Error ? e.message : String(e);
      }

      // Verify pure tool-tree provider is NOT advertised in legacy toolInventory()
      // and is rejected by legacy executeTool().
      const ownerId = `tt-catalog-${crypto.randomUUID()}`;
      const registry = new PluginRegistry({
        serverOrigin: location.origin,
        ownerId,
      });
      await registry.initialize();
      await registry.importPlugin(localBytes, { enabledByDefault: true });
      await registry.setSession("s-local");
      const legacyInventory = registry.toolInventory();
      let legacyExecError = "";
      try {
        const installed = registry
          .getSnapshot()
          .find((p) => p.manifest.id === "microcrab.test-local-tree")!;
        await registry.executeTool(
          {
            plugin: installed.manifest.id,
            action: "list",
            artifact: installed.artifact!,
          },
          {
            invocation_id: "legacy-should-fail",
            session_id: "s-local",
            parent_session_id: "s-local",
            call_id: "call-0",
            catalog_digest: "cat-0",
            epoch: 1,
            turn_id: 1,
            round_id: 1,
            deadline_ms: Date.now() + 5000,
          },
          new AbortController().signal,
        );
      } catch (e) {
        legacyExecError = e instanceof Error ? e.message : String(e);
      }
      registry.dispose();

      return {
        local: {
          abi: localInsp.abi,
          imports: localInsp.imports,
          providesTools: localInsp.providesTools,
          providesLegacyTools: localInsp.providesLegacyTools,
          providesToolTree: localInsp.providesToolTree,
        },
        net: {
          abi: netInsp.abi,
          imports: netInsp.imports,
          providesTools: netInsp.providesTools,
          providesLegacyTools: netInsp.providesLegacyTools,
          providesToolTree: netInsp.providesToolTree,
        },
        retainedChecks,
        mixedError,
        unknownError,
        partialError,
        badSigError,
        legacyInventoryIds: legacyInventory.map((x: any) => x.id),
        legacyExecError,
      };
    },
    { maintainedPlugins: maintained.plugins },
  );

  // Sanity check that real binary was used.
  expect(netBytes.byteLength).toBeGreaterThan(0);

  expect(result.local).toEqual({
    abi: "0.4.1",
    imports: ["microcrab:client-plugin/view-types@0.4.1"],
    providesTools: true,
    providesLegacyTools: false,
    providesToolTree: true,
  });
  expect(result.net.abi).toBe("0.4.1");
  expect(result.net.imports.sort()).toEqual([
    "microcrab:client-plugin/net@0.4.1",
    "microcrab:client-plugin/resources@0.4.1",
    "microcrab:client-plugin/view-types@0.4.1",
  ]);
  expect(result.net.providesTools).toBe(true);
  expect(result.net.providesLegacyTools).toBe(false);
  expect(result.net.providesToolTree).toBe(true);

  const varsInj = result.retainedChecks.find(
    (c) => c.id === "microcrab.variables-injector",
  )!;
  expect(varsInj).toEqual({
    id: "microcrab.variables-injector",
    abi: "0.4.0",
    providesLegacyTools: false,
    providesToolTree: false,
    providesTools: false,
  });
  const mcp = result.retainedChecks.find(
    (c) => c.id === "microcrab.mcp-bridge",
  )!;
  expect(mcp).toEqual({
    id: "microcrab.mcp-bridge",
    abi: "0.4.0",
    providesLegacyTools: true,
    providesToolTree: false,
    providesTools: true,
  });
  const fixture = result.retainedChecks.find(
    (c) => c.id === "microcrab.fixture",
  )!;
  expect(fixture).toEqual({
    id: "microcrab.fixture",
    abi: "0.4.1",
    providesLegacyTools: false,
    providesToolTree: false,
    providesTools: false,
  });

  expect(result.mixedError).toContain("mixes incompatible client-plugin ABI");
  expect(result.unknownError).toContain("unsupported Component import");
  expect(result.partialError).toContain("missing required method");
  expect(result.badSigError).toContain("WIT signature mismatch");
  expect(result.legacyInventoryIds).not.toContain("microcrab.test-local-tree");
  expect(result.legacyExecError).toContain("unavailable");
});

test("dual-network-tool-tree links both ABIs and routes legacy vs tool-tree independently", async ({
  page,
}) => {
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({ json: { version: 1, plugins: [] } }),
  );
  await mountFixtureRoutes(page);
  await page.goto("/tool-tree-fixture.html");

  const outcome = await page.evaluate(async () => {
    const { inspectComponent } = await import("/src/plugins/component.ts");
    const { PluginRegistry } = await import("/src/plugins/registry.ts");
    const bytes = new Uint8Array(
      await (await fetch("/plugins/dual-network-tool-tree.wasm")).arrayBuffer(),
    );
    const insp = await inspectComponent(bytes);
    const registry = new PluginRegistry({
      serverOrigin: location.origin,
      ownerId: `tt-dual-${crypto.randomUUID()}`,
    });
    await registry.initialize();
    const installed = await registry.importPlugin(bytes, {
      enabledByDefault: true,
    });
    await registry.setSession("sess-dual");
    const pid = installed.manifest.id;
    const legacyInventory = registry.toolInventory().map((x: any) => x.id);
    const legacyResult = await registry.executeTool(
      { plugin: pid, action: "list", artifact: installed.artifact! },
      {
        invocation_id: "dual-legacy-1",
        session_id: "sess-dual",
        parent_session_id: "sess-dual",
        call_id: "call-legacy",
        catalog_digest: "cat-dual",
        epoch: 1,
        turn_id: 1,
        round_id: 1,
        deadline_ms: Date.now() + 5000,
      },
      new AbortController().signal,
    );
    const treeResult = await registry.toolTreeBrowse(
      pid,
      { at: [], limit: 10 },
      {
        invocation_id: "dual-tree-1",
        session_id: "sess-dual",
        parent_session_id: "sess-dual",
        call_id: "call-tree",
        catalog_digest: "cat-dual",
        epoch: 1,
        turn_id: 1,
        round_id: 2,
        deadline_ms: Date.now() + 5000,
      },
      new AbortController().signal,
    );
    registry.dispose();
    return {
      abi: insp.abi,
      providesLegacyTools: insp.providesLegacyTools,
      providesToolTree: insp.providesToolTree,
      legacyInventory,
      legacyResult,
      treeEntries: treeResult.entries.map((e) => e.segment),
    };
  });

  expect(outcome.abi).toBe("0.4.1");
  expect(outcome.providesLegacyTools).toBe(true);
  expect(outcome.providesToolTree).toBe(true);
  expect(outcome.legacyInventory).toContain("microcrab.test-dual-tree");
  expect(outcome.legacyResult).toEqual({ route: "legacy" });
  expect(outcome.treeEntries).toEqual(["echo"]);
});

test("local-tool-tree enforces single-consume execute, transition/identity/UI-patch guards, and cancel cleanup", async ({
  page,
}) => {
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({ json: { version: 1, plugins: [] } }),
  );
  await mountFixtureRoutes(page);
  await page.goto("/tool-tree-fixture.html");

  const outcome = await page.evaluate(async () => {
    const { PluginRegistry } = await import("/src/plugins/registry.ts");
    const bytes = new Uint8Array(
      await (await fetch("/plugins/local-tool-tree.wasm")).arrayBuffer(),
    );
    const registry = new PluginRegistry({
      serverOrigin: location.origin,
      ownerId: `tt-local-${crypto.randomUUID()}`,
    });
    const makeInv = (id: string, deadlineOffset = 5000) => ({
      invocation_id: id,
      session_id: "sess-local",
      parent_session_id: "sess-local",
      call_id: `call-${id}`,
      catalog_digest: "cat-1",
      epoch: 1,
      turn_id: 1,
      round_id: 1,
      deadline_ms: Date.now() + deadlineOffset,
    });
    await registry.initialize();
    await registry.importPlugin(bytes, { enabledByDefault: true });
    await registry.setSession("sess-local");
    const pid = "microcrab.test-local-tree";

    const listed = await registry.toolTreeBrowse(
      pid,
      { at: [], limit: 10 },
      makeInv("browse-1"),
      new AbortController().signal,
    );
    const described = await registry.toolTreeDescribe(
      pid,
      ["upper"],
      makeInv("desc-1"),
      new AbortController().signal,
    );
    const prepCtrl = new AbortController();
    const prepared = await registry.toolTreePrepare(
      pid,
      ["upper"],
      makeInv("prep-1"),
      prepCtrl.signal,
    );
    const executed = await registry.toolTreeExecute(pid, "prep-1", {
      at: ["upper"],
      argumentsJson: JSON.stringify({ text: "microcrab" }),
    });
    let secondExecError = "";
    try {
      await registry.toolTreeExecute(pid, "prep-1", {
        at: ["upper"],
        argumentsJson: JSON.stringify({ text: "again" }),
      });
    } catch (e) {
      secondExecError = e instanceof Error ? e.message : String(e);
    }

    // Illegal progress transition: listed returned for describe.
    let transitionError = "";
    try {
      await registry.toolTreeDescribe(
        pid,
        ["invalid-transition"],
        makeInv("desc-bad-transition"),
        new AbortController().signal,
      );
    } catch (e) {
      transitionError = e instanceof Error ? e.message : String(e);
    }

    // Echoed identity mismatch.
    let identityError = "";
    try {
      await registry.toolTreeDescribe(
        pid,
        ["bad-identity"],
        makeInv("desc-bad-identity"),
        new AbortController().signal,
      );
    } catch (e) {
      identityError = e instanceof Error ? e.message : String(e);
    }

    // Forbidden UI patch (attempts tool_completion inside vars_patch_json).
    let uiPatchError = "";
    try {
      await registry.toolTreeDescribe(
        pid,
        ["bad-ui-patch"],
        makeInv("desc-bad-patch"),
        new AbortController().signal,
      );
    } catch (e) {
      uiPatchError = e instanceof Error ? e.message : String(e);
    }

    // Cancel while prepared: single cleanup, UI patch applied, execute rejected.
    const cancelCtrl = new AbortController();
    await registry.toolTreePrepare(
      pid,
      ["upper"],
      makeInv("prep-cancel"),
      cancelCtrl.signal,
    );
    cancelCtrl.abort();
    await new Promise((r) => setTimeout(r, 100));
    let execAfterCancelError = "";
    try {
      await registry.toolTreeExecute(pid, "prep-cancel", {
        at: ["upper"],
        argumentsJson: JSON.stringify({ text: "late" }),
      });
    } catch (e) {
      execAfterCancelError = e instanceof Error ? e.message : String(e);
    }

    const view = registry.view(pid, "sidebar");
    registry.dispose();
    return {
      listedEntries: listed.entries.map((e) => e.segment),
      describedKey: Array.from(described.privateTarget.key),
      preparedDesc: prepared.description,
      executed,
      secondExecError,
      transitionError,
      identityError,
      uiPatchError,
      execAfterCancelError,
      vars: view.vars,
    };
  });

  expect(outcome.listedEntries).toEqual([
    "upper",
    "invalid-transition",
    "bad-identity",
    "bad-ui-patch",
  ]);
  expect(Buffer.from(outcome.describedKey).toString("utf8")).toBe(
    "local:upper",
  );
  expect(outcome.preparedDesc).toContain("ASCII uppercase");
  expect(JSON.parse(outcome.executed)).toEqual({ text: "MICROCRAB" });
  expect(outcome.secondExecError).toContain("no active prepared");
  expect(outcome.transitionError).toContain("illegal tool-tree progress");
  expect(outcome.identityError).toContain("identity mismatch");
  expect(outcome.uiPatchError).toContain("cannot include tool completions");
  expect(outcome.execAfterCancelError).toContain("no active prepared");
  expect(outcome.vars).toMatchObject({
    ready: true,
    last_op: "execute",
    cancelled: true,
  });
});

test("network-tool-tree handles async pending/resume, SSE frames, chaining, duplicate terminal rejection, and view coexistence", async ({
  page,
}) => {
  let httpCalls = 0;
  let cancelCalls = 0;
  let allowedOrigin = "*";
  const openSse: ServerResponse[] = [];
  const server = createServer((req, res) => {
    res.setHeader("access-control-allow-origin", allowedOrigin);
    res.setHeader("access-control-allow-headers", "*");
    res.setHeader("access-control-allow-methods", "POST, GET, OPTIONS");
    res.setHeader("access-control-allow-private-network", "true");
    if (req.method === "OPTIONS") {
      res.writeHead(204);
      res.end();
      return;
    }
    let body = "";
    req.on("data", (chunk) => {
      body += String(chunk);
    });
    req.on("end", () => {
      if (body.includes('"cancel":true')) {
        cancelCalls++;
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify({ ok: true }));
        return;
      }
      httpCalls++;
      if (body.includes('"step":2')) {
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify({ chained: true }));
        return;
      }
      if (req.headers.accept === "text/event-stream") {
        res.writeHead(200, {
          "content-type": "text/event-stream",
          "cache-control": "no-cache",
        });
        openSse.push(res);
        res.write("event: tick\ndata: one\n\n");
        setTimeout(() => {
          if (!res.writableEnded) res.write("event: tick\ndata: two\n\n");
        }, 650);
        setTimeout(() => {
          if (!res.writableEnded) res.end();
        }, 1400);
        return;
      }
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ call: httpCalls, echo: body }));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string")
    throw new Error("Expected TCP address");
  const endpoint = `http://127.0.0.1:${address.port}/rpc`;

  const diagnostics: string[] = [];
  try {
    page.on("requestfailed", (req) =>
      diagnostics.push(`${req.method()} ${req.url()} -> ${req.failure()?.errorText}`),
    );
    page.on("console", (msg) => {
      if (msg.type() === "error") diagnostics.push(`console.error: ${msg.text()}`);
    });
    await page.route("**/plugins/current.json", (route) =>
      route.fulfill({ json: { version: 1, plugins: [] } }),
    );
    await mountFixtureRoutes(page);
    await page.goto("/tests/fixtures/plugin-network.html");
    allowedOrigin = new URL(page.url()).origin;

    const outcome = await page.evaluate(
      async ({ endpoint }) => {
        const { PluginRegistry } = await import("/src/plugins/registry.ts");
        const { PluginResources } = await import("/src/plugins/resources.ts");
        const bytes = new Uint8Array(
          await (await fetch("/plugins/network-tool-tree.wasm")).arrayBuffer(),
        );
        const ownerId = `tt-net-${crypto.randomUUID()}`;
        const registry = new PluginRegistry({
          serverOrigin: location.origin,
          ownerId,
        });
        const makeInv = (id: string) => ({
          invocation_id: id,
          session_id: "sess-net",
          parent_session_id: "sess-net",
          call_id: `call-${id}`,
          catalog_digest: "cat-1",
          epoch: 1,
          turn_id: 1,
          round_id: 1,
          deadline_ms: Date.now() + 15000,
        });
        await registry.initialize();
        const log = (msg: string) => console.log(`[tt-net] ${msg}`);
        log("importing plugin");
        const installed = await registry.importPlugin(bytes, {
          enabledByDefault: true,
        });
        const resources = new PluginResources(
          location.origin,
          ownerId,
          installed.manifest.id,
          installed.artifact!,
        );
        resources.configure(
          { id: "svc", endpoint, enabled: true },
          true,
        );
        await registry.setSession("sess-net");
        const pid = installed.manifest.id;

        // Render a view concurrently before tool operations.
        log("render before");
        const viewBefore = await registry.render(pid, "sidebar");

        // 1. Async browse via resource-list.
        log("browse");
        const listed = await registry.toolTreeBrowse(
          pid,
          { at: [], limit: 10 },
          makeInv("net-browse"),
          new AbortController().signal,
        );

        // 2. Async describe + prepare + execute (chained 2-step HTTP).
        log("describe chain");
        await registry.toolTreeDescribe(
          pid,
          ["chain"],
          makeInv("net-desc-chain"),
          new AbortController().signal,
        );
        log("prepare chain");
        await registry.toolTreePrepare(
          pid,
          ["chain"],
          makeInv("net-prep-chain"),
          new AbortController().signal,
        );
        log("execute chain");
        const chainOut = await registry.toolTreeExecute(pid, "net-prep-chain", {
          at: ["chain"],
          argumentsJson: JSON.stringify({ note: "go" }),
        });

        // 3. Async SSE stream (multiple non-terminal frames + one terminal reply).
        log("prepare sse");
        await registry.toolTreePrepare(
          pid,
          ["stream"],
          makeInv("net-prep-sse"),
          new AbortController().signal,
        );
        log("execute sse");
        const sseOut = await registry.toolTreeExecute(pid, "net-prep-sse", {
          at: ["stream"],
          argumentsJson: JSON.stringify({}),
        });

        // 4. Confirm view remained intact and live after tree ops.
        log("render after");
        const viewAfter = await registry.render(pid, "sidebar", true);

        // 5. History reset drops pending tool-tree op without crashing.
        log("history reset");
        const resetCtrl = new AbortController();
        const pendingOp = registry.toolTreePrepare(
          pid,
          ["fetch"],
          makeInv("net-prep-reset"),
          resetCtrl.signal,
        );
        registry.observe("history-reset", {});
        let resetErr = "";
        try {
          await pendingOp;
        } catch (e) {
          resetErr = e instanceof Error ? e.message : String(e);
        }

        // 6. Duplicate terminal event rejection on an active pending request.
        log("dup terminal");
        const origCompletion = (registry as any).completion.bind(registry);
        let capturedCallArgs: any[] | undefined;
        (registry as any).completion = (...args: any[]) => {
          if (args[6]?.tool_invocation?.invocation_id === "net-dup-terminal" && args[8] === true) {
            capturedCallArgs = args;
          }
          return origCompletion(...args);
        };
        try {
          await registry.toolTreeBrowse(
            pid,
            { at: [], limit: 5 },
            makeInv("net-dup-terminal"),
            new AbortController().signal,
          );
        } finally {
          (registry as any).completion = origCompletion;
        }
        const dupReplay = capturedCallArgs
          ? (registry as any).completion(...capturedCallArgs)
          : "missing-capture";
        const dupDropped = capturedCallArgs !== undefined && dupReplay === undefined;

        // 7. Disallowed effect (ws-open) fails only that invocation without faulting the instance.
        log("disallowed ws isolation");
        let wsIsolationErr = "";
        try {
          await registry.toolTreeDescribe(
            pid,
            ["disallowed-ws"],
            makeInv("net-disallowed-ws"),
            new AbortController().signal,
          );
        } catch (e) {
          wsIsolationErr = e instanceof Error ? e.message : String(e);
        }
        const statusAfterWs = registry
          .getSnapshot()
          .find((p) => p.manifest.id === pid)?.status;
        const browseAfterWs = await registry.toolTreeBrowse(
          pid,
          { at: [], limit: 5 },
          makeInv("net-browse-after-ws"),
          new AbortController().signal,
        );

        // 8. Forbidden cancel() vars_patch is rejected without mutating instance.vars or faulting.
        log("bad cancel patch");
        const badCancelCtrl = new AbortController();
        const badCancelOp = registry.toolTreePrepare(
          pid,
          ["bad-cancel-patch"],
          makeInv("net-bad-cancel-patch"),
          badCancelCtrl.signal,
        );
        await new Promise((r) => setTimeout(r, 20));
        badCancelCtrl.abort();
        try {
          await badCancelOp;
        } catch {
          /* expected cancel */
        }
        await new Promise((r) => setTimeout(r, 120));
        const varsAfterBadCancel = { ...registry.view(pid, "sidebar").vars };

        // 9. Cancel in-flight dispatched SSE triggers discard-only cleanup POST
        //    and its terminal callback must NOT leak into legacy onPhase("event-result").
        log("cancel dispatched sse");
        const origInvoke = (registry as any).invoke.bind(registry);
        let leakedCleanupEventResults = 0;
        (registry as any).invoke = (...args: any[]) => {
          if (args[2] === "onPhase" && args[3]?.[0] === "event-result") {
            leakedCleanupEventResults++;
          }
          return origInvoke(...args);
        };
        await registry.toolTreePrepare(
          pid,
          ["stream"],
          makeInv("net-prep-cancel"),
          new AbortController().signal,
        );
        const execCancelPromise = registry.toolTreeExecute(
          pid,
          "net-prep-cancel",
          { at: ["stream"], argumentsJson: "{}" },
        );
        await new Promise((r) => setTimeout(r, 80));
        registry.cancelToolTree("net-prep-cancel");
        let cancelExecErr = "";
        try {
          await execCancelPromise;
        } catch (e) {
          cancelExecErr = e instanceof Error ? e.message : String(e);
        }
        await new Promise((r) => setTimeout(r, 250));
        (registry as any).invoke = origInvoke;

        const finalVars = registry.view(pid, "sidebar").vars;
        registry.dispose();
        return {
          viewBeforeReady: viewBefore.tree !== null,
          viewAfterReady: viewAfter.tree !== null,
          listedSegments: listed.entries.map((e) => e.segment),
          chainOut: JSON.parse(chainOut),
          sseOut: JSON.parse(sseOut),
          resetErr,
          dupDropped,
          wsIsolationErr,
          statusAfterWs,
          browseAfterWsSegments: browseAfterWs.entries.map((e) => e.segment),
          varsAfterBadCancel,
          leakedCleanupEventResults,
          cancelExecErr,
          finalVars,
        };
      },
      { endpoint },
    );

    expect(outcome.viewBeforeReady).toBe(true);
    expect(outcome.viewAfterReady).toBe(true);
    expect(outcome.listedSegments).toEqual(["fetch", "stream", "chain"]);
    expect(JSON.parse(JSON.parse(outcome.chainOut.final).body)).toEqual({
      chained: true,
    });
    expect(outcome.sseOut.frame_count).toBe(2);
    expect(outcome.sseOut.frames.length).toBe(2);
    expect(outcome.resetErr).toContain("retired");
    expect(outcome.dupDropped).toBe(true);
    expect(outcome.wsIsolationErr).toContain("resource grant");
    expect(outcome.statusAfterWs).toBe("ready");
    expect(outcome.browseAfterWsSegments).toEqual(["fetch", "stream", "chain"]);
    expect(outcome.varsAfterBadCancel).not.toHaveProperty("tool_completion");
    expect(outcome.varsAfterBadCancel).not.toHaveProperty("remove_block_slots");
    expect(outcome.leakedCleanupEventResults).toBe(0);
    expect(outcome.cancelExecErr).toContain("cancelled");
    expect(outcome.finalVars.cancelled).toBe(true);
    expect(cancelCalls).toBe(1);
    expect(httpCalls).toBe(4); // 2 chain + 1 completed SSE + 1 cancelled SSE
  } catch (err) {
    throw new Error(`${String(err)}\nDiagnostics: ${diagnostics.join("\n")}`);
  } finally {
    for (const res of openSse) {
      if (!res.writableEnded) res.end();
    }
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
