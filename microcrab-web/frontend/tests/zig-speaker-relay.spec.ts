import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer, type IncomingHttpHeaders } from "node:http";
import type { AddressInfo } from "node:net";
import { expect, test, type FrameLocator, type Page } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { selectSidebarPlugin } from "./plugin-sidebar-selection";
import { routeWispPeer } from "./wisp-peer-fixture";

const artifact = process.env.MICROCRAB_TEST_SPEAKER_COMPONENT;
const id = "microcrab.external-speaker-test";
const token = "fixture_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const alias = "abcdef12";
const extension = "urn:microcrab:a2a:external-dialogue:v1";
const path = "/api/v1/a2a/sessions/s1";
const message = "Send once then listen";
const responseHeaders = { "X-A2A-Extensions": extension };
interface Rpc {
  jsonrpc: "2.0";
  id: number;
  method: string;
  params: {
    message?: { messageId: string };
    operationId?: string;
    id?: string;
  };
}
interface Call {
  method?: string;
  headers: IncomingHttpHeaders;
  rpc: Rpc;
}
const response = (rpc: Rpc, result: object) => ({
  jsonrpc: "2.0",
  id: rpc.id,
  result,
});
const admitted = (rpc: Rpc, contextId = "s1") => {
  const operationId = rpc.params.message!.messageId;
  return response(rpc, {
    kind: "task",
    id: alias,
    contextId,
    status: { state: "submitted" },
    metadata: { [extension]: { operationId, messageId: operationId } },
  });
};
function stream(rpc: Rpc, contextId = "s1") {
  const frame = (cursor: number | string, result: object) =>
    `id: ${cursor}\ndata: ${JSON.stringify(response(rpc, { taskId: alias, contextId, ...result }))}\n\n`;
  const status = (index: number, state: string, metadata?: object) =>
    frame(index, {
      kind: "status-update",
      final: !!metadata,
      status: { state, metadata },
    });
  const part = (
    cursor: string | number,
    index: number,
    text: string,
    append: boolean,
    lastChunk: boolean,
  ) =>
    frame(cursor, {
      kind: "artifact-update",
      append,
      lastChunk,
      artifact: {
        artifactId: `reply-${index}`,
        parts: [{ kind: "text", text }],
        metadata: { index, is_final: index === 1, at_ms: 100 + index },
      },
    });
  return {
    partial:
      status(0, "submitted") +
      status(1, "working") +
      part("2:3", 0, "你", false, false) +
      part("2:6", 0, "好", true, true),
    final:
      part(3, 1, "Last explicit reply", false, true) +
      status(4, "completed", {
        microcrab_reason: "turn_settled",
        total_chunks: 2,
      }),
  };
}

async function install(page: Page) {
  test.skip(
    !artifact,
    "Stage the Zig Speaker Component and set MICROCRAB_TEST_SPEAKER_COMPONENT",
  );
  test.setTimeout(90_000);
  await nativeBackend(page);
  const bytes = readFileSync(artifact!);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  const file = `${id}/${sha256}/plugin.wasm`;
  const index = await (await page.request.get("/plugins/current.json")).json();
  const staged = index.plugins.find(
    (plugin: { id: string }) => plugin.id === id,
  );
  expect(staged).toMatchObject({ id, file, sha256, default_enabled: false });
  const served = await page.request.get(`/plugins/${file}`);
  expect((await served.body()).equals(bytes)).toBe(true);
  // Enable just this opt-in fixture. The Worker still downloads the staged bytes.
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({
      json: {
        version: index.version,
        plugins: [{ ...staged, default_enabled: true }],
      },
    }),
  );
}

async function openPanel(page: Page) {
  await page.goto("/#/session/s1");
  const sidebar = page.getByTestId("client-plugin-sidebar");
  const toggle = page.locator(".header-right-toggle-btn");
  if ((await toggle.getAttribute("aria-expanded")) !== "true")
    await toggle.click();
  await selectSidebarPlugin(sidebar, "External Speaker Test");
  await sidebar.getByTestId("plugin-expand").click();
  const mounted = page
    .getByTestId("expanded-plugin-page")
    .getByTestId("plugin-webview");
  await expect(mounted).toHaveAttribute("data-status", "ready");
  const panel = mounted.contentFrame();
  await expect(panel.locator("#session")).toHaveText("s1");
  await expect(panel.locator("#refresh-connections")).toBeEnabled();
  return panel;
}
async function authorize(page: Page, panel: FrameLocator, endpoint: string) {
  await expect(panel.locator("#connection-endpoint")).toHaveText(endpoint);
  await panel.locator("#token").fill(token);
  await panel.locator("#authorize").click();
  const consent = page.getByRole("dialog", {
    name: /Plugin network access|插件网络访问/,
  });
  await expect(consent).toContainText(endpoint);
  await expect(consent).toContainText("POST");
  await expect(consent).not.toContainText("GET");
  await consent
    .getByRole("button", { name: /^(Allow access|允许访问)$/ })
    .click();
  await expect(panel.locator("#revoke")).toBeVisible();
  await expect(panel.locator("#token")).toHaveValue("");
}
async function send(panel: FrameLocator) {
  const operation = await panel.locator("#operation").inputValue();
  await panel.locator("#message").fill(message);
  await panel.locator("#send").click();
  return operation;
}
async function verifyReply(panel: FrameLocator) {
  await expect(panel.locator("#reply-status")).toContainText(
    /turn settled|本轮已结束/,
    { timeout: 25000 },
  );
  await expect(panel.locator("#reply-chunks li")).toHaveText([
    "你好",
    "Last explicit reply",
  ]);
  await expect(panel.locator("#result")).toHaveAttribute(
    "data-kind",
    "consumed",
  );
  await expect(panel.locator("#reply-incomplete")).toBeHidden();
  await expect(panel.locator("body")).not.toContainText(token);
}
function verifyWire(calls: Call[], operation: string) {
  expect(calls.map(({ rpc }) => rpc.method)).toEqual([
    "message/send",
    "tasks/resubscribe",
  ]);
  for (const { method, headers, rpc } of calls) {
    expect(method).toBe("POST");
    expect(rpc.jsonrpc).toBe("2.0");
    expect(Number.isSafeInteger(rpc.id)).toBe(true);
    expect(headers.authorization === `Bearer ${token}`).toBe(true);
    expect(headers.cookie).toBeUndefined();
    expect(headers["x-a2a-extensions"]).toBe(extension);
    expect(headers["content-type"]).toBe("application/json");
    expect(JSON.stringify(rpc)).not.toContain(token);
  }
  const [submit, subscribe] = calls;
  expect(submit!.headers["idempotency-key"]).toBe(operation);
  expect(submit!.rpc.params).toEqual({
    message: {
      kind: "message",
      role: "user",
      messageId: operation,
      parts: [{ kind: "text", text: message }],
    },
    configuration: { blocking: false, acceptedOutputModes: ["text/plain"] },
  });
  expect(subscribe!.rpc.id).not.toBe(submit!.rpc.id);
  expect(subscribe!.rpc.params).toEqual({ id: alias });
  expect(subscribe!.headers.accept).toBe("text/event-stream");
  expect(subscribe!.headers["idempotency-key"]).toBeUndefined();
}

test("staged Speaker sends once and consumes scoped A2A replies by POST on the same origin", async ({
  page,
}) => {
  await install(page);
  const calls: Call[] = [];
  await page.route(`**${path}`, async (route) => {
    const request = route.request();
    const rpc = request.postDataJSON() as Rpc;
    calls.push({
      method: request.method(),
      headers: await request.allHeaders(),
      rpc,
    });
    if (rpc.method === "message/send") {
      await route.fulfill({ headers: responseHeaders, json: admitted(rpc) });
    } else {
      const frames = stream(rpc);
      await route.fulfill({
        headers: responseHeaders,
        contentType: "text/event-stream",
        body: frames.partial + frames.final,
      });
    }
  });
  const panel = await openPanel(page);
  const endpoint = new URL(path, page.url()).href;
  await authorize(page, panel, endpoint);
  await page
    .context()
    .addCookies([
      { name: "owner_cookie", value: "must-not-leave", url: endpoint },
    ]);
  const operation = await send(panel);
  await verifyReply(panel);
  verifyWire(calls, operation);
  await panel.locator("#advanced summary").click();
  const preview = await panel.locator("#curl").inputValue();
  expect(preview).toContain(endpoint);
  expect(preview).toContain("message/send");
  expect(preview).toContain(`Idempotency-Key: ${operation}`);
  expect(preview).toContain("Bearer <EXTERNAL_SPEAKER_TOKEN>");
  expect(preview).not.toContain(token);
});

async function wireFixture(
  page: Page,
  mode: "replies" | "drop" | "redirect" | "revoke",
) {
  const calls: Call[] = [];
  let finish!: () => void;
  const release = new Promise<void>((resolve) => {
    finish = resolve;
  });
  let disconnected = false,
    redirects = 0;
  const origin = new URL(page.url()).origin;
  const remotePath = "/api/v1/a2a/sessions/remote";
  const server = createServer((req, res) => {
    if (req.url !== remotePath) {
      redirects++;
      res.writeHead(400).end();
      return;
    }
    res.setHeader("Access-Control-Allow-Origin", origin);
    res.setHeader("Access-Control-Expose-Headers", "X-A2A-Extensions");
    if (req.method === "OPTIONS") {
      res
        .writeHead(204, {
          "Access-Control-Allow-Methods": "POST",
          "Access-Control-Allow-Headers":
            "authorization, content-type, idempotency-key, x-a2a-extensions, cache-control, pragma",
        })
        .end();
      return;
    }
    let data = "";
    req.setEncoding("utf8");
    req.on("data", (text: string) => {
      data += text;
    });
    req.on("end", () => {
      const rpc = JSON.parse(data) as Rpc;
      calls.push({ method: req.method, headers: req.headers, rpc });
      if (mode === "drop") return res.destroy();
      if (mode === "redirect")
        return res.writeHead(307, { Location: "/must-never-follow" }).end();
      if (rpc.method === "message/send") {
        res.writeHead(200, {
          ...responseHeaders,
          "Content-Type": "application/json",
        });
        res.end(JSON.stringify(admitted(rpc, "remote")));
        return;
      }
      if (rpc.method !== "tasks/resubscribe") return res.writeHead(400).end();
      const frames = stream(rpc, "remote");
      res.on("close", () => {
        disconnected = !res.writableEnded;
      });
      res.writeHead(200, {
        ...responseHeaders,
        "Content-Type": "text/event-stream; charset=utf-8",
      });
      res.write(frames.partial);
      void release.then(() => {
        if (!res.destroyed) res.end(frames.final);
      });
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const { port } = server.address() as AddressInfo;
  const endpoint = `http://127.0.0.1:${port}${remotePath}`;
  // The API shim in nativeBackend must not intercept the loopback peer.
  await page.route(`http://127.0.0.1:${port}/**`, (route) => route.continue());
  const proxy = await routeWispPeer(page, port);
  return {
    ...proxy,
    port,
    endpoint,
    calls,
    finish,
    disconnected: () => disconnected,
    redirects: () => redirects,
    close: async () => {
      finish();
      const closed = new Promise<void>((resolve) =>
        server.close(() => resolve()),
      );
      server.closeAllConnections();
      await closed;
    },
  };
}

async function connect(
  page: Page,
  panel: FrameLocator,
  fixture: Awaited<ReturnType<typeof wireFixture>>,
  version: "1" | "2" | null,
) {
  if (version) {
    await page.evaluate(
      async ({ endpoint, version }) => {
        const { saveWispConfig } = await import("/src/client/wisp-config.ts");
        saveWispConfig(endpoint, version);
      },
      { endpoint: `${fixture.wispBaseUrl}v${version}-open`, version },
    );
  }
  await panel.locator("#add-connection-summary").click();
  await panel.locator("#connection-name").fill("Remote A2A");
  await panel.locator("#endpoint").fill(fixture.endpoint);
  await panel.locator("#add-connection").click();
  await authorize(page, panel, fixture.endpoint);
  await page
    .context()
    .addCookies([
      { name: "test_cookie", value: "must-not-leave", url: fixture.endpoint },
    ]);
}

for (const version of [null, "1", "2"] as const) {
  test(`cross-origin Speaker POST streams incremental A2A replies via ${version ? `Wisp v${version}` : "Browser"}`, async ({
    page,
  }) => {
    await install(page);
    const panel = await openPanel(page);
    const fixture = await wireFixture(page, "replies");
    try {
      await connect(page, panel, fixture, version);
      const operation = await send(panel);
      await expect(panel.locator("#reply-chunks li")).toHaveText(["你好"]);
      await expect(panel.locator("#reply-status")).toContainText(
        /Working|处理中/,
      );
      await expect(panel.locator("#next-send")).toBeDisabled();
      fixture.finish();
      await verifyReply(panel);
      verifyWire(fixture.calls, operation);
      for (const { headers } of fixture.calls)
        expect(headers.origin).toBe(
          version ? undefined : new URL(page.url()).origin,
        );
      expect(
        fixture.connections.map(({ mode, connects }) => ({ mode, connects })),
      ).toEqual(
        version
          ? Array.from({ length: 2 }, () => ({
              mode: `v${version}-open`,
              connects: [
                { host: "127.0.0.1", port: fixture.port, streamType: 1 },
              ],
            }))
          : [],
      );
      await expect(panel.locator("#session")).toHaveText("s1");
    } finally {
      await fixture.close();
    }
  });
}

const problem = (rpc: Rpc, code: number) => ({
  jsonrpc: "2.0",
  id: rpc.id,
  error: { code, message: "Opaque fixture problem" },
});

test("an uncertain admission survives reload, missing observations and an uncertain close without a retry", async ({
  page,
}) => {
  await install(page);
  const calls: string[] = [];
  let sent = "",
    checks = 0,
    snapshots = 0;
  await page.route(`**${path}`, async (route) => {
    const request = route.request();
    const rpc = request.postDataJSON() as Rpc;
    calls.push(rpc.method);
    expect(request.method()).toBe("POST");
    expect(request.headers()["x-a2a-extensions"]).toBe(extension);
    const answer = (json: object) =>
      route.fulfill({ headers: responseHeaders, json });
    if (rpc.method === "message/send") {
      sent = rpc.params.message!.messageId;
      return route.abort("failed");
    }
    expect(request.headers()["idempotency-key"]).toBeUndefined();
    if (rpc.method === "microcrab/operations/get") {
      expect(rpc.params).toEqual({ operationId: sent });
      if (++checks === 1) return answer(problem(rpc, -32041));
      return answer(
        response(rpc, {
          contextId: "s1",
          operationId: sent,
          admission: "consumed",
          taskId: alias,
          state: "working",
          reason: null,
        }),
      );
    }
    expect(rpc.params).toEqual({ id: alias });
    if (rpc.method === "microcrab/dialogues/close")
      return answer(problem(rpc, -32044));
    expect(rpc.method).toBe("tasks/get");
    const status =
      ++snapshots === 1
        ? { state: "working" }
        : {
            state: "completed",
            metadata: { microcrab_reason: "turn_settled", total_chunks: 1 },
          };
    return answer(
      response(rpc, {
        kind: "task",
        id: alias,
        contextId: "s1",
        status,
        metadata: { [extension]: { operationId: sent, messageId: sent } },
        artifacts: [
          {
            artifactId: "reply-0",
            parts: [{ kind: "text", text: "Partial reply" }],
            metadata: { index: 0, is_final: false, at_ms: 101 },
          },
        ],
      }),
    );
  });
  let panel = await openPanel(page);
  await authorize(page, panel, new URL(path, page.url()).href);
  const operation = await send(panel);
  await expect(panel.locator("#result")).toHaveAttribute(
    "data-kind",
    "outcome_unknown",
  );
  await expect(panel.locator("#observe-id")).toHaveValue(operation);
  expect(sent).toBe(operation);
  await page.reload();
  panel = await openPanel(page);
  await expect(panel.locator("#observe-id")).toHaveValue(operation);
  await expect(panel.locator("#message")).toHaveValue("");
  await panel.locator("#observe").click();
  await expect(panel.locator("#observation")).toContainText(
    /No visible receipt|暂未查到可见回执/,
  );
  await expect(panel.locator("#result")).toHaveAttribute(
    "data-kind",
    "outcome_unknown",
  );
  await panel.locator("#observe").click();
  await expect(panel.locator("#reply-status")).toContainText(alias);
  await expect(panel.locator("#result")).toHaveAttribute(
    "data-kind",
    "consumed",
  );
  await panel.locator("#snapshot").click();
  await expect(panel.locator("#reply-chunks li")).toHaveText(["Partial reply"]);
  await panel.locator("#close").click();
  await expect(panel.locator("#observation")).toContainText(
    /Closure is uncertain|关闭结果尚未确认/,
  );
  await expect(panel.locator("#close")).toBeDisabled();
  await expect(panel.locator("#result")).toHaveAttribute(
    "data-kind",
    "consumed",
  );
  await panel.locator("#snapshot").click();
  await expect(panel.locator("#reply-status")).toContainText(
    /turn settled|本轮已结束/,
    { timeout: 25000 },
  );
  await expect(panel.locator("#close")).toBeHidden();
  await expect(panel.locator("#receipt-operation")).toHaveText(operation);
  expect(calls).toEqual([
    "message/send",
    "microcrab/operations/get",
    "microcrab/operations/get",
    "tasks/get",
    "microcrab/dialogues/close",
    "tasks/get",
  ]);
});

test("legacy Inbox grants can be revoked but cannot supply the A2A key", async ({
  page,
  baseURL,
}) => {
  await install(page);
  const endpoint = new URL("/api/v1/sessions/s1/inbox", baseURL).href;
  const resource =
    "speaker-" + createHash("sha256").update(endpoint).digest("base64url");
  await page.addInitScript(
    ({ endpoint, id, resource, token }) => {
      if (window !== top) return;
      const key =
        "microcrab.plugin.resources.v1:" +
        JSON.stringify([location.origin, "u1", id]);
      localStorage.setItem(
        key,
        JSON.stringify([
          {
            id: resource,
            endpoint,
            enabled: true,
            methods: ["GET", "POST"],
            authorization: "Bearer " + token,
            config_pin: "old-pin",
            grant_artifact: "0".repeat(64),
          },
        ]),
      );
    },
    { endpoint, id, resource, token },
  );
  const panel = await openPanel(page);
  await expect(panel.locator("#connection-endpoint")).toHaveText(
    new URL(path, page.url()).href,
  );
  await expect(panel.locator("#token")).toHaveValue("");
  await expect(panel.locator("#authorize")).toBeVisible();
  await expect(panel.locator("#destination option")).toHaveCount(2);
  await panel.locator("#destination").press("End");
  await expect(panel.locator("#connection-endpoint")).toHaveText(endpoint);
  for (const field of ["#authorize", "#token", "#lookup"])
    await expect(panel.locator(field)).toBeHidden();
  await expect(panel.locator("#send")).toBeDisabled();
  await panel.locator("#revoke").click();
  await expect(panel.locator("#destination option")).toHaveCount(1);
  await authorize(page, panel, new URL(path, page.url()).href);
  await expect(panel.locator("#observe-id")).toHaveValue("");
});

for (const [mode, version] of [
  ["redirect", null],
  ["redirect", "1"],
  ["drop", "2"],
] as const) {
  test(`a ${mode} via ${version ? "Wisp v" + version : "Browser"} leaves one uncertain operation without forwarding or direct fallback`, async ({
    page,
  }) => {
    await install(page);
    const panel = await openPanel(page);
    const fixture = await wireFixture(page, mode);
    try {
      await connect(page, panel, fixture, version);
      const operation = await send(panel);
      await expect(panel.locator("#result")).toHaveAttribute(
        "data-kind",
        "outcome_unknown",
      );
      await expect(panel.locator("#observe-id")).toHaveValue(operation);
      await expect(panel.locator("#send")).toBeDisabled();
      await expect(panel.locator("body")).not.toContainText(token);
      expect(fixture.calls.map((call) => call.rpc.method)).toEqual([
        "message/send",
      ]);
      expect(fixture.redirects()).toBe(0);
      expect(fixture.connections).toHaveLength(version ? 1 : 0);
    } finally {
      await fixture.close();
    }
  });
}

test("revocation retires the active POST stream and clears the reply projection", async ({
  page,
}) => {
  await install(page);
  const panel = await openPanel(page);
  const fixture = await wireFixture(page, "revoke");
  try {
    await connect(page, panel, fixture, "2");
    const operation = await send(panel);
    await expect(panel.locator("#reply-chunks li")).toHaveText(["你好"]);
    await panel.locator("#revoke").click();
    await expect(panel.locator("#revoke")).toBeHidden();
    await expect.poll(fixture.disconnected).toBe(true);
    await expect(panel.locator("#reply-stream")).toBeHidden();
    await expect(panel.locator("#reply-chunks li")).toHaveCount(0);
    await authorize(page, panel, fixture.endpoint);
    await expect(panel.locator("#observe-id")).toHaveValue("");
    await expect(panel.locator("#receipt-operation")).not.toHaveText(operation);
    verifyWire(fixture.calls, operation);
  } finally {
    await fixture.close();
  }
});

test("a full burst of reply artifacts preserves the draft and renders a distinct terminal event", async ({
  page,
}) => {
  await install(page);
  const replies = Array.from({ length: 16 }, (_, index) => `message-${index}`);
  await page.route(`**${path}`, async (route) => {
    const rpc = route.request().postDataJSON() as Rpc;
    if (rpc.method === "message/send")
      return route.fulfill({ headers: responseHeaders, json: admitted(rpc) });
    const frame = (index: number, body: object) =>
      `id: ${index}\ndata: ${JSON.stringify(response(rpc, { taskId: alias, contextId: "s1", ...body }))}\n\n`;
    const body = [
      frame(0, {
        kind: "status-update",
        final: false,
        status: { state: "submitted" },
      }),
      frame(1, {
        kind: "status-update",
        final: false,
        status: { state: "working" },
      }),
      ...replies.map((text, index) =>
        frame(index + 2, {
          kind: "artifact-update",
          append: false,
          lastChunk: true,
          artifact: {
            artifactId: `reply-${index}`,
            metadata: { index, is_final: false, at_ms: index },
            parts: [{ kind: "text", text }],
          },
        }),
      ),
      frame(18, {
        kind: "status-update",
        final: true,
        status: {
          state: "completed",
          metadata: { microcrab_reason: "turn_settled", total_chunks: 16 },
        },
      }),
    ].join("");
    await route.fulfill({
      headers: responseHeaders,
      contentType: "text/event-stream",
      body,
    });
  });
  const panel = await openPanel(page);
  await authorize(page, panel, new URL(path, page.url()).href);
  const operation = await send(panel);
  await expect(panel.locator("#reply-status")).toContainText(
    /turn settled|本轮已结束/,
    { timeout: 25000 },
  );
  await expect(panel.locator("#reply-chunks li")).toHaveText(replies);
  await expect(panel.locator("#message")).toHaveValue(message);
  await expect(panel.locator("#receipt-operation")).toHaveText(operation);
});

test("an interrupted stream permits explicit checks and a no-reply close without resubscribing", async ({
  page,
}) => {
  await install(page);
  await page.addInitScript(() => {
    if (window === top) localStorage.setItem("microcrab.ui.locale", "en");
  });
  const calls: string[] = [];
  let sent = "",
    closes = 0;
  await page.route(`**${path}`, async (route) => {
    const request = route.request();
    const rpc = request.postDataJSON() as Rpc;
    calls.push(rpc.method);
    const answer = (json: object) =>
      route.fulfill({ headers: responseHeaders, json });
    if (rpc.method === "message/send") {
      sent = rpc.params.message!.messageId;
      return answer(admitted(rpc));
    }
    expect(request.headers()["idempotency-key"]).toBeUndefined();
    expect(request.headers()["x-a2a-extensions"]).toBe(extension);
    if (rpc.method === "microcrab/operations/get") {
      expect(rpc.params).toEqual({ operationId: sent });
      return answer(
        response(rpc, {
          contextId: "s1",
          operationId: sent,
          admission: "consumed",
          taskId: alias,
          state: "working",
          reason: null,
        }),
      );
    }
    expect(rpc.params).toEqual({ id: alias });
    if (rpc.method === "tasks/resubscribe") {
      const data = response(rpc, {
        taskId: alias,
        contextId: "s1",
        kind: "status-update",
        final: false,
        status: { state: "submitted" },
      });
      return route.fulfill({
        headers: responseHeaders,
        contentType: "text/event-stream",
        body: `id: 0\ndata: ${JSON.stringify(data)}\n\n`,
      });
    }
    if (rpc.method === "microcrab/dialogues/close") {
      if (++closes === 1) return answer(problem(rpc, -32043));
      return answer(
        response(rpc, {
          contextId: "s1",
          id: alias,
          state: "completed",
          reason: "no_reply_invoked",
          closed: true,
        }),
      );
    }
    expect(rpc.method).toBe("tasks/get");
    return answer(
      response(rpc, {
        kind: "task",
        id: alias,
        contextId: "s1",
        metadata: { [extension]: { operationId: sent, messageId: sent } },
        status: {
          state: "completed",
          metadata: { microcrab_reason: "no_reply_invoked", total_chunks: 0 },
        },
      }),
    );
  });
  const panel = await openPanel(page);
  await authorize(page, panel, new URL(path, page.url()).href);
  const operation = await send(panel);
  await expect(panel.locator("#reply-incomplete")).toBeVisible();
  await expect(panel.locator("#result")).toHaveAttribute("data-kind", "queued");
  await panel.locator("#close").click();
  await expect(panel.locator("#observation")).toContainText(
    "cannot be closed until",
  );
  await panel.locator("#observe").click();
  await expect(panel.locator("#result")).toHaveAttribute(
    "data-kind",
    "consumed",
  );
  await panel.locator("#close").click();
  await expect(panel.locator("#observation")).toContainText(
    "confirmed that the reply channel is closed",
  );
  await expect(panel.locator("#close")).toBeHidden();
  await panel.locator("#snapshot").click();
  await expect(panel.locator("#reply-incomplete")).toBeHidden();
  await expect(panel.locator("#reply-status")).toContainText(
    "without an explicit reply",
  );
  await expect(panel.locator("#reply-chunks li")).toHaveCount(0);
  await expect(panel.locator("#receipt-operation")).toHaveText(operation);
  expect(calls).toEqual([
    "message/send",
    "tasks/resubscribe",
    "microcrab/dialogues/close",
    "microcrab/operations/get",
    "microcrab/dialogues/close",
    "tasks/get",
  ]);
});
