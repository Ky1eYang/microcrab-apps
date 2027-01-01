import { createServer, type ServerResponse } from "node:http";
import { expect, test } from "@playwright/test";
import { readBuiltPlugin } from "./plugin-bundle-fixture";

test.setTimeout(60_000);

test("dual-export mcp-bridge tree enforces exact cold wire counts, SSE early reply, outcomes, and cancel", async ({
  page,
}) => {
  const mcpBytes = readBuiltPlugin("mcp-bridge");
  const methods: string[] = [];
  const recorded: {
    method: string;
    id?: string;
    sessionId?: string;
    protocolVersion?: string;
  }[] = [];
  const heldSse: ServerResponse[] = [];
  let mode: "normal" | "sse-hold" | "is-error" | "huge" = "normal";
  let allowedOrigin = "*";

  const server = createServer((req, res) => {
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
    req.on("data", (chunk) => {
      body += String(chunk);
    });
    req.on("end", () => {
      const rpc = JSON.parse(body) as { id?: string; method: string; params?: any };
      methods.push(rpc.method);
      recorded.push({
        method: rpc.method,
        id: rpc.id,
        sessionId: req.headers["mcp-session-id"] as string | undefined,
        protocolVersion: req.headers["mcp-protocol-version"] as string | undefined,
      });
      const headers: Record<string, string> = {
        "content-type": "application/json",
        "mcp-session-id": "tree-mcp-session",
      };
      if (
        rpc.method === "notifications/initialized" ||
        rpc.method === "notifications/cancelled"
      ) {
        res.writeHead(204, headers).end();
        return;
      }
      let result: unknown;
      if (rpc.method === "initialize") {
        result = {
          protocolVersion: "2025-11-25",
          capabilities: {},
          serverInfo: { name: "tree-test", version: "1.0" },
        };
      } else if (rpc.method === "tools/list") {
        result = {
          tools: [
            {
              name: "search",
              description: "Search docs",
              inputSchema: {
                type: "object",
                required: ["q"],
                properties: { q: { type: "string" } },
              },
              outputSchema: {
                type: "object",
                properties: { hits: { type: "integer" } },
              },
              annotations: { readOnlyHint: true },
            },
          ],
        };
      } else if (rpc.method === "tools/call") {
        if (mode === "is-error") {
          result = {
            isError: true,
            content: [{ type: "text", text: "remote failure detail" }],
          };
        } else if (mode === "huge") {
          result = {
            content: [{ type: "text", text: "x".repeat(62 * 1024) }],
          };
        } else if (mode === "sse-hold") {
          // Hold upstream SSE open after delivering the matching RPC reply.
          res.writeHead(200, {
            "content-type": "text/event-stream",
            "mcp-session-id": "tree-mcp-session",
            "cache-control": "no-cache",
          });
          heldSse.push(res);
          const payload = JSON.stringify({
            jsonrpc: "2.0",
            id: rpc.id,
            result: {
              content: [{ type: "text", text: "sse-early" }],
              structuredContent: { hits: 3 },
            },
          });
          res.write(`data: ${payload}\n\n`);
          return;
        } else {
          result = {
            content: [{ type: "text", text: `ok:${rpc.params?.arguments?.q ?? ""}` }],
          };
        }
      }
      res
        .writeHead(200, headers)
        .end(JSON.stringify({ jsonrpc: "2.0", id: rpc.id, result }));
    });
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string")
    throw new Error("Expected TCP address");
  const endpoint = `http://127.0.0.1:${address.port}/mcp`;

  try {
    await page.route("**/plugins/current.json", (route) =>
      route.fulfill({ json: { version: 1, plugins: [] } }),
    );
    await page.route("**/plugins/mcp-bridge-tree.wasm", (route) =>
      route.fulfill({
        contentType: "application/wasm",
        body: mcpBytes,
        headers: { "cache-control": "no-store" },
      }),
    );
    await page.goto("/tests/fixtures/plugin-network.html");
    allowedOrigin = new URL(page.url()).origin;

    const runStep = async (
      action:
        | "init"
        | "list-root"
        | "list-svc"
        | "describe"
        | "call"
        | "call-cancel-prep"
        | "legacy-list"
        | "dispose",
      payload: Record<string, unknown> = {},
    ) => {
      return await page.evaluate(
        async ({ action, payload, endpoint }) => {
          const state = ((window as any).__mcpTreeState ??= {});
          const { inspectComponent } = await import("/src/plugins/component.ts");
          const { PluginRegistry } = await import("/src/plugins/registry.ts");
          const { PluginResources } = await import("/src/plugins/resources.ts");
          const makeInv = (id: string) => ({
            invocation_id: id,
            session_id: "sess-mcp",
            parent_session_id: "sess-mcp",
            call_id: `call-${id}`,
            catalog_digest: "cat-mcp",
            epoch: 1,
            turn_id: 1,
            round_id: 1,
            deadline_ms: Date.now() + 15000,
          });
          if (action === "init") {
            const bytes = new Uint8Array(
              await (await fetch("/plugins/mcp-bridge-tree.wasm")).arrayBuffer(),
            );
            const insp = await inspectComponent(bytes);
            const ownerId = `mcp-tree-${crypto.randomUUID()}`;
            const registry = new PluginRegistry({
              serverOrigin: location.origin,
              ownerId,
            });
            await registry.initialize();
            const installed = await registry.importPlugin(bytes, {
              enabledByDefault: true,
            });
            const resources = new PluginResources(
              location.origin,
              ownerId,
              installed.manifest.id,
              installed.artifact!,
            );
            resources.configure({ id: "github", endpoint, enabled: true }, true);
            await registry.setSession("sess-mcp");
            state.registry = registry;
            state.pid = installed.manifest.id;
            state.artifact = installed.artifact;
            return {
              abi: insp.abi,
              providesLegacyTools: insp.providesLegacyTools,
              providesToolTree: insp.providesToolTree,
              version: installed.manifest.version,
              legacyInventory: registry.toolInventory().map((x: any) => x.id),
            };
          }
          const { registry, pid, artifact } = state;
          if (action === "list-root") {
            const pageRes = await registry.toolTreeBrowse(
              pid,
              { at: [], limit: 20 },
              makeInv(`root-${crypto.randomUUID()}`),
              new AbortController().signal,
            );
            return pageRes;
          }
          if (action === "list-svc") {
            return await registry.toolTreeBrowse(
              pid,
              { at: ["github"], limit: 20 },
              makeInv(`svc-${crypto.randomUUID()}`),
              new AbortController().signal,
            );
          }
          if (action === "describe") {
            const desc = await registry.toolTreeDescribe(
              pid,
              ["github", "search"],
              makeInv(`desc-${crypto.randomUUID()}`),
              new AbortController().signal,
            );
            return {
              description: desc.description,
              hasOutputSchema: Boolean(desc.outputSchemaJson),
              hintsJson: desc.hintsJson,
              keyHex: Array.from(desc.privateTarget.key)
                .map((b: unknown) => (b as number).toString(16).padStart(2, "0"))
                .join(""),
              resources: desc.privateTarget.resources,
            };
          }
          if (action === "call") {
            const id = `call-${crypto.randomUUID()}`;
            await registry.toolTreePrepare(
              pid,
              ["github", "search"],
              makeInv(id),
              new AbortController().signal,
            );
            try {
              const out = await registry.toolTreeExecute(pid, id, {
                at: ["github", "search"],
                argumentsJson: JSON.stringify({ q: payload.q ?? "MicroCrab" }),
              });
              return { ok: true, out: JSON.parse(out) };
            } catch (e: any) {
              return {
                ok: false,
                name: e?.name,
                message: e?.message,
                failure: e?.failure,
              };
            }
          }
          if (action === "call-cancel-prep") {
            const id = `cancel-${crypto.randomUUID()}`;
            const ctrl = new AbortController();
            await registry.toolTreePrepare(
              pid,
              ["github", "search"],
              makeInv(id),
              ctrl.signal,
            );
            ctrl.abort();
            await new Promise((r) => setTimeout(r, 80));
            try {
              await registry.toolTreeExecute(pid, id, {
                at: ["github", "search"],
                argumentsJson: JSON.stringify({ q: "should-not-run" }),
              });
              return { blocked: false };
            } catch (e: any) {
              return { blocked: true, error: String(e) };
            }
          }
          if (action === "legacy-list") {
            return await registry.executeTool(
              { plugin: pid, action: "list", artifact },
              makeInv(`legacy-${crypto.randomUUID()}`),
              new AbortController().signal,
            );
          }
          if (action === "dispose") {
            registry.dispose();
            return true;
          }
          return null;
        },
        { action, payload, endpoint },
      );
    };

    const info = await runStep("init");
    expect(info.abi).toBe("0.4.1");
    expect(info.providesLegacyTools).toBe(true);
    expect(info.providesToolTree).toBe(true);
    expect(info.version).toBe("0.4.2");
    expect(info.legacyInventory).toContain("microcrab.mcp-bridge");

    // 1. Cold uncached journey: 0 + 3 + 3 + (3 + 1) HTTP requests.
    const rootPage = await runStep("list-root");
    expect(rootPage.entries).toEqual([
      { segment: "github", kind: "directory", summary: "MCP service" },
    ]);
    expect(methods.length).toBe(0);

    const svcPage = await runStep("list-svc");
    expect(svcPage.entries).toEqual([
      { segment: "search", kind: "tool", summary: "Search docs" },
    ]);
    expect(methods).toEqual([
      "initialize",
      "notifications/initialized",
      "tools/list",
    ]);

    methods.length = 0;
    const desc = await runStep("describe");
    expect(desc.description).toBe("Search docs");
    expect(desc.hasOutputSchema).toBe(true);
    expect(JSON.parse(desc.hintsJson)).toEqual({ readOnlyHint: true });
    expect(desc.resources.length).toBe(1);
    expect(desc.resources[0].id).toBe("github");
    expect(methods).toEqual([
      "initialize",
      "notifications/initialized",
      "tools/list",
    ]);

    methods.length = 0;
    recorded.length = 0;
    const callOk = await runStep("call", { q: "MicroCrab" });
    expect(callOk).toEqual({
      ok: true,
      out: { content: [{ type: "text", text: "ok:MicroCrab" }] },
    });
    expect(methods).toEqual([
      "initialize",
      "notifications/initialized",
      "tools/list",
      "tools/call",
    ]);
    // Verify negotiated session/version and distinct RPC IDs across the 4-request chain.
    expect(recorded[1]?.sessionId).toBe("tree-mcp-session");
    expect(recorded[1]?.protocolVersion).toBe("2025-11-25");
    expect(recorded[2]?.sessionId).toBe("tree-mcp-session");
    expect(recorded[3]?.sessionId).toBe("tree-mcp-session");
    expect(recorded[3]?.protocolVersion).toBe("2025-11-25");
    const callIds = new Set(recorded.filter((r) => r.id).map((r) => r.id));
    expect(callIds.size).toBe(3);

    // 2. SSE early reply stops promptly without waiting for upstream EOF.
    mode = "sse-hold";
    methods.length = 0;
    const sseOk = await runStep("call", { q: "sse" });
    expect(sseOk.ok).toBe(true);
    expect(sseOk.out.structuredContent).toEqual({ hits: 3 });
    expect(heldSse.length).toBe(1);
    await expect
      .poll(() => heldSse[0]!.destroyed || heldSse[0]!.closed)
      .toBe(true);

    // 3. isError: true -> failed(outcome=failed).
    mode = "is-error";
    const errRes = await runStep("call", { q: "err" });
    expect(errRes.ok).toBe(false);
    expect(errRes.failure.code).toBe("tool_error");
    expect(errRes.failure.outcome).toBe("failed");
    expect(errRes.failure.message).toBe("remote failure detail");

    // 4. >60 KiB output -> failed(outcome=succeeded).
    mode = "huge";
    const hugeRes = await runStep("call", { q: "big" });
    expect(hugeRes.ok).toBe(false);
    expect(hugeRes.failure.code).toBe("output_too_large");
    expect(hugeRes.failure.outcome).toBe("succeeded");

    // 5. Cancel between prepare and execute -> 0 tools/call and 0 bogus notifications/cancelled.
    mode = "normal";
    methods.length = 0;
    const cancelled = await runStep("call-cancel-prep");
    expect(cancelled.blocked).toBe(true);
    expect(methods).not.toContain("tools/call");
    expect(methods).not.toContain("notifications/cancelled");

    // 6. Legacy start-tool list still works on the same dual-export Component.
    const legacy = await runStep("legacy-list");
    expect(legacy.servers.length).toBe(1);
    expect(legacy.servers[0].id).toBe("github");

    await runStep("dispose");
  } finally {
    for (const res of heldSse) {
      if (!res.writableEnded) res.end();
    }
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
