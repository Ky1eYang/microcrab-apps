import { expect, test, type Page } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

async function liveToolGroup(page: Page, partial: boolean | "overlap" = false) {
  const backend = await nativeBackend(page);
  const snapshot = backend.snapshot();
  const position = { epoch: 0, turn: 1, round: 1 };
  snapshot.session.status = "running";
  snapshot.inbox = { items: [], active: true, paused: false };
  snapshot.messages = [
    {
      id: "group-user",
      role: "user",
      text: "Inspect tool completion",
      parts: [],
      tool_calls: [],
      position: { ...position, round: 0 },
    },
    {
      id: "group-assistant",
      role: "assistant",
      text: "",
      parts: [],
      tool_calls: [{ id: "group-call", name: "read_group", arguments: {} }],
      position,
    },
  ];
  if (partial === "overlap") {
    const call = snapshot.messages[1];
    snapshot.messages.push(
      { ...call, id: "separator", text: "Another group", tool_calls: [] },
      { ...call, id: "restored-copy" },
    );
  }
  if (partial) {
    snapshot.history_view = {
      lineage: "partial-tool-group",
      epoch: 0,
      start_cursor: 0,
      end_cursor: snapshot.messages.length,
      message_count: snapshot.messages.length,
      turns: [
        {
          epoch: 0,
          turn: 1,
          tool_calls: 2,
          ordinary_tool_calls: 2,
          delegate_calls: 0,
        },
      ],
    };
  }
  await page.goto("/#session/s1");
  const groups = page.getByTestId("tool-group");
  if (partial === "overlap") await expect(groups).toHaveCount(2);
  const group = partial === "overlap" ? groups.last() : groups;
  const header = group.locator(".tool-accordion-group-header");
  const row = group.getByTestId("tool-row");
  const glyph = (status: string) =>
    group.locator(`.tool-group-glyph[data-status="${status}"]`);
  await expect(header).toHaveAttribute("aria-expanded", "true");
  const phase = (phase: "started" | "cancelling" | "completed" | "failed") =>
    backend.event("tool", {
      ...position,
      operation_id: "group-operation",
      call_id: "group-call",
      name: "read_group",
      phase,
      ...(phase === "completed" || phase === "failed"
        ? { result: "Fixture output" }
        : {}),
    });
  return { group, header, row, glyph, phase };
}

test("busy Session loses its group spinner and automatic disclosure after success", async ({
  page,
}) => {
  const { group, header, glyph, phase } = await liveToolGroup(page);
  await expect(glyph("running")).toHaveCount(0);
  phase("started");
  await expect(group).toHaveAttribute("data-status", "running");
  await expect(glyph("running")).toBeVisible();
  phase("completed");
  await expect(group).toHaveAttribute("data-status", "succeeded");
  await expect(glyph("running")).toHaveCount(0);
  await expect(header).toHaveAttribute("aria-expanded", "false");
  await expect(page.getByTestId("composer-stop")).toBeVisible();
});

test("cancelling still spins and failure remains visible after the group collapses", async ({
  page,
}) => {
  const { group, header, row, glyph, phase } = await liveToolGroup(page);
  phase("started");
  await expect(row).toHaveAttribute("data-status", "running");
  phase("cancelling");
  await expect(row).toHaveAttribute("data-status", "cancelling");
  await expect(group).toHaveAttribute("data-status", "running");
  await expect(glyph("running")).toBeVisible();
  phase("failed");
  await expect(header).toHaveAttribute("aria-expanded", "false");
  await expect(group).toHaveAttribute("data-status", "failed");
  await expect(glyph("running")).toHaveCount(0);
  await expect(glyph("failed")).toBeVisible();
});

test("explicit expansion remains after tool completion", async ({ page }) => {
  const { group, header, row, phase } = await liveToolGroup(page);
  phase("started");
  await expect(group).toHaveAttribute("data-status", "running");
  await header.click();
  await expect(header).toHaveAttribute("aria-expanded", "false");
  await header.click();
  await page.getByTestId("composer").locator("textarea").focus();
  phase("completed");
  await expect(row).toHaveAttribute("data-status", "succeeded");
  await expect(header).toHaveAttribute("aria-expanded", "true");
});

test("focused tool row remains open after completion", async ({ page }) => {
  const { group, header, row, phase } = await liveToolGroup(page);
  phase("started");
  await expect(group).toHaveAttribute("data-status", "running");
  await row.click();
  await expect(row).toBeFocused();
  await expect(row).toHaveAttribute("aria-expanded", "true");
  phase("completed");
  await expect(row).toHaveAttribute("data-status", "succeeded");
  await expect(header).toHaveAttribute("aria-expanded", "true");
  await expect(row).toHaveAttribute("aria-expanded", "true");
  await expect(row).toBeFocused();
});

for (const reading of ["row focus", "text selection"] as const) {
  test(`${reading} protects an automatically expanded tool group`, async ({
    page,
  }) => {
    const { group, header, row, phase } = await liveToolGroup(page);
    phase("started");
    await expect(group).toHaveAttribute("data-status", "running");
    await expect(row).toHaveAttribute("aria-expanded", "false");
    if (reading === "row focus") {
      await row.focus();
      await expect(row).toBeFocused();
    } else {
      await row.locator(".tool-name").evaluate((name) => {
        name.ownerDocument.getSelection()!.selectAllChildren(name);
      });
    }
    phase("completed");
    await expect(group).toHaveAttribute("data-status", "succeeded");
    await expect(header).toHaveAttribute("aria-expanded", "true");
  });
}

test("finishing the loaded calls keeps a partial group open", async ({
  page,
}) => {
  const { group, header, row, phase } = await liveToolGroup(page, true);
  phase("started");
  await expect(group).toHaveAttribute("data-status", "running");
  phase("completed");
  await expect(row).toHaveAttribute("data-status", "succeeded");
  await expect(header).toHaveAttribute("aria-expanded", "true");
});

test("two presentations of one call cannot complete a two-call turn", async ({
  page,
}) => {
  const { group, header, phase } = await liveToolGroup(page, "overlap");
  phase("started");
  await expect(group).toHaveAttribute("data-status", "running");
  phase("completed");
  await expect(group).toHaveAttribute("data-status", "succeeded");
  await expect(header).toHaveAttribute("aria-expanded", "true");
});

test("native request-start records keep consecutive tool rounds in one accordion until visible text", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  backend.snapshot().messages = [
    {
      id: "user",
      role: "user",
      text: "Inspect tools",
      parts: [],
      tool_calls: [],
      position: { epoch: 0, turn: 1, round: 0 },
    },
  ];
  await page.goto("/#session/s1");
  await expect(page.getByTestId("chat-message")).toContainText([
    "Inspect tools",
  ]);
  const observe = (round: number, phase: string, extra = {}) =>
    backend.event("model_observation", {
      operation_id: "turn",
      call_id: `request-${round}`,
      epoch: 0,
      turn: 1,
      round,
      phase,
      ...extra,
    });
  for (const round of [1, 2, 3]) {
    observe(round, "started");
    observe(round, "tool_call_delta", {
      index: 0,
      id: `call-${round}`,
      name: `read_${round}`,
      arguments: JSON.stringify({
        command:
          "Get-Content frontend/src/features/popups/ProjectSettingsDialog.tsx | Select-String -Pattern permission -Context 5,50 ".repeat(
            8,
          ),
      }),
    });
    observe(round, "validated", { text: "" });
  }
  const accordions = page.locator(".tool-accordion-group");
  await expect(accordions).toHaveCount(1);
  await expect(accordions.first()).toContainText("工具调用 3 次");
  const assertFullWidth = async () => {
    await expect
      .poll(async () => {
        return accordions.first().evaluate((element) => {
          const rect = element.getBoundingClientRect();
          const row = element
            .closest(".assistant-turn")!
            .getBoundingClientRect();
          const content = element
            .closest(".transcript-inner")!
            .getBoundingClientRect();
          const composer = document
            .querySelector(".home-composer-box")!
            .getBoundingClientRect();
          return (
            row.width > 200 &&
            Math.abs(rect.width - row.width) <= 2 &&
            Math.abs(rect.width - content.width) <= 2 &&
            (innerWidth < 768
              ? composer.width <= content.width &&
                content.width - composer.width <= 32
              : Math.abs(rect.width - composer.width) <= 2) &&
            rect.left >= content.left - 1 &&
            rect.right <= content.right + 1 &&
            document.documentElement.scrollWidth <= innerWidth
          );
        });
      })
      .toBe(true);
  };
  for (const width of [1920, 1440, 390]) {
    await page.setViewportSize({ width, height: 919 });
    await assertFullWidth();
  }
  await page.setViewportSize({ width: 1440, height: 1000 });
  const groupHeader = accordions
    .first()
    .locator(".tool-accordion-group-header");
  await expect(groupHeader).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByTestId("tool-row")).toHaveCount(3);
  await groupHeader.click();
  await expect(groupHeader).toHaveAttribute("aria-expanded", "false");
  await expect(page.getByTestId("tool-row")).toHaveCount(0);
  await assertFullWidth();
  await groupHeader.click();
  await assertFullWidth();
  await expect(page.getByTestId("tool-row")).toHaveCount(3);
  await expect(page.getByTestId("tool-row")).toContainText([
    "read_1",
    "read_2",
    "read_3",
  ]);
  await page.getByTestId("tool-row").nth(1).click();
  await expect(page.getByTestId("tool-row").nth(1)).toHaveAttribute(
    "aria-expanded",
    "true",
  );

  observe(4, "started");
  observe(4, "text_delta", { text: "Visible checkpoint" });
  observe(4, "tool_call_delta", {
    index: 0,
    id: "call-4",
    name: "read_4",
    arguments: "{}",
  });
  observe(4, "validated", { text: "Visible checkpoint" });
  await expect(accordions).toHaveCount(2);
  await expect(
    page.getByTestId("chat-message").filter({ hasText: "Visible checkpoint" }),
  ).toBeVisible();
  expect(
    await page
      .locator(".assistant-turn")
      .evaluate((root) =>
        [
          ...root.querySelectorAll(
            ".tool-accordion-group, [data-testid='chat-message']",
          ),
        ]
          .map((node) =>
            node.classList.contains("tool-accordion-group")
              ? "tools"
              : node.textContent,
          )
          .filter((text) => text !== ""),
      ),
  ).toEqual(["tools", "Visible checkpoint", "tools"]);
});
