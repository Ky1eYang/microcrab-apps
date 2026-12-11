import { expect, test } from "@playwright/test";
import type { NativeMessage, NativeSnapshot } from "../src/client/types";
import { nativeBackend } from "./native-fixture";

function rounds(
  start: number,
  count: number,
  branch = "main",
): NativeMessage[] {
  return Array.from({ length: count }, (_, offset) => {
    const turn = start + offset;
    return [
      {
        id: `${branch}-u-${turn}`,
        role: "user" as const,
        text: `${branch} question ${turn}`,
        parts: [],
        tool_calls: [],
        position: { epoch: 0, turn: turn + 1, round: 0 },
      },
      {
        id: `${branch}-a-${turn}`,
        role: "assistant" as const,
        text: `${branch} answer ${turn}`,
        parts: [],
        tool_calls: [],
        position: { epoch: 0, turn: turn + 1, round: 1 },
      },
    ];
  }).flat();
}

function select(
  snapshot: NativeSnapshot,
  start: number,
  count: number,
  lineage = "selected",
  branch = "main",
) {
  snapshot.messages = rounds(start, count, branch);
  snapshot.messages_truncated = start > 0;
  snapshot.next_cursor = start * 2 || null;
  snapshot.history = { checkpoint_id: `${lineage}-${start + count}` };
  snapshot.history_view = {
    lineage,
    epoch: 0,
    start_cursor: start * 2,
    end_cursor: (start + count) * 2,
    message_count: (start + count) * 2,
    turns: [],
  };
}

/** The session.blocks failure for a boundary the selected history lost. */
function stale() {
  return {
    error: {
      code: "stale_history",
      message: "The selected history no longer contains this page boundary",
    },
  };
}

function earlier(page: import("@playwright/test").Page) {
  return page
    .getByRole("navigation", { name: "轮次导航" })
    .getByRole("button", {
      name: "加载更早消息",
      exact: true,
    });
}

test("a stale conversation boundary ends the gesture and retains the selected history", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const snapshot = backend.snapshot();
  select(snapshot, 2, 2, "old", "old");
  const requests: Record<string, unknown>[] = [];
  backend.handleBlocks((params) => {
    requests.push(params);
    select(snapshot, 1, 2, "new", "new");
    return stale();
  });
  await page.goto("/#session/s1");
  const editor = page.getByRole("textbox", { name: "消息", exact: true });
  await editor.fill("Keep this draft");
  await earlier(page).click();
  await expect(page.locator(".toast-body")).toContainText("The selected history no longer contains this page boundary");
  const transcript = page.locator("#conversation-transcript");
  await expect(transcript.getByText("old question 2", { exact: true })).toBeVisible();
  await expect(transcript.getByText("new question 0", { exact: true })).toHaveCount(0);
  await expect(editor).toHaveValue("Keep this draft");
  expect(requests).toHaveLength(1);
  expect(requests[0].lineage).toBe("old");
  expect(backend.sessionSockets).toHaveLength(1);
});

test("a failed earlier read retains the loaded prefix for an explicit retry", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const snapshot = backend.snapshot();
  select(snapshot, 4, 2);
  const requests: Record<string, unknown>[] = [];
  backend.handleBlocks((params) => {
    requests.push(params);
    if (requests.length === 2) return stale();
    const start = requests.length === 1 ? 2 : 0;
    return {
      items: rounds(start, 2),
      truncated: start > 0,
      next_cursor: start * 2 || null,
      history_view: {
        ...snapshot.history_view,
        start_cursor: start * 2,
        end_cursor: (start + 2) * 2,
      },
    };
  });
  await page.goto("/#session/s1");
  const transcript = page.locator("#conversation-transcript");
  const reveal = transcript.locator(".transcript-history-fold-btn");
  await earlier(page).click();
  await expect(transcript.getByText("main question 3", { exact: true })).toHaveCount(1);
  await expect(transcript.getByText("main question 2", { exact: true })).toHaveCount(0);
  await reveal.click();
  await expect(transcript.getByText("main question 2", { exact: true })).toHaveCount(1);
  expect(requests).toHaveLength(1);
  await earlier(page).click();
  await expect(page.locator(".toast-body")).toContainText("The selected history no longer contains this page boundary");
  expect(requests).toHaveLength(2);
  await earlier(page).click();
  await expect(transcript.getByText("main question 1", { exact: true })).toHaveCount(1);
  await expect(transcript.getByText("main question 0", { exact: true })).toHaveCount(0);
  expect(requests).toHaveLength(3);
  expect(requests[2]).toEqual(requests[1]);
  expect(requests[2].before_message_id).toBe("main-u-2");
  expect(requests[2].lineage).toBe("selected");
});

test("persistent stale boundaries stop after one refresh and retain localized feedback", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  select(backend.snapshot(), 2, 2);
  let requests = 0;
  backend.handleBlocks(() => {
    requests++;
    return stale();
  });
  await page.goto("/#session/s1");
  await page.getByRole("tab", { name: "轨迹", exact: true }).click();
  await page.getByTestId("trajectory-load-older").click();
  await expect(page.locator(".toast-body")).toContainText("历史位置仍在变化");
  expect(requests).toBe(2);
  expect(backend.sessionSockets).toHaveLength(2);
  await page.getByRole("tab", { name: "对话", exact: true }).click();
  await expect(
    page
      .locator("#conversation-transcript")
      .getByText("main question 2", { exact: true }),
  ).toBeVisible();
});

for (const rejected of [false, true]) {
  test(`a late ${rejected ? "stale rejection" : "page"} cannot restore a departed subscription`, async ({
    page,
  }) => {
    const backend = await nativeBackend(page);
    const snapshot = backend.snapshot();
    select(snapshot, 2, 2);
    let pending: ((page: unknown) => void) | undefined;
    backend.handleBlocks(
      () =>
        new Promise((resolve) => {
          pending = resolve;
        }),
    );
    await page.goto("/#session/s1");
    await earlier(page).click();
    await expect.poll(() => !!pending).toBe(true);
    await page.getByRole("button", { name: "新对话", exact: true }).click();
    if (rejected) pending!(stale());
    else
      pending!({
        items: rounds(0, 2),
        truncated: false,
        next_cursor: null,
        history_view: {
          ...snapshot.history_view,
          start_cursor: 0,
          end_cursor: 4,
        },
      });
    await page.waitForLoadState("networkidle");
    await expect(page).not.toHaveURL(/#session\//);
    await expect(
      page
        .locator("#conversation-transcript")
        .getByText("main question 0", { exact: true }),
    ).toHaveCount(0);
    await expect(page.locator(".toast-body")).toHaveCount(0);
    expect(backend.sessionSockets).toHaveLength(1);
  });
}
