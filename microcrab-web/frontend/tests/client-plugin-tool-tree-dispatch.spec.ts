import { createServer, type ServerResponse } from "node:http";
import { expect, test } from "@playwright/test";
import { readBuiltPlugin } from "./plugin-bundle-fixture";

test.setTimeout(60_000);

test("tool-tree path codec, request parser, and UTF-16-safe error serializer enforce exact contract", async ({
  page,
}) => {
  await page.goto("/tests/fixtures/plugin-network.html");
  const result = await page.evaluate(async () => {
    const {
      encodeTreePath,
      parseAbsoluteTreePath,
      parseTreeToolRequest,
      serializeToolTreeError,
    } = await import("/src/plugins/tool-tree-path.ts");
    const { PLUGIN_META_TOOL_DEFINITION, PLUGIN_TREE_TOOL_DEFINITION, supportsShortPluginArtifacts, isTreePluginToolSchema } =
      await import("/src/plugins/tool-hub.ts");

    const expectThrows = (fn: () => unknown): string => {
      try {
        fn();
        throw new Error("Expected throw");
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        if (msg === "Expected throw") throw e;
        return msg;
      }
    };

    // Valid canonical paths
    const root = parseAbsoluteTreePath("/");
    const dir = parseAbsoluteTreePath("/microcrab.mcp-bridge/github/");
    const leaf = parseAbsoluteTreePath("/microcrab.mcp-bridge/github/search");
    const slashData = parseAbsoluteTreePath("/microcrab.mcp-bridge/svc/a%2Fb");
    const dots = parseAbsoluteTreePath("/microcrab.mcp-bridge/svc/%2E/%2E%2E/tool%20v1");
    const nfc = encodeTreePath("microcrab.p", ["caf\u00e9"], false);
    const nfd = encodeTreePath("microcrab.p", ["cafe\u0301"], false);

    // Invalid paths
    const badPaths = [
      "",
      "relative/tool",
      "//",
      "/microcrab.p//tool",
      "/microcrab.p/a%2fb", // lowercase hex
      "/microcrab.p/a%2", // truncated escape
      "/microcrab.p/./tool", // raw .
      "/microcrab.p/../tool", // raw ..
      "/microcrab.p/a%61", // over-encoded unreserved ASCII
      "/microcrab.p/has space", // unencoded space
      "/microcrab.p/caf\u00e9", // unencoded Unicode
      "/microcrab.p/bad\u0007ctrl", // control char
      `/microcrab.p/${Array.from({ length: 17 }, (_, i) => `d${i}`).join("/")}`, // depth > 16
      `/microcrab.p/${"a".repeat(513)}`, // segment > 512 bytes
      `/microcrab.p/${Array.from({ length: 9 }, () => "b".repeat(500)).join("/")}`, // path > 4 KiB
    ].map((p) => ({ p, err: JSON.parse(expectThrows(() => parseAbsoluteTreePath(p))).code }));

    // Request validation
    const callWithNulls = parseTreeToolRequest({
      action: "call",
      path: "/microcrab.p/s/t",
      arguments: { keep: null, nested: { arr: [1, null, true] } },
    });
    const listDefault = parseTreeToolRequest({ action: "list", path: "/" });
    const badRequests = [
      { action: "list", path: "/microcrab.p/s/t" }, // leaf for list
      { action: "describe", path: "/microcrab.p/s/" }, // dir for describe
      { action: "call", path: "/microcrab.p/s/" }, // dir for call
      { action: "call", path: "/microcrab.p/s/t" }, // missing arguments
      { action: "call", path: "/microcrab.p/s/t", arguments: [] }, // array arguments
      { action: "call", path: "/microcrab.p/s/t", arguments: {}, cursor: "c" }, // cursor on call
      { action: "list", path: "/", limit: 33 }, // limit > 32
      { action: "list", path: "/", limit: 0 }, // limit < 1
      { action: "list", path: "/", arguments: {} }, // arguments on list
      { action: "describe", path: "/microcrab.p/s/t", arguments: {} }, // arguments on describe
      { action: "list", path: "/", cursor: null }, // explicit top-level null
      { action: "list", path: "/", plugin: "microcrab.p" }, // forbidden legacy field
      { action: "call", path: "/microcrab.p/s/t", arguments: {}, artifact: "0123456789abcdef" },
      { action: "call", path: "/microcrab.p/s/t", arguments: {}, pin: "0123456789abcdef" },
      { action: "call", path: "/microcrab.p/s/t", arguments: {}, server: "s", tool: "t", schema_pin: "x", config_pin: "y" },
    ].map((req) => JSON.parse(expectThrows(() => parseTreeToolRequest(req))).code);

    // UTF-16 surrogate-safe bounded error serialization
    const hugeDetail = 'quote"\\'.repeat(100) + "🚀".repeat(2500);
    const serialized = serializeToolTreeError({
      code: "upstream_failed",
      path: "/microcrab.mcp-bridge/svc/tool",
      outcome: "failed",
      cause: "Remote tool returned an error",
      next_action: "Inspect detail and adjust arguments.",
      detail: hugeDetail,
    });
    const parsedErr = JSON.parse(serialized);
    let hasLoneSurrogate = false;
    for (let i = 0; i < serialized.length; i++) {
      const c = serialized.charCodeAt(i);
      if (c >= 0xd800 && c <= 0xdbff) {
        const next = serialized.charCodeAt(i + 1);
        if (i + 1 >= serialized.length || next < 0xdc00 || next > 0xdfff)
          hasLoneSurrogate = true;
        else i++;
      } else if (c >= 0xdc00 && c <= 0xdfff) {
        hasLoneSurrogate = true;
      }
    }

    return {
      root,
      dir,
      leaf,
      slashData,
      dots,
      nfcDiffersNfd: nfc !== nfd,
      badPaths,
      callWithNulls,
      listDefault,
      badRequests,
      serializedLen: serialized.length,
      parsedErrCode: parsedErr.code,
      parsedErrOutcome: parsedErr.outcome,
      hasLoneSurrogate,
      shortLegacy: supportsShortPluginArtifacts(PLUGIN_META_TOOL_DEFINITION.parameters),
      shortTree: supportsShortPluginArtifacts(PLUGIN_TREE_TOOL_DEFINITION.parameters),
      isTreeNew: isTreePluginToolSchema(PLUGIN_TREE_TOOL_DEFINITION.parameters),
      isTreeLegacy: isTreePluginToolSchema(PLUGIN_META_TOOL_DEFINITION.parameters),
      shortUnknown: supportsShortPluginArtifacts({ type: "object", properties: {} }),
    };
  });

  expect(result.root).toEqual({
    canonical: "/",
    isDirectory: true,
    pluginId: null,
    relativeSegments: [],
  });
  expect(result.dir.relativeSegments).toEqual(["github"]);
  expect(result.leaf.relativeSegments).toEqual(["github", "search"]);
  expect(result.slashData.relativeSegments).toEqual(["svc", "a/b"]);
  expect(result.dots.relativeSegments).toEqual(["svc", ".", "..", "tool v1"]);
  expect(result.nfcDiffersNfd).toBe(true);
  expect(result.badPaths.every((x) => x.err === "invalid_path")).toBe(true);
  expect(result.callWithNulls).toEqual({
    action: "call",
    path: {
      canonical: "/microcrab.p/s/t",
      isDirectory: false,
      pluginId: "microcrab.p",
      relativeSegments: ["s", "t"],
    },
    arguments: { keep: null, nested: { arr: [1, null, true] } },
  });
  expect(result.listDefault).toMatchObject({ action: "list", limit: 20 });
  expect(result.badRequests.slice(0, 3)).toEqual([
    "kind_mismatch",
    "kind_mismatch",
    "kind_mismatch",
  ]);
  expect(result.badRequests.slice(3).every((c) => c === "invalid_request")).toBe(
    true,
  );
  expect(result.serializedLen).toBeLessThanOrEqual(4000);
  expect(result.parsedErrCode).toBe("upstream_failed");
  expect(result.parsedErrOutcome).toBe("failed");
  expect(result.hasLoneSurrogate).toBe(false);
  expect(result.shortLegacy).toBe(true);
  expect(result.shortTree).toBe(true);
  expect(result.isTreeNew).toBe(true);
  expect(result.isTreeLegacy).toBe(false);
  expect(result.shortUnknown).toBe(false);
});

test("binding state machine enforces ordering, conflict invalidation, late failure isolation, cursors, and eviction", async ({
  page,
}) => {
  await page.goto("/tests/fixtures/plugin-network.html");
  const out = await page.evaluate(async () => {
    const { ToolTreeBindingState } = await import(
      "/src/plugins/registry/tool-tree-bindings.ts"
    );
    const state = new ToolTreeBindingState();
    const scope = {
      serverOrigin: "http://127.0.0.1:8080",
      ownerId: "owner-1",
      sessionId: "sess-1",
      parentSessionId: "sess-1",
      leaseId: "lease-1",
      leaseGeneration: 1,
      catalogDigest: "cat-1",
      epoch: 1,
      historyGeneration: 1,
    };
    const makeId = (inv: string, turn: number, round: number) => ({
      invocation_id: inv,
      session_id: "sess-1",
      parent_session_id: "sess-1",
      call_id: `call-${inv}`,
      catalog_digest: "cat-1",
      epoch: 1,
      turn_id: turn,
      round_id: round,
      history_anchor: "h1",
      deadline_ms: Date.now() + 10000,
      artifact: "a".repeat(64),
      generation: 1,
      history_generation: 1,
    });
    const cand = (digest: string, rev = "rev-1", resId = "svc-a") => ({
      pluginId: "microcrab.p",
      artifact: "a".repeat(64),
      abi: "0.4.1" as const,
      workerGeneration: 1,
      privateTargetKeyHex: "0102",
      resources: [{ id: resId, revision: rev }],
      descriptorDigest: digest,
    });
    const lease = { leaseId: "lease-1", leaseGeneration: 1 };
    const okGuards = () => true;

    // 1. Same-round sibling describe + call fails closed; later round succeeds after settle.
    const path = "/microcrab.p/svc-a/t";
    state.beginDescribe(scope, path, "microcrab.p", makeId("d1", 1, 1), {
      turn_id: 1,
      round_id: 1,
    });
    state.completeDescribe("d1", cand("dig-A"), okGuards);
    const sameRoundBeforeSettle = state.captureBindingForCall(
      scope,
      path,
      { turn_id: 1, round_id: 1 },
      okGuards,
    );
    state.settleInvocation(
      { ...makeId("d1", 1, 1), status: "completed", error: null },
      lease,
      okGuards,
    );
    // Duplicate settlement is idempotent
    state.settleInvocation(
      { ...makeId("d1", 1, 1), status: "completed", error: null },
      lease,
      okGuards,
    );
    const sameRoundAfterSettle = state.captureBindingForCall(
      scope,
      path,
      { turn_id: 1, round_id: 1 },
      okGuards,
    );
    const laterRound = state.captureBindingForCall(
      scope,
      path,
      { turn_id: 1, round_id: 2 },
      okGuards,
    );
    if (!laterRound.ok) throw new Error("expected laterRound capture ok");
    const capA = laterRound.captured;

    // 2. Establish B in round 3; late A invalidation must NOT erase B.
    state.beginDescribe(scope, path, "microcrab.p", makeId("dB", 1, 3), {
      turn_id: 1,
      round_id: 3,
    });
    const compB = state.completeDescribe("dB", cand("dig-B", "rev-2"), okGuards);
    state.settleInvocation(
      { ...makeId("dB", 1, 3), status: "completed" },
      lease,
      okGuards,
    );
    const lateEraseA = state.invalidateBindingIfExact(
      capA.binding.scopeKey,
      path,
      capA.binding,
      capA.invalidationCounter,
    );
    capA.release();
    const afterLateA = state.captureBindingForCall(
      scope,
      path,
      { turn_id: 1, round_id: 4 },
      okGuards,
    );
    if (!afterLateA.ok) throw new Error("B should still be active");
    const bDigest = afterLateA.captured.binding.descriptorDigest;
    afterLateA.captured.release();

    // 3. Equal-position conflicting describes invalidate path and wait until all peers settle.
    state.beginDescribe(scope, path, "microcrab.p", makeId("dc1", 2, 1), {
      turn_id: 2,
      round_id: 1,
    });
    state.beginDescribe(scope, path, "microcrab.p", makeId("dc2", 2, 1), {
      turn_id: 2,
      round_id: 1,
    });
    state.completeDescribe("dc1", cand("dig-C1", "rev-2"), okGuards);
    state.settleInvocation(
      { ...makeId("dc1", 2, 1), status: "completed" },
      lease,
      okGuards,
    );
    // dc2 still in-flight -> dc1 must NOT have promoted yet!
    const whilePeerPending = state.captureBindingForCall(
      scope,
      path,
      { turn_id: 2, round_id: 2 },
      okGuards,
    );
    state.completeDescribe("dc2", cand("dig-C2", "rev-2"), okGuards);
    state.settleInvocation(
      { ...makeId("dc2", 2, 1), status: "completed" },
      lease,
      okGuards,
    );
    const afterConflict = state.captureBindingForCall(
      scope,
      path,
      { turn_id: 2, round_id: 2 },
      okGuards,
    );

    // 4. Equal-position identical describes coalesce and promote once both settle.
    const cPath = "/microcrab.p/svc-a/coal";
    state.beginDescribe(scope, cPath, "microcrab.p", makeId("co1", 3, 1), {
      turn_id: 3,
      round_id: 1,
    });
    state.beginDescribe(scope, cPath, "microcrab.p", makeId("co2", 3, 1), {
      turn_id: 3,
      round_id: 1,
    });
    state.completeDescribe("co1", cand("dig-coal", "rev-2"), okGuards);
    state.completeDescribe("co2", cand("dig-coal", "rev-2"), okGuards);
    state.settleInvocation(
      { ...makeId("co1", 3, 1), status: "completed" },
      lease,
      okGuards,
    );
    const beforeCo2 = state.captureBindingForCall(
      scope,
      cPath,
      { turn_id: 3, round_id: 2 },
      okGuards,
    );
    state.settleInvocation(
      { ...makeId("co2", 3, 1), status: "completed" },
      lease,
      okGuards,
    );
    const afterCo2 = state.captureBindingForCall(
      scope,
      cPath,
      { turn_id: 3, round_id: 2 },
      okGuards,
    );
    if (afterCo2.ok) afterCo2.captured.release();

    // 5. Rejected describe settlement never promotes.
    const rPath = "/microcrab.p/svc-a/rej";
    state.beginDescribe(scope, rPath, "microcrab.p", makeId("dr1", 4, 1), {
      turn_id: 4,
      round_id: 1,
    });
    state.completeDescribe("dr1", cand("dig-rej", "rev-2"), okGuards);
    state.settleInvocation(
      { ...makeId("dr1", 4, 1), status: "cancelled", error: "cancelled" },
      lease,
      okGuards,
    );
    const afterRej = state.captureBindingForCall(
      scope,
      rPath,
      { turn_id: 4, round_id: 2 },
      okGuards,
    );

    // 6. Selective resource invalidation retires svc-a only, preserves svc-b.
    const a2Path = "/microcrab.p/svc-b/other";
    state.beginDescribe(scope, a2Path, "microcrab.p", makeId("da2", 5, 1), {
      turn_id: 5,
      round_id: 1,
    });
    state.completeDescribe("da2", cand("dig-a2", "rev-b", "svc-b"), okGuards);
    state.settleInvocation(
      { ...makeId("da2", 5, 1), status: "completed" },
      lease,
      okGuards,
    );
    state.invalidateProvider("microcrab.p", "svc-a");
    const coalAfterSvcA = state.captureBindingForCall(
      scope,
      cPath,
      { turn_id: 5, round_id: 2 },
      okGuards,
    );
    const a2AfterSvcA = state.captureBindingForCall(
      scope,
      a2Path,
      { turn_id: 5, round_id: 2 },
      okGuards,
    );
    if (a2AfterSvcA.ok) a2AfterSvcA.captured.release();

    // 7. Cursor FIFO eviction (>256) and single-use check
    const curTokens: string[] = [];
    for (let i = 0; i < 258; i++) {
      curTokens.push(
        state.issueCursor("microcrab.p", {
          kind: "provider",
          scopeKey: capA.binding.scopeKey,
          canonicalPath: "/microcrab.p/",
          pluginId: "microcrab.p",
          artifact: "a".repeat(64),
          workerGeneration: 1,
          providerInvalidation: state.getProviderInvalidation("microcrab.p"),
          bufferedEntries: [],
          seenKinds: new Map(),
        }),
      );
    }
    const oldestEvicted =
      state.takeCursor(curTokens[0], capA.binding.scopeKey, "/microcrab.p/", {
        pluginId: "microcrab.p",
        artifact: "a".repeat(64),
        workerGeneration: 1,
      }) === null;
    const newestFirstUse =
      state.takeCursor(curTokens[257], capA.binding.scopeKey, "/microcrab.p/", {
        pluginId: "microcrab.p",
        artifact: "a".repeat(64),
        workerGeneration: 1,
      }) !== null;
    const newestSecondUse =
      state.takeCursor(curTokens[257], capA.binding.scopeKey, "/microcrab.p/", {
        pluginId: "microcrab.p",
        artifact: "a".repeat(64),
        workerGeneration: 1,
      }) === null;

    // 8. Active binding cap eviction (>256) never evicts an in-flight running op.
    const evPath0 = "/microcrab.p/ev/t0";
    state.beginDescribe(scope, evPath0, "microcrab.p", makeId("ev-0", 6, 1), {
      turn_id: 6,
      round_id: 1,
    });
    state.completeDescribe("ev-0", cand("dig-0", "rev-b", "svc-b"), okGuards);
    state.settleInvocation(
      { ...makeId("ev-0", 6, 1), status: "completed" },
      lease,
      okGuards,
    );
    const held0 = state.captureBindingForCall(
      scope,
      evPath0,
      { turn_id: 6, round_id: 2 },
      okGuards,
    );
    if (!held0.ok) throw new Error("expected held0");
    for (let i = 1; i <= 260; i++) {
      const p = `/microcrab.p/ev/t${i}`;
      state.beginDescribe(scope, p, "microcrab.p", makeId(`ev-${i}`, 6, 1), {
        turn_id: 6,
        round_id: 1,
      });
      state.completeDescribe(`ev-${i}`, cand(`dig-${i}`, "rev-b", "svc-b"), okGuards);
      state.settleInvocation(
        { ...makeId(`ev-${i}`, 6, 1), status: "completed" },
        lease,
        okGuards,
      );
    }
    const stillHeldCount = state.activeBindingCount("microcrab.p");
    const held0StillThere = state.captureBindingForCall(
      scope,
      evPath0,
      { turn_id: 6, round_id: 3 },
      okGuards,
    );
    if (held0StillThere.ok) held0StillThere.captured.release();
    held0.captured.release();
    const afterReleaseCount = state.activeBindingCount("microcrab.p");

    // 9. Lease mismatch retires scope
    state.retireForLeaseChange({
      role: "executor",
      leaseId: "lease-2",
      leaseGeneration: 2,
      sessionId: "sess-1",
      catalogDigest: "cat-1",
    });
    const afterLeaseChangeCount = state.activeBindingCount("microcrab.p");

    return {
      sameRoundBeforeSettleOk: sameRoundBeforeSettle.ok,
      sameRoundAfterSettleOk: sameRoundAfterSettle.ok,
      compBReplaced: compB.replaced,
      lateEraseA,
      bDigest,
      whilePeerPendingOk: whilePeerPending.ok,
      afterConflictOk: afterConflict.ok,
      beforeCo2Ok: beforeCo2.ok,
      afterCo2Ok: afterCo2.ok,
      afterRejOk: afterRej.ok,
      coalAfterSvcAOk: coalAfterSvcA.ok,
      a2AfterSvcAOk: a2AfterSvcA.ok,
      oldestEvicted,
      newestFirstUse,
      newestSecondUse,
      held0StillThereOk: held0StillThere.ok,
      stillHeldCount,
      afterReleaseCount,
      afterLeaseChangeCount,
    };
  });

  expect(out.sameRoundBeforeSettleOk).toBe(false);
  expect(out.sameRoundAfterSettleOk).toBe(false);
  expect(out.compBReplaced).toBe(true);
  expect(out.lateEraseA).toBe(false);
  expect(out.bDigest).toBe("dig-B");
  expect(out.whilePeerPendingOk).toBe(false);
  expect(out.afterConflictOk).toBe(false);
  expect(out.beforeCo2Ok).toBe(false);
  expect(out.afterCo2Ok).toBe(true);
  expect(out.afterRejOk).toBe(false);
  expect(out.coalAfterSvcAOk).toBe(false);
  expect(out.a2AfterSvcAOk).toBe(true);
  expect(out.oldestEvicted).toBe(true);
  expect(out.newestFirstUse).toBe(true);
  expect(out.newestSecondUse).toBe(true);
  expect(out.held0StillThereOk).toBe(true);
  expect(out.stillHeldCount).toBe(256);
  expect(out.afterReleaseCount).toBe(256);
  expect(out.afterLeaseChangeCount).toBe(0);
});

test("end-to-end tool-tree dispatch with real Workers, mcp-bridge 0.4.2, local provider, retained 0.4.0, and ClientToolController", async ({
  page,
}) => {
  const mcpBytes = readBuiltPlugin("mcp-bridge");
  const localBytes = readBuiltPlugin("local-tool-tree");
  const viBytes = readBuiltPlugin("variables-injector");

  let allowedOrigin = "*";
  const callsA: string[] = [];
  const callsB: string[] = [];
  const businessA: string[] = [];
  const businessB: string[] = [];
  let descA = "Search docs v1";
  let modeA: "normal" | "is-error" | "huge" = "normal";

  const makeMcpServer = (
    calls: string[],
    business: string[],
    getDesc: () => string,
    getMode: () => "normal" | "is-error" | "huge",
    sessionId: string,
  ) =>
    createServer((req, res: ServerResponse) => {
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
        calls.push(rpc.method);
        const headers: Record<string, string> = {
          "content-type": "application/json",
          "mcp-session-id": sessionId,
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
            serverInfo: { name: sessionId, version: "1.0" },
          };
        } else if (rpc.method === "tools/list") {
          result = {
            tools: [
              {
                name: "search",
                description: getDesc(),
                inputSchema: {
                  type: "object",
                  required: ["q"],
                  properties: { q: { type: "string" } },
                },
              },
            ],
          };
        } else if (rpc.method === "tools/call") {
          business.push(String(rpc.params?.arguments?.q ?? ""));
          const mode = getMode();
          if (mode === "is-error") {
            result = {
              isError: true,
              content: [{ type: "text", text: "remote failure detail" }],
            };
          } else if (mode === "huge") {
            result = {
              content: [{ type: "text", text: "x".repeat(62 * 1024) }],
            };
          } else {
            result = {
              content: [
                {
                  type: "text",
                  text: `${sessionId}:${rpc.params?.arguments?.q ?? ""}`,
                },
              ],
            };
          }
        }
        res
          .writeHead(200, headers)
          .end(JSON.stringify({ jsonrpc: "2.0", id: rpc.id, result }));
      });
    });

  const serverA = makeMcpServer(callsA, businessA, () => descA, () => modeA, "svc-a");
  const serverB = makeMcpServer(callsB, businessB, () => "Search B", () => "normal", "svc-b");
  await Promise.all([
    new Promise<void>((resolve) => serverA.listen(0, "127.0.0.1", resolve)),
    new Promise<void>((resolve) => serverB.listen(0, "127.0.0.1", resolve)),
  ]);
  const addrA = serverA.address();
  const addrB = serverB.address();
  if (!addrA || typeof addrA === "string" || !addrB || typeof addrB === "string")
    throw new Error("Expected TCP addresses");
  const endpointA = `http://127.0.0.1:${addrA.port}/mcp`;
  const endpointB = `http://127.0.0.1:${addrB.port}/mcp`;

  try {
    await page.route("**/plugins/current.json", (route) =>
      route.fulfill({ json: { version: 1, plugins: [] } }),
    );
    for (const [name, body] of [
      ["mcp.wasm", mcpBytes],
      ["local.wasm", localBytes],
      ["vi.wasm", viBytes],
    ] as const) {
      await page.route(`**/plugins/${name}`, (route) =>
        route.fulfill({
          contentType: "application/wasm",
          body,
          headers: { "cache-control": "no-store" },
        }),
      );
    }
    await page.goto("/tests/fixtures/plugin-network.html");
    allowedOrigin = new URL(page.url()).origin;

    // 1. Initialize registry + real ClientToolController
    const setup = await page.evaluate(
      async ({ endpointA, endpointB }) => {
        const { PluginRegistry } = await import("/src/plugins/registry.ts");
        const { PluginResources } = await import("/src/plugins/resources.ts");
        const { PLUGIN_TREE_TOOL_DEFINITION } = await import("/src/plugins/tool-hub.ts");
        const { ClientToolController } = await import(
          "/src/client/client-tool-controller.ts"
        );
        const ownerId = `dispatch-e2e-${crypto.randomUUID()}`;
        const registry = new PluginRegistry({
          serverOrigin: location.origin,
          ownerId,
        });
        await registry.initialize();
        const mcpBytes = new Uint8Array(await (await fetch("/plugins/mcp.wasm")).arrayBuffer());
        const localBytes = new Uint8Array(await (await fetch("/plugins/local.wasm")).arrayBuffer());
        const viBytes = new Uint8Array(await (await fetch("/plugins/vi.wasm")).arrayBuffer());
        const mcp = await registry.importPlugin(mcpBytes, { enabledByDefault: true });
        await registry.importPlugin(localBytes, { enabledByDefault: true });
        await registry.importPlugin(viBytes, { enabledByDefault: true });

        const resources = new PluginResources(
          location.origin,
          ownerId,
          mcp.manifest.id,
          mcp.artifact!,
        );
        resources.configure({ id: "svc-a", endpoint: endpointA, enabled: true }, true);
        resources.configure({ id: "svc-b", endpoint: endpointB, enabled: true }, true);
        await registry.setSession("sess-e2e");

        const settledPayloads = new Map<string, { result?: unknown; error?: string }>();
        const api = {
          request: async (method: string, payload: any) => {
            if (method === "client_tools.bind") {
              return {
                role: "executor",
                lease_id: "lease-e2e",
                catalog_digest: "cat-tree",
                definitions: [PLUGIN_TREE_TOOL_DEFINITION],
                calls: [],
                pending: [],
              };
            }
            if (method === "client_tools.arguments") {
              const argsMap = (window as any).__e2eArgs as Map<string, unknown>;
              return {
                invocation_id: payload.invocation_id,
                arguments: argsMap.get(payload.invocation_id),
              };
            }
            if (method === "client_tools.result") {
              settledPayloads.set(payload.invocation_id, {
                result: payload.result,
                error: payload.error,
              });
              const callMap = (window as any).__e2eCalls as Map<string, any>;
              const orig = callMap.get(payload.invocation_id);
              return {
                ...orig,
                status: payload.error !== undefined ? "failed" : "completed",
                result: payload.result ?? null,
                error: payload.error ?? null,
              };
            }
            return {};
          },
        };
        const ctrl = new ClientToolController(
          api as any,
          () => {},
          () => {},
          async (name, args, signal, inv, meta) => {
            if (name !== "plugin") throw new Error("unexpected tool");
            return await registry.executeTreeTool(
              args,
              {
                invocation_id: inv.invocation_id,
                session_id: inv.session_id,
                parent_session_id: inv.parent_session_id,
                call_id: inv.call_id,
                catalog_digest: inv.catalog_digest,
                epoch: inv.epoch,
                turn_id: inv.turn_id,
                round_id: inv.round_id,
                history_anchor: inv.history_anchor,
                deadline_ms: inv.deadline_ms,
              },
              { leaseId: meta!.leaseId, leaseGeneration: meta!.leaseGeneration },
              signal,
            );
          },
          {
            onSettled: (call, lease) => registry.settleToolTreeInvocation(call, lease),
            onLeaseChange: (lease) => registry.syncToolTreeLease(lease),
          },
        );
        await ctrl.bind("sess-e2e", {
          catalog_digest: "cat-tree",
          definitions: [PLUGIN_TREE_TOOL_DEFINITION],
          calls: [],
        });

        const dispatch = async (
          id: string,
          args: unknown,
          turn: number,
          round: number,
          sessionId = "sess-e2e",
        ) => {
          const call = {
            invocation_id: id,
            parent_session_id: "sess-e2e",
            session_id: sessionId,
            call_id: `call-${id}`,
            tool: "plugin",
            arguments: args,
            epoch: 1,
            turn_id: turn,
            round_id: round,
            history_anchor: "h-e2e",
            catalog_digest: "cat-tree",
            status: "pending" as const,
            created_at_ms: Date.now(),
            deadline_ms: Date.now() + 15000,
          };
          (window as any).__e2eArgs.set(id, args);
          (window as any).__e2eCalls.set(id, call);
          ctrl.receive("client_tool.requested", call);
          const started = Date.now();
          while (!settledPayloads.has(id) && Date.now() - started < 15000) {
            await new Promise((r) => setTimeout(r, 20));
          }
          return settledPayloads.get(id)!;
        };

        (window as any).__e2eArgs = new Map();
        (window as any).__e2eCalls = new Map();
        (window as any).__e2e = { registry, resources, ctrl, dispatch, settledPayloads };

        const rootList = await dispatch("inv-root", { action: "list", path: "/" }, 1, 1);
        const mcpMount = await dispatch(
          "inv-mount",
          { action: "list", path: "/microcrab.mcp-bridge/" },
          1,
          2,
        );
        const localList = await dispatch(
          "inv-local-list",
          { action: "list", path: "/microcrab.test-local-tree/" },
          1,
          3,
        );
        const localDesc = await dispatch(
          "inv-local-desc",
          { action: "describe", path: "/microcrab.test-local-tree/upper" },
          1,
          4,
        );
        const localCall = await dispatch(
          "inv-local-call",
          {
            action: "call",
            path: "/microcrab.test-local-tree/upper",
            arguments: { text: "hello" },
          },
          1,
          5,
        );
        return { rootList, mcpMount, localList, localDesc, localCall };
      },
      { endpointA, endpointB },
    );

    // Root lists ONLY tool-tree providers (NOT variables-injector 0.4.0), 0 HTTP requests
    const rootPaths = (setup.rootList.result as any).entries.map((e: any) => e.path);
    expect(rootPaths).toEqual([
      "/microcrab.mcp-bridge/",
      "/microcrab.test-local-tree/",
    ]);
    const mountPaths = (setup.mcpMount.result as any).entries.map((e: any) => e.path);
    expect(mountPaths).toEqual([
      "/microcrab.mcp-bridge/svc-a/",
      "/microcrab.mcp-bridge/svc-b/",
    ]);
    expect(callsA).toEqual([]);
    expect(callsB).toEqual([]);
    expect((setup.localCall.result as any).status).toBe("succeeded");
    expect((setup.localCall.result as any).result).toEqual({ text: "HELLO" });

    // 2. Full MCP journey + same-round guard + repeated bound call
    const mcpJourney = await page.evaluate(async () => {
      const { dispatch } = (window as any).__e2e;
      const listA = await dispatch(
        "inv-list-a",
        { action: "list", path: "/microcrab.mcp-bridge/svc-a/" },
        2,
        1,
      );
      const descA = await dispatch(
        "inv-desc-a",
        { action: "describe", path: "/microcrab.mcp-bridge/svc-a/search" },
        2,
        2,
      );
      // Same-round call must fail closed (no earlier settled describe)
      const sameRound = await dispatch(
        "inv-same-round",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "blocked" },
        },
        2,
        2,
      );
      const call1 = await dispatch(
        "inv-call-1",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "first" },
        },
        2,
        3,
      );
      const call2 = await dispatch(
        "inv-call-2",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "second" },
        },
        2,
        4,
      );
      // Delegated session rejected
      const delegated = await dispatch(
        "inv-delegated",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "delegated" },
        },
        2,
        5,
        "child-sess",
      );
      return { listA, descA, sameRound, call1, call2, delegated };
    });

    expect((mcpJourney.listA.result as any).entries[0].path).toBe(
      "/microcrab.mcp-bridge/svc-a/search",
    );
    const descJson = JSON.stringify(mcpJourney.descA.result);
    expect(descJson).not.toContain("privateTarget");
    expect(descJson).not.toContain("config_pin");
    expect(descJson).not.toContain("schema_pin");
    expect(descJson).not.toContain("call_pin");
    expect(JSON.parse(mcpJourney.sameRound.error!)).toMatchObject({
      code: "description_required",
      outcome: "not_dispatched",
    });
    expect((mcpJourney.call1.result as any).status).toBe("succeeded");
    expect((mcpJourney.call2.result as any).status).toBe("succeeded");
    expect(JSON.parse(mcpJourney.delegated.error!)).toMatchObject({
      code: "scope_unavailable",
      outcome: "not_dispatched",
    });
    expect(businessA).toEqual(["first", "second"]);
    expect(callsB).toEqual([]);

    // 3. Upstream definition change without local notice -> prepare stops before execute!
    descA = "Search docs v2";
    const afterUpstreamChange = await page.evaluate(async () => {
      const { dispatch } = (window as any).__e2e;
      const staleCall = await dispatch(
        "inv-stale-call",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "must-not-run" },
        },
        3,
        1,
      );
      const freshDesc = await dispatch(
        "inv-fresh-desc",
        { action: "describe", path: "/microcrab.mcp-bridge/svc-a/search" },
        3,
        2,
      );
      const newCall = await dispatch(
        "inv-new-call",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "v2-ok" },
        },
        3,
        3,
      );
      return { staleCall, freshDesc, newCall };
    });
    expect(JSON.parse(afterUpstreamChange.staleCall.error!)).toMatchObject({
      code: "target_changed",
      outcome: "not_dispatched",
    });
    expect((afterUpstreamChange.freshDesc.result as any).description).toBe(
      "Search docs v2",
    );
    expect((afterUpstreamChange.newCall.result as any).status).toBe("succeeded");
    expect(businessA).toEqual(["first", "second", "v2-ok"]);

    // 4. Resource revision change on svc-a preserves svc-b binding without rediscovery
    const revIsolation = await page.evaluate(async () => {
      const { dispatch, registry, resources } = (window as any).__e2e;
      await dispatch(
        "inv-desc-b",
        { action: "describe", path: "/microcrab.mcp-bridge/svc-b/search" },
        4,
        1,
      );
      const settingsSurface = { surface_id: "settings-test", target: "setting-page" as const };
      registry.setSurfaceVisible("microcrab.mcp-bridge", settingsSurface, true);
      await registry.action(
        "microcrab.mcp-bridge",
        "save-config",
        {
          id: "svc-a",
          endpoint: (resources.list() as any[]).find((r) => r.id === "svc-a").endpoint,
          authorization: "",
          enabled: true,
        },
        settingsSurface,
      );
      // Wait for async resource-configure effect to commit on live instance.resources
      await new Promise((r) => setTimeout(r, 150));
      const callAStale = await dispatch(
        "inv-call-a-stale",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "blocked-by-rev" },
        },
        4,
        2,
      );
      const callBStillBound = await dispatch(
        "inv-call-b-ok",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-b/search",
          arguments: { q: "b-alive" },
        },
        4,
        2,
      );
      return { callAStale, callBStillBound };
    });
    expect(JSON.parse(revIsolation.callAStale.error!)).toMatchObject({
      code: "description_required",
      outcome: "not_dispatched",
    });
    expect((revIsolation.callBStillBound.result as any).status).toBe("succeeded");
    expect(businessB).toEqual(["b-alive"]);

    // 5. MCP isError -> failed; >60 KiB output -> succeeded delivery failure
    modeA = "is-error";
    const outcomeErr = await page.evaluate(async () => {
      const { dispatch } = (window as any).__e2e;
      await dispatch(
        "inv-desc-a2",
        { action: "describe", path: "/microcrab.mcp-bridge/svc-a/search" },
        5,
        1,
      );
      return await dispatch(
        "inv-is-error",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "err" },
        },
        5,
        2,
      );
    });
    expect(JSON.parse(outcomeErr.error!)).toMatchObject({
      outcome: "failed",
    });
    expect(outcomeErr.error!.length).toBeLessThanOrEqual(4000);

    modeA = "huge";
    const outcomeHuge = await page.evaluate(async () => {
      const { dispatch } = (window as any).__e2e;
      return await dispatch(
        "inv-huge",
        {
          action: "call",
          path: "/microcrab.mcp-bridge/svc-a/search",
          arguments: { q: "huge" },
        },
        5,
        3,
      );
    });
    expect(JSON.parse(outcomeHuge.error!)).toMatchObject({
      outcome: "succeeded",
    });

    await page.evaluate(() => {
      (window as any).__e2e.registry.dispose();
      (window as any).__e2e.resources.close();
    });
  } finally {
    serverA.closeAllConnections();
    serverB.closeAllConnections();
    await Promise.all([
      new Promise<void>((resolve) => serverA.close(() => resolve())),
      new Promise<void>((resolve) => serverB.close(() => resolve())),
    ]);
  }
});
