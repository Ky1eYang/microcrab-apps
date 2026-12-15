import { expect, test, type Locator, type Page } from "@playwright/test";
import type { NativeMessage, NativeOperation } from "../src/client/types";
import { nativeBackend } from "./native-fixture";
import {
  binding,
  canonical,
  chunk,
  emit,
  message,
  snapshot,
  terminal,
} from "./display-graph-inputs";
import { applySnapshot } from "../src/client/projector";
import { emptyPluginInventory } from "./empty-plugin-fixture";

function rounds(start: number, count: number): NativeMessage[] {
  return Array.from({ length: count }, (_, offset) => {
    const index = start + offset;
    return [
      {
        id: `upward-user-${index}`,
        role: "user" as const,
        text: `Question ${index}`,
        parts: [],
        tool_calls: [],
        position: { epoch: 1, turn: index + 1, round: 0 },
      },
      {
        id: `upward-answer-${index}`,
        role: "assistant" as const,
        text: Array.from(
          { length: 16 },
          (_, line) => `Answer ${index}, paragraph ${line}.`,
        ).join("\n\n"),
        parts: [],
        tool_calls: [],
        position: { epoch: 1, turn: index + 1, round: 1 },
      },
    ];
  }).flat();
}

function turnReceipt(
  id: string,
  status: NativeOperation["status"],
): NativeOperation {
  return {
    version: 1,
    id,
    session_id: "s1",
    owner: "test",
    method: "turn.submit",
    payload_hash: id,
    status,
    result: null,
    revision: status === "running" ? 1 : 2,
    created_at_ms: 1,
    updated_at_ms: 2,
  };
}

async function wheelAtStart(page: Page, transcript: Locator) {
  await transcript.evaluate((element) => {
    element.scrollTop = 0;
  });
  const box = await transcript.boundingBox();
  expect(box).not.toBeNull();
  await page.mouse.move(box!.x + box!.width / 2, box!.y + 50);
  await page.mouse.wheel(0, -160);
}

test("upward scrolling reveals resident turns while preserving side navigation", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  backend.snapshot().messages = rounds(0, 6);
  await page.goto("/#session/s1");
  const transcript = page.locator("#conversation-transcript");
  const navigation = page.getByRole("navigation", { name: "轮次导航" });
  await expect(transcript.locator(".user-turn")).toHaveCount(2);
  await expect(navigation.getByRole("button")).toHaveCount(6);
  await expect(transcript.getByText("Question 0", { exact: true })).toHaveCount(
    0,
  );

  await wheelAtStart(page, transcript);
  await expect(transcript.locator(".user-turn")).toHaveCount(3);
  await expect(transcript.getByText("Question 3", { exact: true })).toHaveCount(1);
  await expect(transcript.getByText("Question 2", { exact: true })).toHaveCount(0);
  await expect(navigation.getByRole("button")).toHaveCount(6);
  const firstTurn = navigation.getByRole("button", {
    name: "第 1 轮：Question 0",
  });
  await firstTurn.focus();
  await firstTurn.press("Enter");
  await expect(
    transcript.getByText("Question 0", { exact: true }),
  ).toBeInViewport();
  await expect(
    navigation.getByRole("button", { name: "第 1 轮：Question 0" }),
  ).toHaveAttribute("aria-current", "true");
  expect(
    backend.commands.filter((command) => command.method === "session.blocks"),
  ).toHaveLength(0);
});

test("completion folds older resident Turns once, but later completion does not fold history being read", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const snapshot = backend.snapshot();
  snapshot.messages = rounds(0, 6);
  snapshot.operations = [turnReceipt("history-turn", "running")];
  // Execution statistics can arrive before Session/inbox busy metadata.
  snapshot.inbox = {
    active: false,
    paused: false,
    pending: [],
    deliveries: [],
  } as unknown as typeof snapshot.inbox;
  const statistics = {
    context: {
      scope: "current_selected_context",
      provenance: "context_budget_json_v1",
      epoch: 1,
      pending_epoch: false,
      fingerprint: "measured",
      bytes: 10,
      limit_bytes: 100,
      remaining_bytes: 90,
      categories: {
        system: 1,
        tools: 1,
        state: 1,
        user: 1,
        assistant: 1,
        tool_result: 1,
        framing: 4,
      },
      counts: {
        items: 12,
        tool_definitions: 0,
        pending_tool_calls: 0,
        state_frames: 1,
        user_messages: 6,
        assistant_messages: 6,
        tool_results: 0,
        tool_calls: 0,
        turns: 6,
        steps: 6,
      },
    },
    activity: {
      scope: "selected_context_history",
      turns: 6,
      steps: 6,
      tool_calls: 0,
      operation: null,
      execution: {
        active: true,
        started_at_ms: 1000,
        ended_at_ms: null as number | null,
        elapsed_ms: 0,
      },
    },
    usage: {
      scope: "append_only_consumption",
      main: {},
      aggregate: {},
      main_cache_hit_rate: null,
      aggregate_cache_hit_rate: null,
    },
    provider: {
      scope: "latest_main_provider_attempt",
      available: false,
      audit_sequence: null,
      latest_prompt: null,
      timing: null,
    },
    model: {
      context_window_tokens: null,
      measured_headroom_tokens: null,
      headroom_reason: "model_window_unknown",
    },
  };
  snapshot.statistics = statistics as unknown as typeof snapshot.statistics;
  await page.goto("/#session/s1");
  const transcript = page.locator("#conversation-transcript");
  await expect(transcript.locator(".user-turn")).toHaveCount(6);
  const publish = async (title: string) => {
    snapshot.session.title = title;
    snapshot.session.revision++;
    backend.publish(structuredClone(snapshot));
    await expect(page.getByText(title, { exact: true }).first()).toBeVisible();
  };
  // The previous run's completion can arrive after the next run is busy.
  snapshot.session.status = "running";
  snapshot.inbox!.active = false;
  statistics.activity.execution = {
    active: false,
    started_at_ms: 1000,
    ended_at_ms: 1500,
    elapsed_ms: 500,
  };
  await publish("Busy Session completion observed");
  await expect(transcript.locator(".user-turn")).toHaveCount(6);
  // The inbox is an independent busy signal even if Session looks idle.
  snapshot.session.status = "idle";
  snapshot.inbox!.active = true;
  statistics.activity.execution.ended_at_ms = 1600;
  await publish("Busy inbox completion observed");
  await expect(transcript.locator(".user-turn")).toHaveCount(6);
  snapshot.inbox!.active = false;
  await publish("Stale completion while idle observed");
  await expect(transcript.locator(".user-turn")).toHaveCount(6);
  // A bounded snapshot can omit the active receipt. Idle Session/inbox metadata
  // and later statistics clocks still cannot settle that exact Turn.
  snapshot.operations = [];
  snapshot.inbox!.active = false;
  statistics.activity.execution = {
    active: false,
    started_at_ms: 1000,
    ended_at_ms: 2000,
    elapsed_ms: 1000,
  };
  await publish("Active Turn with idle metadata and stale statistics");
  await expect(transcript.locator(".user-turn")).toHaveCount(6);
  snapshot.operations = [turnReceipt("history-turn", "completed")];
  backend.publish(snapshot);
  await expect(transcript.locator(".user-turn")).toHaveCount(2);
  const navigation = page.getByRole("navigation", { name: "轮次导航" });
  await navigation.getByRole("button", { name: "第 1 轮：Question 0" }).click();
  const first = transcript.getByText("Question 0", { exact: true });
  await expect(first).toBeInViewport();
  await expect(transcript.locator(".user-turn")).toHaveCount(6);
  const before = (await first.boundingBox())!.y;
  snapshot.messages = rounds(0, 7);
  snapshot.operations = [turnReceipt("history-next-turn", "running")];
  snapshot.inbox!.active = true;
  statistics.activity.execution = {
    active: true,
    started_at_ms: 3000,
    ended_at_ms: null,
    elapsed_ms: 0,
  };
  backend.publish(snapshot);
  await expect(transcript.locator(".user-turn")).toHaveCount(7);
  snapshot.inbox!.active = false;
  snapshot.operations = [turnReceipt("history-next-turn", "completed")];
  statistics.activity.execution = {
    active: false,
    started_at_ms: 3000,
    ended_at_ms: 4000,
    elapsed_ms: 1000,
  };
  backend.publish(snapshot);
  await expect(transcript.locator(".user-turn")).toHaveCount(7);
  await expect(first).toBeInViewport();
  expect(Math.abs((await first.boundingBox())!.y - before)).toBeLessThan(3);
  await page
    .getByRole("button", { name: "滚动回最新消息", exact: true })
    .click();
  backend.publish(snapshot);
  await expect(transcript.locator(".user-turn")).toHaveCount(7);
});

test("one 64-message page reveals just the closest earlier Turn and preserves the anchor", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const prefix = [
    ...rounds(0, 2),
    ...rounds(3, 1),
    ...Array.from({ length: 58 }, (_, index): NativeMessage => ({
      id: `upward-extra-${index}`,
      role: "assistant",
      text: `Extra reply ${index}`,
      parts: [],
      tool_calls: [],
    })),
  ];
  backend.snapshot().messages = rounds(4, 2);
  backend.snapshot().messages_truncated = true;
  backend.snapshot().next_cursor = prefix.length;
  backend.snapshot().history_view = {
    lineage: "upward-lineage",
    epoch: 1,
    start_cursor: prefix.length,
    end_cursor: prefix.length + 4,
    message_count: prefix.length + 4,
    turns: [],
  };
  const requests: Record<string, unknown>[] = [];
  let release: (() => void) | undefined;
  backend.handleBlocks((params) => {
    requests.push(params);
    return new Promise((resolve) => {
      release = () =>
        resolve({
          items: prefix,
          truncated: false,
          next_cursor: null,
          history_view: {
            lineage: "upward-lineage",
            epoch: 1,
            start_cursor: 0,
            end_cursor: prefix.length,
            message_count: prefix.length + 4,
            turns: [],
          },
        });
    });
  });
  await page.goto("/#session/s1");
  const transcript = page.locator("#conversation-transcript");
  const navigation = page.getByRole("navigation", { name: "轮次导航" });
  await expect(transcript.locator(".user-turn")).toHaveCount(2);
  await expect(navigation.getByRole("button")).toHaveCount(3);
  expect(requests).toHaveLength(0);

  await wheelAtStart(page, transcript);
  await expect.poll(() => requests.length).toBe(1);
  await expect
    .poll(() => transcript.evaluate((element) => element.scrollTop))
    .toBe(0);
  const anchor = transcript
    .locator(".user-turn")
    .filter({ hasText: "Question 4" });
  const before = await anchor.boundingBox();
  expect(before).not.toBeNull();
  // Further upward gestures while the page is outstanding must share its load.
  await page.mouse.wheel(0, -160);
  await page.mouse.wheel(0, -160);
  await page.mouse.wheel(0, -160);
  expect(requests).toHaveLength(1);
  expect(requests[0].before_cursor).toBe(64);
  expect(requests[0].limit).toBe(64);

  release!();
  await expect(transcript.locator(".user-turn")).toHaveCount(3);
  await expect(transcript.getByText("Question 3", { exact: true })).toHaveCount(1);
  await expect(transcript.getByText("Question 1", { exact: true })).toHaveCount(0);
  await expect(navigation.getByRole("button")).toHaveCount(5);
  await expect
    .poll(async () => Math.abs((await anchor.boundingBox())!.y - before!.y))
    .toBeLessThan(3);
  await transcript.locator(".transcript-history-fold-btn").dispatchEvent("click");
  await expect(transcript.locator(".user-turn")).toHaveCount(4);
  await expect(transcript.getByText("Question 1", { exact: true })).toHaveCount(1);
  await expect(transcript.getByText("Question 0", { exact: true })).toHaveCount(0);
  // Navigating remains available after prepending and its turn indexes update.
  const firstTurn = navigation.getByRole("button", {
    name: "第 1 轮：Question 0",
  });
  await firstTurn.focus();
  await firstTurn.press("Enter");
  await expect(
    transcript.getByText("Question 0", { exact: true }),
  ).toBeInViewport();
  await page.mouse.wheel(0, -160);
  expect(requests).toHaveLength(1);
});

test("a prior page precedes retained graph rows and a new suffix follows unbound output", () => {
  const first = message("first", "user", "first");
  const resident = message("resident", "user", "resident");
  const newer = message("newer", "user", "newer");
  const before = applySnapshot(snapshot([resident]));
  emit(before, canonical(1, "resident-row", null, resident));
  emit(before, chunk(2, "live", "unknown-parent", "text", "preview"));
  const page = snapshot([first, resident, newer]);
  const joined = applySnapshot(page, before);
  const expected = ["first", "resident", "preview", "newer"];
  expect(joined.blocks.map((block) => block.payload.text)).toEqual(expected);
  expect(
    applySnapshot(page, joined).blocks.map((block) => block.payload.text),
  ).toEqual(expected);
});

test("an older page joins the resident window before a live preview and its final answer", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  await emptyPluginInventory(page);
  const snapshot = backend.snapshot();
  const messages = rounds(0, 39).map((message) => ({
    ...message,
    canonical_source_id: `source:${message.id}`,
    text:
      message.role === "user"
        ? message.text
        : `Answer ${message.position!.turn - 1}`,
  }));
  const start = 12;
  const view = {
    lineage: "live-paging",
    epoch: 1,
    start_cursor: start,
    end_cursor: 76,
    message_count: 76,
    turns: [],
  };
  snapshot.messages = messages.slice(start, 76);
  snapshot.history_view = view;
  snapshot.messages_truncated = true;
  snapshot.next_cursor = start;
  const reads: Record<string, unknown>[] = [];
  backend.handleBlocks((params) => {
    reads.push(params);
    return {
      items: messages.slice(0, start),
      truncated: false,
      next_cursor: null,
      history_view: {
        ...snapshot.history_view!,
        start_cursor: 0,
        end_cursor: start,
      },
    };
  });
  await page.goto("/#session/s1");
  const transcript = page.locator("#conversation-transcript");
  const users = transcript.locator(".user-turn");
  const row = (text: string) => transcript.getByText(text, { exact: true });
  await expect(users).toHaveCount(2);
  snapshot.session.status = "running";
  snapshot.messages.push(messages[76]);
  snapshot.history_view = { ...view, end_cursor: 77, message_count: 77 };
  snapshot.operations = [turnReceipt("turn", "running")];
  backend.publish(snapshot);
  await expect(users).toHaveCount(3);
  const emit = (record: ReturnType<typeof chunk>) =>
    backend.event("model_observation", {
      ...record.event,
      live_revision: record.sequence,
      attempt_id: record.attempt_id,
      epoch: 1,
      turn: 39,
      round: 1,
    });
  emit(chunk(1, "preview", "unloaded-parent", "text", "In flight"));
  await expect(row("In flight")).toHaveCount(1);
  const expand = transcript.getByRole("button", {
    name: "展开上一轮",
    exact: true,
  });
  // Clicking an offscreen button would scroll to the start and then click,
  // each a separate request to reveal a turn. Use one gesture per step.
  const box = (await transcript.boundingBox())!;
  for (let i = 0; i < 30; i++) {
    const top = await transcript.evaluate((el) => el.scrollTop);
    if (top === 0 || top > 48) {
      await page.mouse.move(box.x + box.width / 2, box.y + 50);
      await page.mouse.wheel(0, -Math.max(1, Math.ceil(top)));
    } else {
      const button = (await expand.boundingBox())!;
      expect(button.y + button.height).toBeGreaterThan(box.y);
      await page.mouse.click(button.x + button.width / 2, button.y + button.height - 2);
    }
    await expect(users).toHaveCount(i + 4);
  }
  expect(reads).toEqual([]);
  const anchor = row("Question 6");
  const before = await anchor.evaluate((node) => {
    node.closest("#conversation-transcript")!.scrollTop = 0;
    return node.getBoundingClientRect().top;
  });
  await expect(row("Question 5")).toHaveCount(1);
  await expect(users).toHaveCount(34);
  await expect(users.locator("p")).toHaveText(
    Array.from({ length: 34 }, (_, index) => "Question " + (index + 5)),
  );
  await expect(row("Question 4")).toHaveCount(0);
  await expect(row("Question 38")).toHaveCount(1);
  await expect(row("Answer 37")).toHaveCount(1);
  await expect(row("In flight")).toHaveCount(1);
  await expect
    .poll(async () => Math.abs((await anchor.boundingBox())!.y - before))
    .toBeLessThanOrEqual(2);
  const answer = { ...messages[77], text: "In flight finished" };
  emit(
    chunk(2, "preview", "unloaded-parent", "text", " finished", {
      first: 1,
      offset: 9,
      head: false,
    }),
  );
  emit(terminal(3, 0, answer.text.length));
  emit(binding(4, ["preview"], answer));
  snapshot.session.status = "idle";
  snapshot.operations = [turnReceipt("turn", "completed")];
  snapshot.messages.push(answer);
  snapshot.history_view = { ...view, end_cursor: 78, message_count: 78 };
  backend.publish(snapshot);
  await expect(page.getByTestId("composer-stop")).toHaveCount(0);
  await expect(row(answer.text)).toHaveCount(1);
  await expect(transcript.locator(".assistant-turn").last()).toContainText(
    answer.text,
  );
  await expect(row("In flight")).toHaveCount(0);
  await expect(transcript).toHaveAttribute("data-following", "false");
  await expect(users).toHaveCount(34);
  await expect
    .poll(async () => Math.abs((await anchor.boundingBox())!.y - before))
    .toBeLessThanOrEqual(2);
  expect(reads).toEqual([
    expect.objectContaining({
      before_cursor: start,
      before_message_id: messages[start].id,
      limit: 64,
      lineage: view.lineage,
    }),
  ]);
});

for (const interruption of ["none", "cursor", "stale_history", "frame_too_large"] as const) {
  test(`one remote gesture traces a long Turn (${interruption})`, async ({ page }) => {
    const backend = await nativeBackend(page);
    const snapshot = backend.snapshot();
    const longTurn = [rounds(1, 1)[0], ...Array.from({ length: 580 }, (_, index): NativeMessage => ({
      id: `long-turn-${index}`,
      role: "assistant",
      text: `Long Turn reply ${index}`,
      parts: [],
      tool_calls: [],
    }))];
    const prefix = [...rounds(0, 1), ...longTurn];
    const retained = rounds(2, 2);
    const view = {
      lineage: "long-turn-lineage",
      epoch: 1,
      start_cursor: prefix.length,
      end_cursor: prefix.length + retained.length,
      message_count: prefix.length + retained.length,
      turns: [],
    };
    snapshot.messages = retained;
    snapshot.history_view = view;
    snapshot.messages_truncated = true;
    snapshot.next_cursor = prefix.length;
    const requests: Record<string, unknown>[] = [];
    let allowRetry = false;
    backend.handleBlocks((params) => {
      requests.push(params);
      const end = Number(params.before_cursor);
      const start = Math.max(0, end - 64);
      if (requests.length === 2 && !allowRetry) {
        if (interruption === "cursor") {
          return {
            items: prefix.slice(end, end + 64),
            history_view: { ...view, start_cursor: end, end_cursor: end + 64 },
            truncated: true,
            next_cursor: end,
          };
        }
        if (interruption !== "none") {
          return { error: { code: interruption, message: `Read failed: ${interruption}` } };
        }
      }
      return {
        items: prefix.slice(start, end),
        history_view: { ...view, start_cursor: start, end_cursor: end },
        truncated: start !== 0,
        next_cursor: start || null,
      };
    });
    await page.goto("/#session/s1");
    const transcript = page.locator("#conversation-transcript");
    const earlier = transcript.getByTestId("conversation-load-earlier");
    await expect(transcript.locator(".user-turn")).toHaveCount(2);
    await earlier.click();
    if (interruption !== "none") {
      const error = page.locator(".toast-body");
      if (interruption === "cursor") await expect(error).toBeVisible();
      else await expect(error).toContainText(`Read failed: ${interruption}`);
      expect(requests).toHaveLength(2);
      expect(backend.sessionSockets).toHaveLength(1);
      await expect(transcript.locator(".user-turn")).toHaveCount(2);
      await expect(transcript.getByText("Long Turn reply 579", { exact: true })).toHaveCount(0);
      allowRetry = true;
      await earlier.click();
      expect(requests[2].before_cursor).toBe(requests[1].before_cursor);
      expect(requests[2].before_message_id).toBe(requests[1].before_message_id);
    }
    await expect(transcript.locator(".user-turn")).toHaveCount(3);
    await expect(transcript.getByText("Question 1", { exact: true })).toHaveCount(1);
    await expect(transcript.getByText("Question 0", { exact: true })).toHaveCount(0);
    await expect(transcript.getByText("Long Turn reply 579", { exact: true })).toHaveCount(1);
    const cursors = Array.from({ length: 10 }, (_, index) => prefix.length - 64 * index);
    if (interruption !== "none") cursors.splice(1, 0, cursors[1]);
    expect(requests.map((request) => request.before_cursor)).toEqual(cursors);
    expect(requests.every((request) => request.limit === 64 && request.lineage === view.lineage)).toBe(true);
  });
}
