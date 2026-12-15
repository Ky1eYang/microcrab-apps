import { expect, test, type WebSocketRoute } from "@playwright/test";
import { applicationFrames } from "../src/client/socket/application-frames";

const cap = 1024;
const barrier = "a".repeat(64);
const freshBarrier = "b".repeat(64);
const lineage = "selected-lineage";
const longText = "Latest row 中😀 ".repeat(900);
const cursorFor = (barrier: string, next: number) => `${barrier}.${next}.${"e".repeat(64)}`;
const piece = (section: string, path: string[], value: unknown, offset?: number) => ({
  section, path, value, ...(offset === undefined ? {} : { offset }),
});
const messages = [{ id: "first", role: "user", text: longText }, { id: "last", role: "assistant", text: "Latest answer" }];
const slices = [
  piece("snapshot", ["messages"], messages.slice(0, 1), 0),
  piece("snapshot", ["state", "example"], { exact: "state" }),
  piece("snapshot", ["messages"], messages.slice(1), 1),
  piece("snapshot", ["session"], { id: "s1" }),
  piece("snapshot", ["history_view"], { lineage, epoch: 0, start_cursor: 60, end_cursor: 62, message_count: 62, turns: [] }),
  piece("snapshot", ["next_cursor"], 60),
  piece("snapshot", ["messages_truncated"], true),
  piece("snapshot", ["operations"], []),
  piece("snapshot", ["executions"], []),
  piece("snapshot", ["executions_omitted"], false),
  piece("snapshot", ["inbox", "items"], [{ id: "inbox-1", input: { text: longText } }], 0),
  piece("snapshot", ["inbox", "items"], [{ id: "inbox-2" }], 1),
  piece("pending", ["permissions", "requests"], []),
  piece("pending", ["round_limits"], null),
];

function peer(socket: WebSocketRoute, generation: string, identity: string, next: number) {
  const scope = { v: 1, subscription_id: socket.url(), generation, session_id: "s1" };
  let sequence = 0;
  const wrap = (fields: object) => ({ ...scope, type: "subscription_bootstrap", barrier: identity, sequence: sequence++, ...fields });
  const write = (value: object) => {
    for (const payload of applicationFrames(JSON.stringify(value), cap)) socket.send(payload);
  };
  write(wrap({
    stage: "start", lineage, start_cursor: 60, end_cursor: 62, previous: 60,
    next_batch: next, resume: { mode: "fresh" },
  }));
  const batch = (index: number) => wrap({ stage: "batch", index, cursor: cursorFor(identity, index + 1), piece: slices[index] });
  return {
    batch,
    write,
    finish() {
      write(wrap({ stage: "ready", next_batch: slices.length, permission_server_now_ms: 1234 }));
      write({ ...scope, type: "event", event: "turn", sequence: sequence++, data: { id: "live-after-ready" } });
    },
  };
}

for (const repeatedGap of [false, true]) {
  test(`selected bootstrap ${repeatedGap ? "falls back after resumed gap" : "continues from the last verified batch"}`, async ({ page }) => {
    const sockets: WebSocketRoute[] = [];
    const commands: unknown[] = [];
    await page.route("**/subscription-bootstrap-fixture", (route) => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
    await page.routeWebSocket(/\/api\/v1\/sessions\/s1\/ws\?/, (socket) => {
      sockets.push(socket);
      socket.onClose((code, reason) => { void socket.close({ code, reason }); });
      socket.onMessage((data) => commands.push(JSON.parse(String(data))));
    });
    await page.goto("/subscription-bootstrap-fixture");
    await page.evaluate(async () => {
      const { SessionSocket } = await import("/src/client/socket/session.ts");
      const socket = new SessionSocket((path) => new URL(path, location.origin + "/").href, undefined, undefined, () => 1024, () => true);
      const activity: unknown[] = [];
      Object.assign(window, { socket, activity });
      void socket.open("s1", {}, { event: (event) => activity.push(event.data) })
        .then((subscription) => activity.push(subscription), (error) => activity.push(error.code));
    });
    await expect.poll(() => sockets.length).toBe(1);
    expect(new URL(sockets[0].url()).searchParams.get("bootstrap_batches")).toBe("true");
    const first = peer(sockets[0], "generation", barrier, 0);
    first.write(first.batch(0));
    const interrupted = JSON.stringify(first.batch(1));
    sockets[0].send(JSON.stringify({ v: 2, type: "wire.part", index: 0, last: false, text: interrupted.slice(0, 100) }));
    await expect.poll(() => page.evaluate(() => (window as any).socket.bootstrap?.cursor)).toBe(cursorFor(barrier, 1));
    const activity = () => page.evaluate(() => (window as any).activity);
    expect(await activity()).toEqual([]);
    sockets[0].close({ code: 4001 });
    await expect.poll(() => sockets.length).toBe(2);
    const resumed = new URL(sockets[1].url());
    expect(resumed.searchParams.get("bootstrap_cursor")).toBe(cursorFor(barrier, 1));
    expect(resumed.searchParams.get("history_lineage")).toBe(lineage);
    let target = peer(sockets[1], "generation", barrier, 1);
    let start = 1;
    if (repeatedGap) {
      target.write(target.batch(2));
      await expect.poll(() => sockets.length).toBe(3);
      const fresh = new URL(sockets[2].url());
      expect(fresh.searchParams.has("bootstrap_cursor")).toBe(false);
      expect(fresh.searchParams.has("history_lineage")).toBe(false);
      target = peer(sockets[2], "replacement-generation", freshBarrier, 0);
      start = 0;
    }
    for (let index = start; index < slices.length; index++) target.write(target.batch(index));
    expect(await activity()).toEqual([]);
    expect(commands).toHaveLength(0);
    target.finish();
    await expect.poll(activity).toEqual([
      expect.objectContaining({
        sequence: slices.length - start + 1,
        snapshot: expect.objectContaining({ messages, next_cursor: 60, state: { example: { exact: "state" } }, inbox: { items: [{ id: "inbox-1", input: { text: longText } }, { id: "inbox-2" }] } }),
        pending: { permissions: { requests: [], server_now_ms: 1234 }, round_limits: null },
      }),
      { id: "live-after-ready" },
    ]);
    expect(commands).toHaveLength(0);
    await page.evaluate(() => (window as any).socket.stop());
  });
}
