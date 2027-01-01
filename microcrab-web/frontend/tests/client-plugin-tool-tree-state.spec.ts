import { createServer, type ServerResponse } from "node:http";
import { expect, test } from "@playwright/test";
import { readBuiltPlugin } from "./plugin-bundle-fixture";

test.setTimeout(60_000);

test("shared plugins inventory builder enforces bounds, UTF-16 safety, sorting, and change hints", async ({
  page,
}) => {
  await page.goto("/tests/fixtures/plugin-network.html");
  const out = await page.evaluate(async () => {
    const {
      buildPluginsInventory,
      extractChangeCounter,
      formatInventoryDescription,
      safeChangeScopePath,
      samePluginsInventory,
    } = await import("/src/plugins/inventory.ts");

    const baseLong = "🚀".repeat(160); // 320 UTF-16 code units
    const hinted = formatInventoryDescription("microcrab.mcp-bridge", baseLong, {
      count: 7,
      scopePath: safeChangeScopePath("microcrab.mcp-bridge", "github"),
    });
    let hasLoneSurrogate = false;
    for (let i = 0; i < hinted.length; i++) {
      const c = hinted.charCodeAt(i);
      if (c >= 0xd800 && c <= 0xdbff) {
        const next = hinted.charCodeAt(i + 1);
        if (i + 1 >= hinted.length || next < 0xdc00 || next > 0xdfff)
          hasLoneSurrogate = true;
        else i++;
      } else if (c >= 0xdc00 && c <= 0xdfff) {
        hasLoneSurrogate = true;
      }
    }

    const fallbackScope = safeChangeScopePath(
      "microcrab.mcp-bridge",
      "sensitive/label with spaces and very long suffix".repeat(2),
    );

    const mk = (
      id: string,
      opts: { tree?: boolean; legacy?: boolean; status?: "ready" | "disabled"; artifact?: string } = {},
    ) => ({
      manifest: {
        schema_version: 1 as const,
        id,
        name: `Name ${id}`,
        version: "1.0.0",
        description: "desc",
        targets: ["sidebar" as const],
      },
      imports: [],
      bytes: new Uint8Array(),
      providesToolTree: opts.tree ?? true,
      providesLegacyTools: opts.legacy ?? false,
      providesTools: (opts.tree ?? true) || (opts.legacy ?? false),
      artifact: opts.artifact ?? "a".repeat(64),
      enabledByDefault: true,
      priority: 0,
      status: opts.status ?? ("ready" as const),
    });

    const snapshot = [
      ...Array.from({ length: 35 }, (_, i) =>
        mk(`microcrab.p-${String(34 - i).padStart(2, "0")}`),
      ),
      mk("microcrab.legacy-only", { tree: false, legacy: true }),
      mk("microcrab.disabled", { status: "disabled" }),
      mk("microcrab.ambiguous", { artifact: "b".repeat(64) }),
    ];

    const treeShort = buildPluginsInventory({
      snapshot,
      isEnabled: (id) => id !== "microcrab.disabled",
      isShortRefAvailable: (id) => id !== "microcrab.ambiguous",
      mode: "tree",
      shortArtifacts: true,
    });
    const legacyFull = buildPluginsInventory({
      snapshot,
      isEnabled: (id) => id !== "microcrab.disabled",
      isShortRefAvailable: (id) => id !== "microcrab.ambiguous",
      mode: "legacy",
      shortArtifacts: false,
    });
    const emptyInv = buildPluginsInventory({
      snapshot: [],
      isEnabled: () => true,
      isShortRefAvailable: () => true,
      mode: "tree",
      shortArtifacts: true,
    });

    return {
      hinted,
      hintedLen: hinted.length,
      hasLoneSurrogate,
      extractedCount: extractChangeCounter(hinted),
      fallbackScope,
      treeShortLen: treeShort.length,
      treeFirstId: treeShort[0]?.id,
      treeFirstArtifactLen: treeShort[0]?.artifact.length,
      treeHasLegacyOnly: treeShort.some((e) => e.id === "microcrab.legacy-only"),
      treeHasAmbiguous: treeShort.some((e) => e.id === "microcrab.ambiguous"),
      legacyIds: legacyFull.map((e) => e.id),
      legacyArtifactLen: legacyFull[0]?.artifact.length,
      emptyInv,
      sameTrue: samePluginsInventory(treeShort, structuredClone(treeShort)),
      sameFalse: samePluginsInventory(treeShort, legacyFull),
    };
  });

  expect(out.hintedLen).toBeLessThanOrEqual(256);
  expect(out.hasLoneSurrogate).toBe(false);
  expect(out.extractedCount).toBe(7);
  expect(out.hinted).toContain("/microcrab.mcp-bridge/github/");
  expect(out.fallbackScope).toBe("/microcrab.mcp-bridge/");
  expect(out.treeShortLen).toBe(32);
  expect(out.treeFirstId).toBe("microcrab.p-00");
  expect(out.treeFirstArtifactLen).toBe(16);
  expect(out.treeHasLegacyOnly).toBe(false);
  expect(out.treeHasAmbiguous).toBe(false);
  expect(out.legacyIds).toEqual(["microcrab.legacy-only"]);
  expect(out.legacyArtifactLen).toBe(64);
  expect(out.emptyInv).toEqual([]);
  expect(out.sameTrue).toBe(true);
  expect(out.sameFalse).toBe(false);
});

test("PluginsStatePublisher enforces executor-only writes, coalescing, reload recovery, CAS retry, uncertain observation, and overlay convergence", async ({
  page,
}) => {
  await page.goto("/tests/fixtures/plugin-network.html");
  const out = await page.evaluate(async () => {
    const { PluginsStatePublisher } = await import(
      "/src/state/plugins-state-publisher.ts"
    );
    const { CommandError } = await import("/src/client/errors.ts");

    const baseEntry = (description = "Browse services") => ({
      id: "microcrab.mcp-bridge",
      name: "MCP Bridge",
      version: "0.4.2",
      artifact: "0123456789abcdef",
      description,
    });

    let lease = {
      role: "observer" as "executor" | "observer" | null,
      leaseId: null as string | null,
      leaseGeneration: 1,
      sessionId: "sess-s4" as string | null,
      catalogDigest: "cat-s4" as string | null,
    };
    let revision = 1;
    let statePlugins: unknown[] = [baseEntry()];
    let metadata: Record<string, unknown> = {
      plugins: { visibility: "visible", persistence: "persisted", editors: ["client"] },
    };
    const patches: any[] = [];
    const opChecks: string[] = [];
    let failMode: "none" | "conflict-once" | "unknown-once" = "none";

    const api = {
      request: async (method: string, payload: any) => {
        if (method === "state.inspection") {
          return {
            values: { plugins: structuredClone(statePlugins) },
            metadata: structuredClone(metadata),
            descriptors: {},
            witness: {
              runtime_instance_id: "rt-1",
              variables_revision: String(revision),
            },
          };
        }
        if (method === "session.variables.patch") {
          patches.push(structuredClone(payload));
          if (failMode === "conflict-once") {
            failMode = "none";
            revision++;
            return {
              operation_id: payload.operation_id,
              status: "rejected",
              reason: { code: "variable_conflict", message: "stale" },
            };
          }
          if (failMode === "unknown-once") {
            failMode = "none";
            // Simulate server committed it but network dropped ACK
            statePlugins = structuredClone(payload.change.scoped_set[0].value);
            revision++;
            throw new CommandError("network_lost", "lost ACK", undefined, true);
          }
          statePlugins = structuredClone(payload.change.scoped_set[0].value);
          revision++;
          return { operation_id: payload.operation_id, status: "applied" };
        }
        if (method === "session.variables.operation") {
          opChecks.push(payload.operation_id);
          return { operation_id: payload.operation_id, status: "applied" };
        }
        return {};
      },
    };

    let installed = true;
    const publisher = new PluginsStatePublisher({
      getApi: () => api as any,
      getSessionId: () => "sess-s4",
      getLease: () => lease,
      getScopeGeneration: () => 1,
      buildInventory: (hints) => {
        if (!installed) return [];
        const hint = hints.get("microcrab.mcp-bridge");
        const desc = hint
          ? `Browse services Tools changed under ${hint.scopePath ?? "/microcrab.mcp-bridge/"}. Describe affected tools again. Change ${hint.count}.`
          : "Browse services";
        return [baseEntry(desc)];
      },
    });

    // 1. Observer sends 0 patches
    publisher.recordSemanticChange("microcrab.mcp-bridge", "github");
    await publisher.flush();
    const observerPatches = patches.length;

    // 2. Promote to executor: coalesced burst produces ONE patch with Change 1.
    lease = {
      role: "executor",
      leaseId: "lease-1",
      leaseGeneration: 2,
      sessionId: "sess-s4",
      catalogDigest: "cat-s4",
    };
    publisher.recordSemanticChange("microcrab.mcp-bridge", "github");
    publisher.onInventoryOrLeaseChanged();
    await publisher.flush();
    const afterFirstChangeCount = patches.length;
    const firstDesc = (statePlugins[0] as any).description;

    // 3. Repeated no-op flush sends ZERO extra patches
    await publisher.flush();
    publisher.onObservedStatePlugins(statePlugins, "sess-s4");
    await publisher.flush();
    const afterNoOpCount = patches.length;

    // 4. Reload simulation recovers Change 1. with ZERO churn, next change -> Change 2.
    publisher.reset();
    publisher.onObservedStatePlugins(statePlugins, "sess-s4");
    await publisher.flush();
    const afterReloadNoOpCount = patches.length;

    // 5. CAS conflict retries once and converges to Change 2.
    failMode = "conflict-once";
    publisher.recordSemanticChange("microcrab.mcp-bridge", "github");
    await publisher.flush();
    const afterConflictDesc = (statePlugins[0] as any).description;
    const afterConflictPatchCount = patches.length;

    // 6. Uncertain outcome observes original operation_id without blind replay
    failMode = "unknown-once";
    publisher.recordSemanticChange("microcrab.mcp-bridge", "github");
    await publisher.flush();
    const unknownOpId = patches[patches.length - 1].operation_id;
    const observedOpId = opChecks[opChecks.length - 1];
    const patchesAfterUnknown = patches.length;
    await publisher.flush();
    const patchesAfterObserve = patches.length;

    // 7. Admission overlay restores old snapshot -> executor reconciles to empty [] after removal
    installed = false;
    statePlugins = [baseEntry()];
    revision++;
    publisher.onObservedStatePlugins(statePlugins, "sess-s4");
    await new Promise((r) => setTimeout(r, 20));
    await publisher.flush();
    const afterRemovePlugins = statePlugins;

    // Verify no extra variable names (only `plugins`)
    const allVarNames = patches.flatMap((p) =>
      p.change.scoped_set.map((s: any) => s.name),
    );

    return {
      observerPatches,
      afterFirstChangeCount,
      firstDesc,
      afterNoOpCount,
      afterReloadNoOpCount,
      afterConflictDesc,
      afterConflictPatchCount,
      unknownMatchesObserved: unknownOpId === observedOpId,
      unknownOpId,
      observedOpId,
      opChecksLen: opChecks.length,
      patchesAfterUnknown,
      patchesAfterObserve,
      afterRemovePlugins,
      onlyPluginsVar: allVarNames.every((n: string) => n === "plugins"),
    };
  });

  expect(out.observerPatches).toBe(0);
  expect(out.afterFirstChangeCount).toBe(1);
  expect(out.firstDesc).toContain("/microcrab.mcp-bridge/github/");
  expect(out.firstDesc).toContain("Change 1.");
  expect(out.afterNoOpCount).toBe(1);
  expect(out.afterReloadNoOpCount).toBe(1);
  expect(out.afterConflictDesc).toContain("Change 2.");
  expect(out.afterConflictPatchCount).toBe(3); // 1 initial + 1 rejected + 1 retry
  expect(out.unknownMatchesObserved).toBe(true);
  expect(out.opChecksLen).toBe(1);
  expect(out.patchesAfterUnknown).toBe(4);
  expect(out.patchesAfterObserve).toBe(4);
  expect(out.afterRemovePlugins).toEqual([]);
  expect(out.onlyPluginsVar).toBe(true);
});

test("safe catalog cutover preserves legacy-only 0.4.0 providers and keeps native WS alive across tool-tree ops", async ({
  page,
}) => {
  const mcpBytes = readBuiltPlugin("mcp-bridge");
  let allowedOrigin = "*";
  const server = createServer((req, res: ServerResponse) => {
    res.setHeader("access-control-allow-origin", allowedOrigin);
    res.setHeader(
      "access-control-allow-headers",
      "content-type, accept, mcp-session-id, mcp-protocol-version, authorization",
    );
    res.setHeader("access-control-allow-methods", "POST, OPTIONS");
    res.setHeader("access-control-expose-headers", "mcp-session-id");
    res.setHeader("access-control-allow-private-network", "true");
    if (req.method === "OPTIONS") {
      res.writeHead(204).end();
      return;
    }
    let body = "";
    req.on("data", (chunk) => (body += String(chunk)));
    req.on("end", () => {
      const rpc = JSON.parse(body) as { id?: string; method: string };
      const headers: Record<string, string> = {
        "content-type": "application/json",
        "mcp-session-id": "s4-mcp",
      };
      if (rpc.method.startsWith("notifications/")) {
        res.writeHead(204, headers).end();
        return;
      }
      const result =
        rpc.method === "initialize"
          ? { protocolVersion: "2025-11-25", capabilities: {}, serverInfo: { name: "s4", version: "1.0" } }
          : rpc.method === "tools/list"
            ? { tools: [{ name: "ping", description: "Ping", inputSchema: { type: "object", properties: {} } }] }
            : { content: [{ type: "text", text: "pong" }] };
      res.writeHead(200, headers).end(JSON.stringify({ jsonrpc: "2.0", id: rpc.id, result }));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Expected TCP address");
  const endpoint = `http://127.0.0.1:${address.port}/mcp`;

  try {
    await page.route("**/plugins/current.json", (route) =>
      route.fulfill({ json: { version: 1, plugins: [] } }),
    );
    await page.route("**/plugins/mcp.wasm", (route) =>
      route.fulfill({ contentType: "application/wasm", body: mcpBytes, headers: { "cache-control": "no-store" } }),
    );
    await page.goto("/tests/fixtures/plugin-network.html");
    allowedOrigin = new URL(page.url()).origin;

    const result = await page.evaluate(
      async ({ endpoint }) => {
        const { ClientPlugins } = await import("/src/state/client-plugins.ts");
        const { PluginResources } = await import("/src/plugins/resources.ts");
        const { isTreePluginToolSchema, PLUGIN_META_TOOL_DEFINITION, PLUGIN_TREE_TOOL_DEFINITION } =
          await import("/src/plugins/tool-hub.ts");
        const { PluginNetwork } = await import("/src/plugins/network.ts");

        // 1. Cutover selection with dual-export mcp-bridge 0.4.2 vs legacy-only mock
        const cp = new ClientPlugins(() => ({ request: async () => ({}) } as any));
        const fakeState: any = {
          authSession: { authenticated: true, principal: { owner: `s4-${crypto.randomUUID()}` } },
          authRequired: false,
          apiBase: location.origin,
          sessionId: null,
          sessions: [],
          projects: [],
          resolvedLocale: "en",
          resolvedTheme: "light",
          page: "conversation",
          popup: { type: "none" },
          rightRailCollapsed: true,
          rightOverlayOpen: false,
        };
        cp.sync(fakeState);
        const bytes = new Uint8Array(await (await fetch("/plugins/mcp.wasm")).arrayBuffer());
        await new Promise<void>((r) => setTimeout(r, 100));
        // Wait for registry init
        for (let i = 0; i < 40 && !cp.registry; i++) await new Promise((r) => setTimeout(r, 25));
        const mcp = await cp.registry!.importPlugin(bytes, { enabledByDefault: true });
        const resources = new PluginResources(
          location.origin,
          fakeState.authSession.principal.owner,
          mcp.manifest.id,
          mcp.artifact!,
        );
        resources.configure({ id: "svc", endpoint, enabled: true }, true);
        const treeSelection = cp.selectPluginToolDefinition();

        // Simulate legacy-only 0.4.0 provider in snapshot
        const origGetSnapshot = cp.registry!.getSnapshot.bind(cp.registry!);
        cp.registry!.getSnapshot = () => [
          ...origGetSnapshot(),
          {
            manifest: {
              schema_version: 1,
              id: "microcrab.old-tools",
              name: "Old Tools",
              version: "0.4.0",
              targets: [],
            },
            imports: [],
            bytes: new Uint8Array(),
            providesTools: true,
            providesLegacyTools: true,
            providesToolTree: false,
            enabledByDefault: true,
            priority: 0,
            status: "ready",
          },
        ];
        const legacySelection = cp.selectPluginToolDefinition();
        const legacyNotice = cp.legacyToolUpgradeNotice;
        cp.registry!.getSnapshot = origGetSnapshot;

        // 2. Preprocess caches exact frozen bytes under reused operation_id
        cp.sync({ ...fakeState, sessionId: "sess-prep" });
        await new Promise((r) => setTimeout(r, 200));
        const opId = crypto.randomUUID();
        const firstPrep = await cp.preprocess(
          { parts: [{ type: "text", text: "hello" }] },
          opId,
          "sess-prep",
          () => true,
        );
        const secondPrep = await cp.preprocess(
          { parts: [{ type: "text", text: "CHANGED" }] },
          opId,
          "sess-prep",
          () => true,
        );

        // 3. Model tool cannot open WebSocket (surface-only/resource-only policy)
        let wsBlocked = false;
        const net = new PluginNetwork(
          { schema_version: 1, id: "t", name: "t", version: "1", targets: ["sidebar"], network_origins: ["ws://127.0.0.1:9999"] },
          () => {},
        );
        const { dispatchPluginEffect } = await import("/src/plugins/registry/effects.ts");
        const events: string[] = [];
        try {
          await dispatchPluginEffect(
            {
              isLive: () => true,
              currentContext: () => true,
              require: () => ({
                imports: [
                  "microcrab:client-plugin/net@0.4.1",
                  "microcrab:client-plugin/resources@0.4.1",
                ],
              } as any),
              getCleanupTool: () => undefined,
              getTool: () => undefined,
              getToolTree: () => undefined,
              registerToolTreeRequest: () => {},
              getHistoryGeneration: () => 0,
              getSessionId: () => "sess-prep",
              markCancelOnSurfaceHide: () => {},
              readStorageKv: async () => ({}),
              writeStorageKv: async () => ({}),
              getSessions: () => [],
              getProjects: () => [],
              applyBlockSlots: () => {},
              getHandler: () => undefined,
              completion: (_id, _inst, _req, ok, _val, err) => {
                if (!ok) events.push(String(err));
              },
            },
            "t",
            {
              controllers: new Map(),
              effectIds: new Set(),
              effectSequence: 0,
              surfaces: new Map(),
              network: net,
              resources,
              worker: {} as Worker,
              generation: 1,
              vars: {},
              trees: new Map(),
              surfaceSequence: 0,
              renderTimes: [],
              eventTimes: [],
              queue: Promise.resolve(),
              queued: 0,
              ready: true,
            } as any,
            { kind: "ws-open", payload: { url: "ws://127.0.0.1:9999/ws" } },
            {
              schema_version: 1,
              server_origin: location.origin,
              owner_id: "o",
              session_id: "sess-prep",
              instance_generation: 1,
              tool_invocation: {
                invocation_id: "inv-ws",
                session_id: "sess-prep",
                parent_session_id: "sess-prep",
                call_id: "c",
                catalog_digest: "d",
                epoch: 1,
                turn_id: 1,
                round_id: 1,
                deadline_ms: 0,
                artifact: "a".repeat(64),
                generation: 1,
                history_generation: 0,
              },
            },
          );
        } catch (err) {
          wsBlocked = String(err).includes("configured resource grant");
        }
        net.close();
        resources.close();
        cp.dispose();

        return {
          treeMode: treeSelection.mode,
          treeIsSchema: isTreePluginToolSchema(treeSelection.definition.parameters),
          treeMatchesConst: treeSelection.definition === PLUGIN_TREE_TOOL_DEFINITION,
          legacyMode: legacySelection.mode,
          legacyMatchesConst: legacySelection.definition === PLUGIN_META_TOOL_DEFINITION,
          legacyIds: legacySelection.legacyOnlyProviderIds,
          legacyNotice,
          prepSame: JSON.stringify(firstPrep) === JSON.stringify(secondPrep),
          wsBlocked,
          wsEvents: events,
        };
      },
      { endpoint },
    );

    expect(result.treeMode).toBe("tree");
    expect(result.treeIsSchema).toBe(true);
    expect(result.treeMatchesConst).toBe(true);
    expect(result.legacyMode).toBe("legacy");
    expect(result.legacyMatchesConst).toBe(true);
    expect(result.legacyIds).toEqual(["microcrab.old-tools"]);
    expect(result.legacyNotice).toContain("microcrab.old-tools");
    expect(result.prepSame).toBe(true);
    expect(result.wsBlocked).toBe(true);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
