import { expect, test, type WebSocketRoute } from "@playwright/test";
import {
  ApplicationFrameReader,
  ApplicationFrameWriter,
  applicationFrames,
  HOST_TEXT_FRAME_BYTES,
} from "../src/client/socket/application-frames";

const limit = 1024;
const unicode = '中😀é"\\\n\t\u0000'.repeat(500);
const wirePart = (index: number, last: boolean, text: string) =>
  JSON.stringify({ v: 2, type: "wire.part", index, last, text });

// Model the peer independently using small code point slices and encoded-size checks.
function peerParts(value: object) {
  const points = Array.from(JSON.stringify(value));
  const parts: string[] = [];
  for (let i = 0; i < points.length; i += 100)
    parts.push(wirePart(parts.length, i + 100 >= points.length, points.slice(i, i + 100).join("")));
  expect(parts.every((part) => Buffer.byteLength(part) <= limit)).toBe(true);
  return parts;
}

function sendParts(socket: WebSocketRoute, parts: string[]) {
  for (const part of parts) socket.send(part);
}

test("HTTP sends one complete JSON request beyond the old command cap after negotiation", async ({ page }) => {
  const text = "😀".repeat(300_000);
  const payload = { operation_id: "exact-http-intent", set: { body: text } };
  const received: { method: string; exact: boolean; bytes: number }[] = [];
  const receipt = { id: payload.operation_id, session_id: "s1", status: "completed" };
  await page.route("**/application-frame-fixture", (route) => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    const request = route.request();
    const body = request.postData()!;
    received.push({ method: request.method(), exact: body === JSON.stringify(payload), bytes: Buffer.byteLength(body) });
    return route.fulfill({ json: receipt });
  });
  await page.goto("/application-frame-fixture");
  const result = await page.evaluate(async () => {
    const { ApiClient } = await import("/src/client/api.ts");
    const api = new ApiClient(location.origin);
    const operation = { operation_id: "exact-http-intent", set: { body: "😀".repeat(300_000) } };
    const send = () => api.request("session.variables.patch", operation, "s1");
    api.configureLimits({ command_bytes: 1024 * 1024 });
    const legacy = await send().then(() => null, (error) => error.code);
    api.configureLimits({ command_bytes: 1024 * 1024, max_frame_bytes: 1024 });
    return { legacy, accepted: await send() };
  });
  expect(result).toEqual({ legacy: "limit_exceeded", accepted: receipt });
  expect(received).toEqual([{ method: "PATCH", exact: true, bytes: Buffer.byteLength(JSON.stringify(payload)) }]);
});

test("frame sizing includes escaped UTF-8 bytes and supports payloads beyond the old aggregate limit", () => {
  const value = { v: 1, type: "command", text: unicode.repeat(150) };
  const original = JSON.stringify(value);
  expect(Buffer.byteLength(original)).toBeGreaterThan(1024 * 1024);
  const reader = new ApplicationFrameReader();
  let count = 0;
  let last: ReturnType<typeof reader.push> | undefined;
  for (const line of applicationFrames(original, limit)) {
    expect(Buffer.byteLength(line)).toBeLessThanOrEqual(limit);
    expect(JSON.parse(line).index).toBe(count++);
    last = reader.push(line, limit);
  }
  expect(count).toBeGreaterThan(1000);
  expect(last).toEqual({ kind: "frame", frame: value, textBytes: original.length * 2 });
  const small = JSON.stringify({ text: "😀" });
  expect([...applicationFrames(small, Buffer.byteLength(small))]).toEqual([small]);
});

test("partial receive state rejects gaps, nested envelopes, interleaving and oversize frames", () => {
  const reader = new ApplicationFrameReader(true);
  const incomplete = wirePart(0, false, '{"v":1,');
  for (const invalid of [wirePart(2, true, '"type":"event"}'), wirePart(0, false, "duplicate"), '{"type":"result"}']) {
    expect(reader.push(incomplete, limit)).toEqual({ kind: "part" });
    expect(reader.push(invalid, limit)).toMatchObject({ kind: "error", closeCode: 4002 });
  }
  expect(reader.push(wirePart(0, true, wirePart(0, true, "nested")), limit)).toMatchObject({ kind: "error", closeCode: 4002 });
  expect(reader.push(wirePart(0, true, "é".repeat(limit)), limit)).toMatchObject({ kind: "error", closeCode: 4009 });
  expect(reader.push(JSON.stringify({ lane: "conversation_host", text: "x".repeat(limit) }), limit)).toMatchObject({ kind: "frame" });
  expect(reader.push(JSON.stringify({ lane: "conversation_host", text: "x".repeat(HOST_TEXT_FRAME_BYTES) }), limit)).toMatchObject({ kind: "error", closeCode: 4009 });
  expect(reader.push(incomplete, limit)).toEqual({ kind: "part" });
  reader.reset();
  expect(reader.push(wirePart(1, true, '"type":"result"}'), limit)).toMatchObject({ kind: "error", closeCode: 4002 });
});

test("backpressure pauses fragment sending and lets other text follow the last fragment", async () => {
  const frames: string[] = [];
  const socket = {
    readyState: 1,
    bufferedAmount: 0,
    send(text: string) {
      frames.push(text);
      if (frames.length === 1) this.bufferedAmount = 1024 * 1024;
    },
    close() { this.readyState = 3; },
  };
  const writer = new ApplicationFrameWriter(socket as unknown as WebSocket);
  const original = JSON.stringify({ v: 1, type: "command", text: unicode });
  const app = writer.send(original, limit);
  const hostText = '{"lane":"conversation_host"}';
  const host = writer.send(hostText);
  expect(frames).toHaveLength(1);
  socket.bufferedAmount = 0;
  await Promise.all([app, host]);
  expect(frames.at(-1)).toBe(hostText);
  expect(frames.slice(0, -1).map((text) => JSON.parse(text).text).join("")).toBe(original);
});

for (const channel of ["global", "selected"] as const) {
  test(`${channel} socket emits one large command and settles one fragmented result`, async ({ page }) => {
    const sockets: WebSocketRoute[] = [];
    const commands: Record<string, any>[] = [];
    const raw: string[] = [];
    await page.route("**/application-frame-fixture", (route) => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
    const subscription = { subscription_id: "sub", generation: "generation", session_id: "s1" };
    const initial = {
      ...subscription, v: 1, type: "subscribed", sequence: 0, initial_events: 1,
      meta: { session: { id: "s1", title: unicode }, operations: [], executions: [], executions_omitted: false },
      resume: { mode: "fresh" },
    };
    const route = channel === "global" ? /\/api\/v1\/ws$/ : /\/api\/v1\/sessions\/s1\/ws\?/;
    await page.routeWebSocket(route, (socket) => {
      sockets.push(socket);
      const reader = new ApplicationFrameReader();
      socket.onMessage((data) => {
        raw.push(String(data));
        const result = reader.push(data, limit);
        if (result.kind === "frame") commands.push(result.frame);
      });
      if (channel === "selected") {
        sendParts(socket, peerParts(initial));
        socket.send(JSON.stringify({ ...subscription, v: 1, type: "event", sequence: 1, event: "blocks.page", data: { messages: [] } }));
      }
    });
    await page.clock.install();
    await page.goto("/application-frame-fixture");
    await page.evaluate(async ({ channel, unicode, limit }) => {
      const activity: unknown[] = [];
      Object.assign(window, { activity });
      const params = { operation_id: "intent", unicode };
      let command: Promise<unknown>;
      if (channel === "global") {
        const { ApiClient } = await import("/src/client/api.ts");
        const api = new ApiClient(location.origin);
        api.configureLimits({ max_frame_bytes: limit, command_bytes: 1024 });
        await new Promise<void>((open) => api.connect({ open, event: (event) => activity.push(event.data) }));
        Object.assign(window, { owner: api });
        command = api.command("turn.submit", params, undefined, 15_000, "exact-request");
      } else {
        const { SessionSocket } = await import("/src/client/socket/session.ts");
        const socket = new SessionSocket((path) => new URL(path, location.origin + "/").href, undefined, undefined, () => limit);
        const attached = await socket.open("s1", {}, { event: (event, _, wireSequence) => activity.push([event.data, wireSequence]) });
        activity.push(attached.snapshot.session.title);
        Object.assign(window, { owner: socket });
        command = socket.command("turn.submit", params, 15_000, "exact-request", true);
      }
      void command.then((data) => activity.push(data), (error) => activity.push(error.code));
    }, { channel, unicode, limit });
    await expect.poll(() => commands).toEqual([
      { v: 1, type: "command", request_id: "exact-request", method: "turn.submit", params: { operation_id: "intent", unicode } },
    ]);
    expect(raw.length).toBeGreaterThan(1);
    expect(raw.every((part) => Buffer.byteLength(part) <= limit)).toBe(true);
    const socketsBefore = sockets.length;
    const receipt = { operation_id: "intent", unicode };
    const parts = peerParts({ v: 1, type: "result", request_id: "exact-request", sequence: 2, ok: true, data: receipt });
    const activity = () => page.evaluate(() => (window as any).activity);
    const bootstrap = channel === "selected" ? [unicode] : [];
    await page.clock.runFor(10_000);
    sendParts(sockets[0], parts.slice(0, -1));
    if (channel === "global") sockets[0].send(Buffer.from([1, 2, 3]));
    // The global binary lane can pass a paused application transfer. Allow the
    // queued messages to reach the browser before advancing its idle clock.
    await page.waitForTimeout(100);
    await page.clock.runFor(10_000);
    expect(await activity()).toEqual(bootstrap);
    sendParts(sockets[0], parts.slice(-1));
    if (channel === "selected")
      sockets[0].send(JSON.stringify({ ...subscription, v: 1, type: "event", sequence: 3, event: "turn", data: { id: "next" } }));
    await expect.poll(activity).toEqual([...bootstrap, receipt, ...(channel === "selected" ? [[{ id: "next" }, 3]] : [])]);
    expect(sockets).toHaveLength(socketsBefore);
    expect(commands).toHaveLength(1);
    await page.evaluate(() => (window as any).owner.stop());
  });
}

test("a global reconnect discards an incomplete message and observes the replacement receipt once", async ({ page }) => {
  const sockets: WebSocketRoute[] = [];
  const commands: Record<string, any>[] = [];
  await page.route("**/application-frame-fixture", (route) => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
  await page.routeWebSocket(/\/api\/v1\/ws$/, (socket) => {
    sockets.push(socket);
    socket.onMessage((data) => commands.push(JSON.parse(String(data))));
  });
  await page.goto("/application-frame-fixture");
  await page.evaluate(async () => {
    const { ApiClient } = await import("/src/client/api.ts");
    const api = new ApiClient(location.origin);
    api.configureLimits({ max_frame_bytes: 1024 });
    const activity: unknown[] = [];
    Object.assign(window, { activity });
    let generation = 0;
    api.connect({ open: () => {
      generation++;
      void api.command("turn.submit", { operation_id: `operation-${generation}` }, undefined, 15_000, `request-${generation}`)
        .then((data) => activity.push(data), (error) => activity.push([error.code, error.outcomeUnknown]));
    } });
  });
  await expect.poll(() => commands.map(({ request_id }) => request_id)).toEqual(["request-1"]);
  const first = peerParts({ v: 1, type: "result", request_id: "request-1", ok: true, data: unicode });
  sockets[0].send(first[0]);
  sockets[0].close({ code: 4001 });
  await expect.poll(() => commands.map(({ request_id }) => request_id)).toEqual(["request-1", "request-2"]);
  const data = { exact: unicode };
  sendParts(sockets[1], peerParts({ v: 1, type: "result", request_id: "request-2", ok: true, data }));
  await expect.poll(() => page.evaluate(() => (window as any).activity)).toEqual([["disconnected", true], data]);
  expect(commands).toHaveLength(2);
});
