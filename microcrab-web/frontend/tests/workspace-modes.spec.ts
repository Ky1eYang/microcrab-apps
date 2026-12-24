import { expect, test, type Page } from "@playwright/test";

async function mount(page: Page) {
  await page.route("**/workspace-modes-fixture", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<html><body></body></html>",
    }),
  );
  await page.goto("/workspace-modes-fixture");
}

test("Browser Sandbox rejects retired server_owned Chat Only bindings and owner switches before loading assets", async ({
  page,
}) => {
  await mount(page);
  const result = await page.evaluate(async () => {
    const path = "/src/client/browser-host.ts";
    const { BrowserConversations } = await import(path);
    const calls: string[] = [];
    const scope = {
      scope_version: 3,
      scope_kind: "conversation",
      binding_id: "binding",
      backend_id: "backend",
      conversation_id: "retired",
    };
    const api: any = {
      base: location.origin + "/",
      async command(method: string) {
        calls.push(method);
        return { ...scope, host_flavor: "browser_sandbox", server_owned: true };
      },
    };
    const conversations = new BrowserConversations(api, async () => {});
    let rejected = false;
    try {
      await conversations.connect("retired", "owner", "browser_sandbox");
    } catch {
      rejected = true;
    }
    return { calls, rejected };
  });
  expect(result).toEqual({ calls: ["conversation.binding"], rejected: true });
});

test("Browser Sandbox caches owner-scoped connection, rejects cross-owner reuse, and ignores stale generations", async ({
  page,
}) => {
  await mount(page);
  const result = await page.evaluate(async () => {
    const path = "/src/client/browser-host.ts";
    const { BrowserConversations } = await import(path);
    const scope = {
      scope_version: 3,
      scope_kind: "conversation",
      binding_id: "binding",
      backend_id: "backend",
      conversation_id: "conversation",
    };
    const calls: Array<{ method: string; params: any }> = [];
    const routed: unknown[] = [];
    const api: any = {
      base: location.origin + "/",
      async command(method: string, params: any) {
        calls.push({ method, params });
        if (method === "conversation.binding")
          return { ...scope, host_flavor: "browser_sandbox" };
        if (method === "conversation.attach")
          return {
            scope,
            host_flavor: "browser_sandbox",
            ready: true,
            connection_generation: "generation",
          };
        if (method === "conversation.detach") return {};
        throw Error(method);
      },
    };
    const conversations = new BrowserConversations(
      api,
      async (frame: unknown) => {
        routed.push(frame);
      },
      async () => ({
        lease: "lease-1",
        async activate() {},
        async descriptor() {
          return { host_id: "b", workspace_id: "w" };
        },
        async handle(frame: any, _scope: any, send: any) {
          if (frame.kind === "ping")
            await send({ kind: "pong", lease_generation: "lease-1" });
        },
        async close() {},
      }),
    );
    const connection = await conversations.connect(
      "conversation",
      "owner",
      "browser_sandbox",
    );
    const reused = await conversations.connect(
      "conversation",
      "owner",
      "browser_sandbox",
    );
    let ownerFenced = false;
    try {
      await conversations.connect(
        "conversation",
        "different-owner",
        "browser_sandbox",
      );
    } catch {
      ownerFenced = true;
    }
    conversations.receive({
      conversation_id: "conversation",
      connection_generation: "retired-generation",
      frame: { kind: "ping", lease_generation: "lease-1" },
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const staleRouted = routed.length;
    conversations.receive({
      conversation_id: "conversation",
      connection_generation: connection.generation!,
      frame: { kind: "ping", lease_generation: "lease-1" },
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
    await conversations.close();
    return {
      calls: calls.map((c) => c.method),
      reused: connection === reused,
      ownerFenced,
      staleRouted,
      routed,
    };
  });
  expect(result.calls).toEqual(["conversation.binding", "conversation.attach"]);
  expect(result.reused).toBe(true);
  expect(result.ownerFenced).toBe(true);
  expect(result.staleRouted).toBe(0);
  expect(result.routed).toEqual([
    {
      lane: "conversation_host",
      conversation_id: "conversation",
      connection_generation: "generation",
      frame: { kind: "pong", lease_generation: "lease-1" },
    },
  ]);
});

test("projectless delegated and one-shot projections never acquire implicit browser authority", async ({
  page,
}) => {
  await mount(page);
  const result = await page.evaluate(async () => {
    const projectorPath = "/src/client/projector.ts",
      readinessPath = "/src/state/host-readiness.ts",
      modelPath = "/src/state/model.ts";
    const { sessionView } = await import(projectorPath);
    const { hostReadiness } = await import(readinessPath);
    const { initialState } = await import(modelPath);
    return ["delegated", "one_shot"].map((kind) => {
      const session = sessionView({
        id: kind,
        project_id: null,
        kind,
        status: "idle",
        model: "model",
      } as any);
      const state = {
        ...initialState(),
        sessionId: kind,
        sessions: [session],
        hostConnection: {
          conversationId: kind,
          hostFlavor: "browser_sandbox",
          state: "ready",
          connected: true,
          catalogReady: true,
        },
      };
      return {
        flavor: session.hostFlavor ?? null,
        matched: hostReadiness(state).matched,
      };
    });
  });
  expect(result).toEqual([
    { flavor: null, matched: false },
    { flavor: null, matched: false },
  ]);
});
