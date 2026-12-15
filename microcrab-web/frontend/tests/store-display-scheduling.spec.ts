import { expect, test } from "@playwright/test";
import { nativeBackend, nativeSnapshot } from "./native-fixture";

test("store does not publish conversations for unrelated patches and retires a gapped receive generation once", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async (snapshot) => {
    const { AppStore } = await import("/src/state/store.ts");
    const { applySnapshot } = await import("/src/client/projector.ts");
    const store = new AppStore();
    const internal = store as any;
    store.update({ transcript: applySnapshot(snapshot) });
    let publications = 0;
    const commit = store.conversation.commit.bind(store.conversation);
    store.conversation.commit = ((...args: any[]) => {
      publications++;
      return (commit as any)(...args);
    }) as typeof store.conversation.commit;
    store.update({ toast: { text: "notice", kind: "warn", generation: 1 } });
    store.update({ auditRevision: 1 });
    const unrelated = publications;
    const subscription = {
      subscription_id: "sub",
      generation: "gen",
      sequence: 0,
      snapshot,
    };
    internal.subscription = subscription;
    let reconnects = 0;
    internal.sessionSocket = {
      reconnect: () => {
        reconnects++;
      },
    };
    const event = (sequence: number, name: string, data: unknown) => ({
      v: 1,
      type: "event",
      subscription_id: "sub",
      generation: "gen",
      sequence,
      session_id: snapshot.session.id,
      event: name,
      data,
    });
    // First complete page is accepted, then one gap must retire all remaining
    // old-generation work without falsely receiving the second page.
    internal.receive(event(1, "model_observation", {
      display_graph_version: 1, live_revision: 1, attempt_id: "one", phase: "text_delta",
    }), 1024);
    internal.receive(event(3, "audit.available", {}), 128);
    internal.receive(event(4, "audit.available", {}), 128);
    await new Promise((resolve) => setTimeout(resolve, 40));
    const oldSequence = subscription.sequence;
    const remaining = internal.receiveQueue.length;
    // Old socket callbacks are also fenced until a NEW subscription commits.
    internal.receive(event(5, "audit.available", {}), 128);
    const afterOldCallback = reconnects;
    internal.subscription = {
      ...subscription,
      generation: "next",
      sequence: 0,
    };
    internal.receive({
      ...event(1, "audit.available", {}),
      generation: "next",
    }, 128);
    return {
      unrelated,
      reconnects,
      afterOldCallback,
      oldSequence,
      remaining,
      auditRevision: store.state.auditRevision,
    };
  }, nativeSnapshot);
  expect(result).toMatchObject({
    unrelated: 0,
    reconnects: 1,
    afterOldCallback: 1,
    oldSequence: 1,
    remaining: 0,
    auditRevision: 2,
  });
});

test("reconnect diagnostic streak preserves first cause, suppresses repetition and reports recovery", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async () => {
    const { TransportDiagnosticStreak } =
      await import("/src/client/transport-diagnostics.ts");
    const warnings: unknown[] = [],
      recoveries: unknown[] = [];
    const warn = console.warn,
      info = console.info;
    console.warn = (...args) => {
      warnings.push(args);
    };
    console.info = (...args) => {
      recoveries.push(args);
    };
    try {
      const streak = new TransportDiagnosticStreak("test_socket");
      for (let attempt = 0; attempt < 5; attempt++)
        streak.failure("close", {
          code: "disconnected",
          message:
            attempt === 0 ? "First socket failure" : "Later socket failure",
          details: {
            close_code: 1006,
            phase: "established",
            attempt,
            capability: "never-log",
          },
        });
      streak.recovered();
      return { warnings, recoveries };
    } finally {
      console.warn = warn;
      console.info = info;
    }
  });
  expect(result.warnings).toHaveLength(1);
  expect(result.recoveries).toHaveLength(1);
  expect(JSON.stringify(result.recoveries)).toContain('"suppressed_count":4');
  expect(JSON.stringify(result.recoveries)).toContain("First socket failure");
  expect(JSON.stringify(result)).not.toContain("Later socket failure");
  expect(JSON.stringify(result)).not.toContain("never-log");
});

test("a bounded preview burst keeps ordered runtime events connected", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async (snapshot) => {
    const { AppStore } = await import("/src/state/store.ts");
    const { applySnapshot } = await import("/src/client/projector.ts");
    const store = new AppStore();
    const internal = store as any;
    store.update({ transcript: applySnapshot(snapshot) });
    const subscription = {
      subscription_id: "sub",
      generation: "gen",
      sequence: 0,
      snapshot,
    };
    internal.subscription = subscription;
    let reconnects = 0;
    internal.sessionSocket = { reconnect: () => reconnects++ };
    const send = (sequence: number, event: string, data: object, bytes: number) =>
      internal.receive({
        v: 1,
        type: "event",
        subscription_id: "sub",
        generation: "gen",
        sequence,
        session_id: snapshot.session.id,
        event,
        data,
      }, bytes);
    const pageCount = 530;
    for (let position = 1; position <= pageCount; position++) {
      send(position, "model_observation", {
        display_graph_version: 1, phase: "text_delta", live_revision: position, attempt_id: "active",
      }, 1024);
    }
    send(pageCount + 1, "audit.available", {}, 128);
    const deadline = performance.now() + 2000;
    while (internal.receiveQueue.length && performance.now() < deadline)
      await new Promise((resolve) => setTimeout(resolve, 10));
    return {
      reconnects,
      sequence: subscription.sequence,
      watermark: store.state.transcript.displayReplay?.watermark,
      auditRevision: store.state.auditRevision,
    };
  }, nativeSnapshot);
  expect(result).toEqual({
    reconnects: 0,
    sequence: 531,
    watermark: 530,
    auditRevision: 1,
  });
});

test("graph deltas share a projection before the next ordered control event", async ({ page }) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async (native) => {
    const { AppStore } = await import("/src/state/store.ts");
    const { applySnapshot } = await import("/src/client/projector.ts");
    const { displayProjectionWork } = await import("/src/client/display-graph.ts");
    const { chunk } = await import("/tests/display-graph-inputs.ts");
    const store = new AppStore();
    const internal = store as any;
    const snapshot = {
      ...native,
      session: { ...native.session, status: "running" as const },
    };
    store.update({ transcript: applySnapshot(snapshot) });
    const subscription = {
      subscription_id: "sub",
      generation: "gen",
      sequence: 0,
      snapshot,
    };
    internal.subscription = subscription;
    const send = (sequence: number, event: string, data: object) =>
      internal.receive({
        v: 1,
        type: "event",
        subscription_id: "sub",
        generation: "gen",
        sequence,
        session_id: snapshot.session.id,
        event,
        data,
      }, 1024);
    const before = displayProjectionWork.compositions;
    for (let index = 0; index < 20; index++) {
      const record = chunk(index + 1, "live", null, "text", "x", {
        offset: index,
        first: 1,
        head: index === 0,
      });
      send(index + 1, "model_observation", {
        ...record.event,
        live_revision: record.sequence,
        attempt_id: record.attempt_id,
      });
    }
    const immediatelyApplied = subscription.sequence;
    send(21, "audit.available", {});
    const deadline = performance.now() + 2000;
    while (internal.receiveQueue.length && performance.now() < deadline)
      await new Promise((resolve) => setTimeout(resolve, 10));
    return {
      immediatelyApplied,
      sequence: subscription.sequence,
      auditRevision: store.state.auditRevision,
      text: store.state.transcript.blocks.find((block: { id: string }) => block.id === "live")?.payload.text,
      compositions: displayProjectionWork.compositions - before,
    };
  }, nativeSnapshot);
  expect(result).toMatchObject({
    immediatelyApplied: 0,
    sequence: 21,
    auditRevision: 1,
    text: "x".repeat(20),
  });
  expect(result.compositions).toBeLessThan(20);
});
