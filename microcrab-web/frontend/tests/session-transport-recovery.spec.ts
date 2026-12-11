import { readFileSync } from "node:fs";
import { expect, test, type WebSocketRoute } from "@playwright/test";

const frames: Record<string, unknown>[] = JSON.parse(
  readFileSync(
    new URL("./fixtures/session-subscription.json", import.meta.url),
    "utf8",
  ),
).fresh;

test("an announced page and a history result can wait while exact receipts settle independently", async ({ page }) => {
  const sockets: WebSocketRoute[] = [];
  const commands: Record<string, any>[] = [];
  const [bootstrap, initialPage] = frames;
  await page.route("**/transport-recovery-fixture", (route) => route.fulfill({
    contentType: "text/html",
    body: "<!doctype html><title>Session recovery</title>",
  }));
  await page.routeWebSocket(/\/api\/v1\/sessions\/s1\/ws\?/, (socket) => {
    sockets.push(socket);
    socket.onMessage((raw) => commands.push(JSON.parse(String(raw))));
  });
  await page.clock.install();
  await page.goto("/transport-recovery-fixture");
  await page.evaluate(async () => {
    const { SessionSocket } = await import("/src/client/socket/session.ts");
    const socket = new SessionSocket((path) => new URL(path, location.origin + "/").href,
      undefined, undefined, () => 1024 * 1024);
    const activity: unknown[] = [];
    Object.assign(window, { tracked: { socket, activity } });
    void socket.open("s1", {}, {
      event: (event, _, wireSequence) => activity.push([event.event, event.sequence, wireSequence]),
      recovery: (status) => activity.push(status),
    }).then((subscription) => {
      activity.push(["attached", subscription.sequence]);
      void socket.command("session.blocks", { after_message_id: "old-tail" }, 15_000, "read")
        .then((result) => activity.push(["read", result]), (error) => activity.push(["read-failed", error.code]));
      void socket.command("turn.queue", { operation_id: "exact-operation" }, 15_000, "mutation", true)
        .then((result) => activity.push(["receipt", result]));
    }, (error) => activity.push(["open-failed", error.code]));
  });
  await expect.poll(() => sockets.length).toBe(1);
  const activity = () => page.evaluate(() => (window as any).tracked.activity);
  const send = (frame: Record<string, unknown>) => sockets[0].send(JSON.stringify(frame));
  expect(new URL(sockets[0].url()).searchParams.get("delivery_progress")).toBe("true");
  await page.clock.runFor(50_000);
  send({ v: 1, type: "subscription_pending", session_id: "s1" });
  await page.clock.runFor(50_000);
  expect(await activity()).toEqual([]);
  send({ ...bootstrap, initial_events: 2 });
  await page.clock.runFor(60_001);
  expect(await activity()).toEqual([]);
  send(initialPage);
  await page.clock.runFor(60_001);
  expect(commands).toHaveLength(0);
  send({ ...initialPage, sequence: 2, event: "session.meta", data: {} });
  await expect.poll(() => commands.map(({ request_id }) => request_id)).toEqual(["read", "mutation"]);
  send({ ...initialPage, sequence: 3, event: "blocks.upsert", data: { ids: [], messages: [] } });
  const receipt = { operation_id: "exact-operation", status: "accepted" };
  send({ v: 1, type: "result", sequence: 4, request_id: "mutation", ok: true, data: receipt });
  await expect.poll(activity).toEqual([["attached", 2], ["blocks.upsert", 3, 3], ["receipt", receipt]]);
  await page.clock.runFor(15_001);
  send({ ...initialPage, sequence: 5, event: "blocks.upsert", data: { ids: [], messages: [] } });
  const readResult = { items: [{ id: "next-row" }] };
  send({ v: 1, type: "result", sequence: 6, request_id: "read", ok: true, data: readResult });
  await expect.poll(activity).toEqual([
    ["attached", 2], ["blocks.upsert", 3, 3], ["receipt", receipt],
    ["blocks.upsert", 4, 5], ["read", readResult],
  ]);
  expect(sockets).toHaveLength(1);
  expect(commands.map(({ request_id, params }) => [request_id, params])).toEqual([
    ["read", { after_message_id: "old-tail" }],
    ["mutation", { operation_id: "exact-operation" }],
  ]);
});

for (const finalFailure of ["busy", "forbidden"] as const) {
  test(`Session recovery deduplicates ${finalFailure} attempts and never resends commands`, async ({
    page,
  }) => {
    const sockets: WebSocketRoute[] = [];
    const commands: Record<string, any>[] = [];
    const diagnostics: Record<string, any>[] = [];
    page.on("console", async (message) => {
      if (
        message.args().length !== 2 ||
        (await message.args()[0].jsonValue()) !== "[microcrab diagnostic]"
      )
        return;
      diagnostics.push(await message.args()[1].jsonValue());
    });
    await page.route("**/transport-recovery-fixture", (route) =>
      route.fulfill({
        contentType: "text/html",
        body: "<!doctype html><title>Session recovery</title>",
      }),
    );
    await page.routeWebSocket(/\/api\/v1\/sessions\/s1\/ws\?/, (socket) => {
      sockets.push(socket);
      socket.onMessage((raw) => commands.push(JSON.parse(String(raw))));
      if (sockets.length === 1)
        for (const frame of frames) socket.send(JSON.stringify(frame));
    });
    await page.clock.install();
    await page.goto("/transport-recovery-fixture");
    await page.evaluate(async () => {
      const { SessionSocket } = await import("/src/client/socket/session.ts");
      Math.random = () => 0;
      const socket = new SessionSocket(
        (path) => new URL(path, location.origin + "/").href,
        () => ({ history_lineage: "lineage" }),
        () => ({ applied: 1 }),
      );
      const tracked = {
        socket,
        statuses: [] as (string | null)[],
        receipts: [] as unknown[],
      };
      Object.assign(window, { tracked });
      await socket.open(
        "s1",
        {},
        {
          event: () => {}, // The received frame below is deliberately not applied.
          recovery: (status) => tracked.statuses.push(status),
        },
      );
      const send = (request: string) =>
        socket
          .command(
            "turn.queue",
            { operation_id: "original-intent" },
            30000,
            request,
            true,
          )
          .catch((error) =>
            tracked.receipts.push({
              code: error.code,
              unknown: error.outcomeUnknown,
            }),
          );
      void send("original-attempt");
      Object.assign(tracked, { send });
    });
    await expect.poll(() => commands.length).toBe(1);
    const [snapshot] = frames;
    sockets[0].send(
      JSON.stringify({
        v: 1,
        type: "event",
        event: "session",
        sequence: 2,
        session_id: "s1",
        subscription_id: snapshot.subscription_id,
        generation: snapshot.generation,
        data: {},
      }),
    );
    sockets[0].close({
      code: 4001,
      reason: "PEER TEXT MUST NOT ENTER DIAGNOSTICS",
    });
    const state = () =>
      page.evaluate(() => {
        const { statuses, receipts } = (window as any).tracked;
        return { statuses, receipts };
      });
    await expect
      .poll(async () => (await state()).statuses)
      .toEqual(["recovering"]);
    await page.evaluate(() => (window as any).tracked.send("not-dispatched"));
    expect((await state()).receipts).toEqual([
      { code: "disconnected", unknown: true },
      { code: "disconnected", unknown: false },
    ]);
    await page.clock.runFor(500);
    await expect.poll(() => sockets.length).toBe(2);
    expect(Object.fromEntries(new URL(sockets[1].url()).searchParams)).toEqual({
      protocol: "2",
      history_lineage: "lineage",
    });
    await page.evaluate(() => {
      const { socket } = (window as any).tracked;
      socket.reconnect();
      const a = socket.refresh();
      const b = socket.refresh();
      if (a !== b) throw Error("refreshes did not coalesce");
      void a.catch(() => {});
    });
    expect(sockets).toHaveLength(2);
    const count = finalFailure === "busy" ? 6 : 1;
    for (let attempt = 1; attempt <= count; attempt++) {
      sockets[attempt].send(
        JSON.stringify({
          v: 1,
          type: "error",
          error: { code: finalFailure, message: "Not now" },
        }),
      );
      await expect
        .poll(() =>
          diagnostics.some(
            ({ code, details }) =>
              code === finalFailure && details.attempt === 1,
          ),
        )
        .toBe(true);
      if (attempt === count) break;
      await expect
        .poll(() =>
          page.evaluate(
            () => (window as any).tracked.socket.retry !== undefined,
          ),
        )
        .toBe(true);
      const delay = Math.min(1000 * 2 ** attempt, 10000) / 2;
      await page.clock.runFor(delay);
      await expect.poll(() => sockets.length).toBe(attempt + 2);
    }
    if (finalFailure === "busy") {
      await expect.poll(() => page.evaluate(
        () => (window as any).tracked.socket.retry !== undefined,
      )).toBe(true);
      expect((await state()).statuses).toEqual(["recovering"]);
    } else {
      await expect.poll(async () => (await state()).statuses)
        .toEqual(["recovering", "forbidden"]);
      await page.clock.runFor(60_000);
      expect(sockets).toHaveLength(count + 1);
    }
    expect(
      commands.map(({ request_id, params }) => [
        request_id,
        params.operation_id,
      ]),
    ).toEqual([["original-attempt", "original-intent"]]);
    const close = diagnostics.find(
      ({ details }) => details?.close_code === 4001,
    );
    expect(close?.details).toMatchObject({
      phase: "subscribed",
      cause: "no_local_close_request",
      received_sequence: 2,
      applied_sequence: 1,
      attempt: 0,
    });
    expect(JSON.stringify(diagnostics)).not.toContain("PEER TEXT");
    if (finalFailure === "busy") {
      await page.clock.runFor(5_000);
      await expect.poll(() => sockets.length).toBe(count + 2);
      for (const frame of frames) sockets.at(-1)!.send(JSON.stringify(frame));
      await expect.poll(async () => (await state()).statuses.at(-1)).toBeNull();
      await page.evaluate(() =>
        (window as any).tracked.socket.stop("selection_replaced"),
      );
      await expect
        .poll(() =>
          diagnostics.some(
            ({ details }) =>
              details?.cause === "selection_replaced" &&
              details.phase === "subscribed",
          ),
        )
        .toBe(true);
      expect(commands).toHaveLength(1);
    }
  });
}
