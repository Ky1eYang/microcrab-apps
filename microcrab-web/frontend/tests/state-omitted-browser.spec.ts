import { stateInspection } from "./state-inspection-fixture";
import { test, expect } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

test("omitted automatic State and partial execution updates stay distinct from a complete native State read", async ({
  page,
}) => {
  const backend = await nativeBackend(page, {
    extraMethods: ["state.inspection"],
  });
  backend.snapshot().state = null;
  backend.snapshot().state_omitted = true;
  let release!: () => void;
  const completed = new Promise<void>((resolve) => {
    release = resolve;
  });
  let requests = 0;
  await page.route("**/api/v1/sessions/s1/state/inspection", async (route) => {
    requests++;
    await completed;
    await route.fulfill({
      json: stateInspection(
        {
          custom: { large_variable: "full_explicit_value" },
          executions: [],
        },
        {
          custom: { visibility: "visible", persistence: "persisted" },
        },
      ),
    });
  });

  await page.goto("/#session/s1");
  await page.locator("#view-tab-state").click();
  const viewer = page.getByRole("region", { name: "会话状态" });
  await expect(
    viewer.getByText("正在读取状态…", { exact: true }),
  ).toBeVisible();
  await expect(
    viewer.getByText("full_explicit_value", { exact: false }),
  ).toHaveCount(0);
  backend.event("executions.updated", {
    items: [
      {
        capabilities: { input: false },
        execution_id: 2,
        session_id: "s1",
        call_id: "c",
        tool: "slow",
        agent: "coding",
        mode: "build",
        status: "running",
      },
    ],
  });
  await page.getByTestId("header-executions").click();
  const execution = page.getByTestId("header-execution-2");
  await expect(execution).toHaveAttribute("data-status", "running");
  await expect(execution).toContainText("slow");
  await expect(viewer.getByRole("navigation")).toHaveCount(0);
  await expect(
    viewer.getByText("正在读取状态…", { exact: true }),
  ).toBeVisible();
  expect(requests).toBe(1);
  release();
  await page.keyboard.press("Escape");
  await viewer.getByRole("button", { name: /^custom / }).click();
  await expect(
    viewer.getByText("full_explicit_value", { exact: false }),
  ).toBeVisible();
  await expect(viewer.getByText("正在读取状态…", { exact: true })).toHaveCount(
    0,
  );
});
