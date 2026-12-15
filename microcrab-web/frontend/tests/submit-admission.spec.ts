import { expect, test } from "@playwright/test";
import { nativeBackend, nativeSnapshot } from "./native-fixture";
import { emptyPluginInventory } from "./empty-plugin-fixture";
import { connectHostUI } from "./host-fixture";

for (const [mode, timing, control] of [
  ["send", "event-first"],
  ["steer", "event-first"],
  ["queue", "event-first"],
  ["send", "unknown"],
  ["steer", "running"],
  ["send", "accepted", "new-pause"],
  ["steer", "unknown", "view-change"],
  ["queue", "accepted"],
] as const) {
  test(`${mode} exact completion after ${timing} respects ${control ?? "the original intent"}`, async ({
    page,
  }) => {
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    const method = mode === "steer" ? "turn.steer" : "turn.queue";
    const backend = await nativeBackend(page, {
      extraMethods: ["turn.steer"],
      sessionCommand: (command) => {
        if (timing !== "event-first" && command.method === method)
          return { error: { code: "outcome_unknown", message: "Lost reply" } };
      },
      inboxTurn: async (command) => {
        await held;
        return {
          id: command.params.operation_id,
          session_id: "s1",
          method: command.method,
          status: "completed",
          result: { admitted: true },
        };
      },
    });
    const reads: string[] = [];
    await page.route("**/api/v1/sessions/s1/operations/*", (route) => {
      const id = route.request().url().split("/").at(-1)!;
      reads.push(id);
      return route.fulfill({
        json: { id, method, session_id: "s1", status: timing },
      });
    });
    await emptyPluginInventory(page);
    const snapshot = backend.snapshot();
    snapshot.history_view = {
      lineage: "before-admission",
      epoch: 1,
      start_cursor: 0,
      end_cursor: 2,
      message_count: 2,
      turns: [],
    };
    snapshot.messages[1].text = Array.from(
      { length: 70 },
      (_, i) => "Paragraph " + i,
    ).join("\n\n");
    await page.goto("/#session/s1");
    await expect(
      page.getByText("Paragraph 69", { exact: true }),
    ).toBeAttached();
    await connectHostUI(page);
    if (mode !== "send") {
      snapshot.session.status = "running";
      snapshot.inbox = { active: true, paused: false, items: [] };
      backend.publish(snapshot);
      await expect(page.getByTestId("composer-stop")).toBeVisible();
    }
    const input = page.getByRole("textbox", { name: "消息", exact: true });
    const transcript = page.locator("#conversation-transcript");
    const pause = async () => {
      await transcript.evaluate((el) => {
        el.scrollTop = 300;
      });
      await expect(transcript).toHaveAttribute("data-following", "false");
    };
    await input.fill("Admit this draft once");
    await pause();
    const button =
      mode === "send"
        ? page.getByRole("button", { name: "发送 (Enter)", exact: true })
        : page.getByTestId(mode + "-input");
    await button.click();
    const commands = () =>
      backend.commands.filter((entry) => entry.method === method);
    await expect.poll(() => commands().length).toBe(1);
    const receipt = {
      id: commands()[0].params.operation_id,
      session_id: "s1",
      method,
      status: "completed",
      result: { admitted: true },
      revision: 1,
    };
    try {
      if (timing !== "event-first") {
        await expect.poll(() => reads).toEqual([receipt.id]);
        // A later frame provides an observable barrier after the open read.
        backend.event("turn", { ...receipt, id: "unrelated" });
        backend.event("session", {
          ...snapshot.session,
          title: "Read returned",
        });
        await expect(
          page.getByText("Read returned", { exact: true }).first(),
        ).toBeVisible();
        await expect(input).toHaveValue("Admit this draft once");
        await expect(transcript).toHaveAttribute("data-following", "false");
        if (control === "new-pause") {
          await transcript.hover();
          await page.mouse.wheel(0, -90);
          await expect
            .poll(() => transcript.evaluate((el) => el.scrollTop))
            .toBeLessThan(300);
        } else if (control === "view-change") {
          snapshot.history_view.lineage = "after-admission";
          backend.publish(snapshot);
          await expect(
            page.getByTestId("history-reading-changed"),
          ).toBeVisible();
        }
      }
      backend.event("turn", receipt);
      await expect(input).toHaveValue("");
      if (mode === "send")
        await expect(
          transcript.getByTestId("input-admission-status"),
        ).toHaveAttribute("data-status", "admitted");
      await expect(transcript).toHaveAttribute(
        "data-following",
        String(mode !== "queue" && !control),
      );
      if (mode !== "queue" && !control) {
        await expect
          .poll(() =>
            transcript.evaluate(
              (el) => el.scrollHeight - el.scrollTop - el.clientHeight,
            ),
          )
          .toBeLessThanOrEqual(1);
        await pause();
      }
      await input.fill("New draft");
    } finally {
      release();
    }
    backend.event("turn", receipt);
    backend.finish("After late confirmation");
    await expect(
      transcript.getByText("After late confirmation", { exact: true }),
    ).toBeAttached();
    await expect(transcript).toHaveAttribute("data-following", "false");
    await expect(input).toHaveValue("New draft");
    expect(commands()).toHaveLength(1);
    expect(reads).toEqual(timing === "event-first" ? [] : [receipt.id]);
  });
}

for (const mode of [
  "event-first",
  "snapshot-first",
  "changed-draft",
  "changed-route",
  "failed-event",
  "accepted-event",
  "wrong-method",
  "mismatched-result",
  "unknown",
] as const) {
  test(`submit admission reconciles ${mode} before a lost WS result without replay`, async ({
    page,
  }) => {
    await nativeBackend(page);
    await page.goto("/");
    const result = await page.evaluate(
      async ({ snapshot, mode }) => {
        const { AppStore } = await import("/src/state/store.ts");
        const { CommandError } = await import("/src/client/api.ts");
        const store: any = new AppStore();
        store.update({
          sessionId: "s1",
          connection: "ws",
          authSession: { authenticated: true },
          capabilities: {
            methods: ["turn.queue", "turn.get"],
            features: {},
            limits: { command_bytes: 262144 },
          },
          hostConnection: {
            projectId: "project-1",
            state: "ready",
            catalogReady: true,
          },
        });
        store.subscription = { snapshot: structuredClone(snapshot) };
        store.snapshot(structuredClone(snapshot));
        store.update({ composer: "exact admission witness" });
        const calls: string[] = [];
        let reject!: (error: Error) => void;
        let sent!: () => void;
        const dispatched = new Promise<void>((yes) => {
          sent = yes;
        });
        let operationId = "";
        store.api.request = (method: string, params: any) => {
          calls.push(method);
          if (method === "turn.get")
            return Promise.resolve({
              id: operationId,
              session_id: "s1",
              method: "turn.queue",
              status: "unknown",
            });
          operationId = params.operation_id;
          sent();
          if (mode === "mismatched-result")
            return Promise.resolve({
              id: "other-operation",
              session_id: "s1",
              method: "turn.queue",
              status: "completed",
            });
          return new Promise((_yes, no) => {
            reject = no;
          });
        };
        const pending = store.dispatch({ type: "Submit" });
        await dispatched;
        if (mode === "changed-draft")
          store.update({ composer: "new unrelated draft" });
        if (mode === "changed-route") {
          store.composerRoute++;
          store.update({ sessionId: "s2", composer: "other session draft" });
        }
        const receipt = {
          id: operationId,
          session_id: "s1",
          method: mode === "wrong-method" ? "turn.submit" : "turn.queue",
          status:
            mode === "failed-event"
              ? "failed"
              : mode === "accepted-event"
                ? "accepted"
                : "completed",
          result:
            mode === "failed-event"
              ? { error: { message: "fixture admission rejected" } }
              : { admitted: true },
          revision: 1,
        };
        if (mode === "snapshot-first")
          store.snapshot({
            ...structuredClone(snapshot),
            operations: [receipt],
          });
        else if (mode !== "unknown" && mode !== "mismatched-result")
          store.reconcileSubmission(receipt);
        const afterReceipt = {
          text: store.state.composer,
          pending: store.state.isCreatingSession,
        };
        if (mode !== "mismatched-result")
          reject(
            new CommandError("timed_out", "fixture lost result", true, true),
          );
        const admission = await pending;
        const final = {
          text: store.state.composer,
          pending: store.state.isCreatingSession,
          toast: store.state.toast,
          tracked: store.inboxTurn.hasUnknownSubmission("s1"),
        };
        store.stop();
        return { calls, afterReceipt, final, admission };
      },
      { snapshot: nativeSnapshot, mode },
    );
    const unresolved = [
      "unknown",
      "accepted-event",
      "wrong-method",
      "mismatched-result",
    ].includes(mode);
    expect(result.calls).toEqual(
      unresolved ? ["turn.queue", "turn.get"] : ["turn.queue"],
    );
    if (["event-first", "snapshot-first"].includes(mode))
      expect(result.admission).toEqual({
        status: "completed",
        sessionId: "s1",
      });
    if (unresolved || ["changed-route", "failed-event"].includes(mode))
      expect(result.admission).toBeUndefined();
    expect(result.final.text).toBe(
      mode === "changed-draft"
        ? "new unrelated draft"
        : mode === "changed-route"
          ? "other session draft"
          : unresolved || mode === "failed-event"
            ? "exact admission witness"
            : "",
    );
    expect(result.final.tracked).toBe(unresolved);
    if (!unresolved)
      expect(JSON.stringify(result.final.toast)).not.toContain(
        "发送接纳结果未知",
      );
    if (["event-first", "snapshot-first"].includes(mode))
      expect(result.final.pending).toBe(false);
    if (unresolved) expect(result.final.pending).toBe(true);
    if (mode === "failed-event") {
      expect(result.final.pending).toBe(false);
      expect(result.final.toast.text).toContain("fixture admission rejected");
    }
  });
}

test("a known submit receipt cannot become unknown because later snapshot observation fails", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async (snapshot) => {
    const { AppStore } = await import("/src/state/store.ts");
    const store: any = new AppStore();
    store.update({
      sessionId: "s1",
      connection: "ws",
      authSession: { authenticated: true },
      capabilities: {
        methods: ["turn.queue", "turn.get"],
        features: {},
        limits: {},
      },
      hostConnection: {
        projectId: "project-1",
        state: "ready",
        catalogReady: true,
      },
    });
    store.subscription = { snapshot: structuredClone(snapshot) };
    store.snapshot(structuredClone(snapshot));
    store.update({ composer: "admitted once" });
    const calls: string[] = [];
    store.api.request = async (method: string, params: any) => {
      calls.push(method);
      return {
        id: params.operation_id,
        session_id: "s1",
        method: "turn.queue",
        status: "completed",
        result: { admitted: true },
        revision: 1,
      };
    };
    await store.dispatch({ type: "Submit" });
    const final = {
      calls,
      text: store.state.composer,
      tracked: store.inboxTurn.hasUnknownSubmission("s1"),
      pending: store.state.isCreatingSession,
      toast: store.state.toast,
    };
    store.stop();
    return final;
  }, nativeSnapshot);
  expect(result.calls).toEqual(["turn.queue"]);
  expect(result.text).toBe("");
  expect(result.tracked).toBe(false);
  expect(result.pending).toBe(false);
  expect(JSON.stringify(result.toast)).not.toContain("发送接纳结果未知");
});
