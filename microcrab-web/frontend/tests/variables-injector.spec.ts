import { expect, test, type FrameLocator, type Page } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { selectSidebarPlugin } from "./plugin-sidebar-selection";
import { stateInspection } from "./state-inspection-fixture";

function snapshot(value: number) {
  return stateInspection(
    { owned: value },
    {
      owned: {
        owner: "client",
        visibility: "visible",
        persistence: "persisted",
      },
    },
    String(value),
  );
}

async function openRail(page: Page) {
  await page.locator(".header-right-toggle-btn").click();
  const sidebar = page.getByTestId("client-plugin-sidebar");
  await selectSidebarPlugin(sidebar, "Variables Injector");
  const view = sidebar.getByTestId("plugin-webview");
  await expect(view).toHaveAttribute("data-status", "ready");
  return view.contentFrame();
}

const value = (frame: FrameLocator) =>
  frame.locator('[data-key="owned"] .val-preview');

async function edit(frame: FrameLocator, text: string) {
  await expect(value(frame)).toHaveText("1");
  await frame.locator('[data-key="owned"] .op-edit').click();
  await frame.locator("#modal-val").fill(text);
}

// Keep the server reply outstanding while the real React mount retires. A
// second surface can join without retiring the first one in the peer case.
for (const scenario of [
  "saving",
  "observing",
  "refreshing",
  "peer",
  "close-saving",
  "close-observing",
  "close-refreshing",
] as const) {
  const closing = scenario.startsWith("close-");
  const phase = scenario.replace("close-", "");
  test(`Variables Injector retains operation identity while ${phase === "peer" ? "opening a live peer" : (closing ? "closing the expanded page during " : "remounting during ") + phase}`, async ({
    page,
  }) => {
    await nativeBackend(page);
    await maintainedPluginBundle(page);
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let held = false;
    let released = false;
    let current = 1;
    let inspections = 0;
    const writes: {
      operation_id: string;
      expected: unknown;
      change: unknown;
    }[] = [];
    const observations: string[] = [];
    const applied = (operation_id: string) => ({
      operation_id,
      status: "applied",
      boundary: "next_state_patch",
      commit: {
        before: snapshot(1).witness,
        after: snapshot(2).witness,
        changed: true,
      },
    });
    await page.route(
      "**/api/v1/sessions/s1/state/inspection",
      async (route) => {
        inspections++;
        if (phase === "refreshing" && current === 2 && !held) {
          held = true;
          await gate;
          // A retired inspection must never replace the newer mount's value.
          await route.fulfill({ json: snapshot(1) });
          released = true;
          return;
        }
        await route.fulfill({ json: snapshot(current) });
      },
    );
    await page.route("**/api/v1/sessions/s1/variables", async (route) => {
      const request = route.request().postDataJSON();
      writes.push(request);
      const { operation_id } = request;
      if (phase === "observing")
        return route.fulfill({ json: { operation_id, status: "queued" } });
      if (phase === "saving" || phase === "peer") {
        held = true;
        await gate;
      }
      current = 2;
      await route.fulfill({ json: applied(operation_id) });
      if (phase !== "refreshing") released = true;
    });
    await page.route(
      "**/api/v1/sessions/s1/variables/operations/*",
      async (route) => {
        expect(route.request().method()).toBe("GET");
        const operation_id = decodeURIComponent(
          route.request().url().split("/").at(-1)!,
        );
        observations.push(operation_id);
        if (phase === "observing" && observations.length === 1) {
          held = true;
          await gate;
          await route.fulfill({ json: { operation_id, status: "queued" } });
          released = true;
          return;
        }
        current = 2;
        await route.fulfill({ json: applied(operation_id) });
      },
    );
    await page.goto("/#/session/s1");
    const rail = await openRail(page);
    try {
      await expect(value(rail)).toHaveText("1");
      if (closing) await page.getByTestId("plugin-expand").click();
      const sender = closing
        ? page
            .getByTestId("expanded-plugin-page")
            .getByTestId("plugin-webview")
            .contentFrame()
        : rail;
      await edit(sender, "2");
      await sender.locator("#modal-save").click();
      if (phase === "observing") {
        await sender.locator("#observe-operation").click();
        await expect(sender.locator("#observe-operation")).toBeDisabled();
      }
      await expect.poll(() => held).toBe(true);
      expect(writes).toHaveLength(1);
      expect(writes[0]).toMatchObject({
        expected: snapshot(1).witness,
        change: { set: { owned: 2 } },
      });
      const operationId = writes[0].operation_id;
      expect(operationId).toMatch(/^[0-9a-f-]{36}$/);
      if (phase !== "refreshing") {
        await expect(sender.locator("#modal-val")).toHaveValue("2");
        await expect(sender.locator("#modal-save")).toBeDisabled();
      }
      if (phase === "peer") {
        await page.getByTestId("plugin-expand").click();
        const peer = page
          .getByTestId("expanded-plugin-page")
          .getByTestId("plugin-webview")
          .contentFrame();
        await expect(value(peer)).toHaveText("1");
        await expect(peer.locator("#btn-new")).toBeDisabled();
        await expect(rail.locator("#modal-val")).toHaveValue("2");
        release();
        await expect(value(peer)).toHaveText("2");
        await expect(rail.locator("#edit-modal")).not.toHaveClass(/open/);
      } else {
        if (closing) {
          await page
            .getByTestId("content-dialog")
            .getByRole("button", { name: "关闭", exact: true })
            .click();
          await expect(page.getByTestId("expanded-plugin-page")).toHaveCount(0);
        } else {
          await page.getByTestId("right-rail-close").click();
          await expect(page.getByTestId("client-plugin-sidebar")).toHaveCount(
            0,
          );
        }
        const next = closing ? rail : await openRail(page);
        if (closing && phase === "refreshing") {
          await expect(next.locator("#btn-refresh")).toBeEnabled();
          await next.locator("#btn-refresh").click();
        }
        if (phase !== "refreshing") {
          await expect(next.locator("#btn-new")).toBeDisabled();
          await expect(next.locator("#observe-operation")).toBeVisible();
          await expect(next.locator("#observe-operation")).toBeEnabled();
          expect(observations).toEqual(
            phase === "observing" ? [operationId] : [],
          );
          await next.locator("#observe-operation").click();
        }
        await expect(value(next)).toHaveText("2");
        release();
      }
      await expect.poll(() => released).toBe(true);
      await expect(value(rail)).toHaveText("2");
      await expect(rail.locator("#btn-new")).toBeEnabled();
      await expect(rail.locator("#observe-operation")).toBeHidden();
      expect(inspections).toBe(phase === "refreshing" ? 3 : 2);
      expect(observations).toEqual(
        phase === "saving"
          ? [operationId]
          : phase === "observing"
            ? [operationId, operationId]
            : [],
      );
      expect(writes).toHaveLength(1);
    } finally {
      release();
    }
  });
}

test("Variables Injector excludes non-client rows and refuses occupied names even when their values are omitted", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  const visible = { visibility: "visible", persistence: "persisted" };
  const result = stateInspection(
    {
      owned: 1,
      shared: 2,
      runtime: 3,
      internal: 4,
      framework: 5,
      unclassified: 6,
    },
    {
      owned: visible,
      shared: { ...visible, owner: "agent", editors: ["client"] },
      runtime: { ...visible, owner: "runtime" },
      internal: { visibility: "invisible" },
      unclassified: {},
      omitted: { visibility: "secret" },
    },
  );
  const writes: string[] = [];
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({ json: result }),
  );
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    writes.push(route.request().method());
    return route.fulfill({ status: 403 });
  });
  await page.goto("/#/session/s1");
  const rail = await openRail(page);
  await expect(value(rail)).toHaveText("1");
  await expect(rail.locator(".var-card")).toHaveCount(1);
  for (const name of [
    "shared",
    "runtime",
    "internal",
    "framework",
    "unclassified",
    "omitted",
  ]) {
    await rail.locator("#btn-new").click();
    await rail.locator("#modal-key").fill(name);
    await rail.locator("#modal-val").fill("uncommitted");
    await rail.locator("#modal-save").click();
    await expect(rail.locator("#modal-alert")).toContainText("变量名已被占用");
    await expect(rail.locator("#modal-save")).toBeEnabled();
    await rail.locator("#modal-cancel").click();
  }
  expect(writes).toEqual([]);
});

test("Variables Injector deletes only the exact key shown in confirmation", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  const first = "a\rb",
    second = "a\nb";
  const meta = {
    visibility: "visible",
    owner: "client",
    persistence: "persisted",
  };
  const state = stateInspection(
    { [first]: 1, [second]: 2 },
    { [first]: meta, [second]: meta },
  );
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({ json: state }),
  );
  const writes: unknown[] = [];
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    const { operation_id, change } = route.request().postDataJSON();
    writes.push(change);
    return route.fulfill({ json: { operation_id, status: "queued" } });
  });
  await page.goto("/#/session/s1");
  const rail = await openRail(page);
  await rail
    .locator(".var-card")
    .filter({ has: rail.locator(".val-preview", { hasText: /^1$/ }) })
    .locator(".op-del")
    .click();
  await expect(rail.locator("#delete-msg")).toContainText(
    JSON.stringify(first),
  );
  await rail.locator("#delete-confirm").click();
  await expect.poll(() => writes).toEqual([{ remove: [first] }]);
});

test("Variables Injector recovers a rejected submission after remount without rebasing or replaying it", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  let revision = 1;
  const writes: string[] = [];
  const reads: string[] = [];
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({ json: snapshot(revision) }),
  );
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    const body = route.request().postDataJSON();
    expect(Object.keys(body).sort()).toEqual([
      "change",
      "expected",
      "operation_id",
    ]);
    expect(body.expected).toEqual(snapshot(1).witness);
    expect(body.change).toEqual({ set: { owned: { test: 42 } } });
    writes.push(body.operation_id);
    return route.fulfill({
      json: { operation_id: body.operation_id, status: "queued" },
    });
  });
  await page.route("**/api/v1/sessions/s1/variables/operations/*", (route) => {
    expect(route.request().method()).toBe("GET");
    const operation_id = route.request().url().split("/").at(-1)!;
    reads.push(operation_id);
    return route.fulfill({
      json: {
        operation_id,
        status: "rejected",
        reason: {
          code: "variable_conflict",
          message: "Revision no longer current",
        },
      },
    });
  });
  await page.goto("/#/session/s1");
  const rail = await openRail(page);
  const original = '  {\n   "test" : 42\n}  ';
  await edit(rail, original);
  await rail.locator("#modal-save").click();
  await expect(rail.locator("#observe-operation")).toBeVisible();
  await page.getByTestId("right-rail-close").click();
  await expect(page.getByTestId("client-plugin-sidebar")).toHaveCount(0);
  revision = 2;
  const next = await openRail(page);
  await next.locator("#btn-refresh").click();
  await expect(value(next)).toHaveText("2");
  await next.locator("#observe-operation").click();
  await expect(next.locator("#operation-status")).toContainText(
    "Revision no longer current",
  );
  await next.locator("#restore-draft").click();
  await expect(next.locator("#modal-key")).toHaveValue("owned");
  await expect(next.locator("#modal-val")).toHaveValue(original);
  await expect(next.locator("#modal-alert")).toContainText(
    "Revision no longer current",
  );
  await next.locator("#modal-save").click();
  await expect(next.locator("#modal-alert")).toHaveText(
    /State changed|状态已变化/,
  );
  await expect(next.locator("#modal-val")).toHaveValue(original);
  await next.locator("#modal-cancel").click();
  await next.locator("#btn-refresh").click();
  await expect(next.locator("#restore-draft")).toBeHidden();
  expect(writes).toHaveLength(1);
  expect(reads).toEqual(writes);
});

test("Variables Injector restores large edits without combining the prior value and draft in one message", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  const old = "a".repeat(44 * 1024);
  const text = "b".repeat(34 * 1024);
  const writes: string[] = [];
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({ json: { ...snapshot(1), values: { owned: old } } }),
  );
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    const body = route.request().postDataJSON();
    expect(body.change.set.owned === text).toBe(true);
    writes.push(body.operation_id);
    return route.fulfill({
      json: { operation_id: body.operation_id, status: "queued" },
    });
  });
  await page.goto("/#/session/s1");
  const rail = await openRail(page);
  await rail.locator('[data-key="owned"] .op-edit').click();
  await rail.locator("#modal-val").fill(text + text);
  await rail.locator("#modal-save").click();
  await expect(rail.locator("#modal-alert")).toContainText("64 KiB");
  await expect(rail.locator("#modal-val")).toBeEditable();
  expect(writes).toHaveLength(0);
  await rail.locator("#modal-val").fill(text);
  await rail.locator("#modal-save").click();
  await expect(rail.locator("#observe-operation")).toBeVisible();
  await page.getByTestId("right-rail-close").click();
  await expect(page.getByTestId("client-plugin-sidebar")).toHaveCount(0);
  const next = await openRail(page);
  await next.locator("#restore-draft").click();
  await expect(next.locator("#modal-val")).toHaveValue(text);
  await expect(next.locator("#modal-val")).toBeDisabled();
  await expect(next.locator("#observe-operation")).toBeVisible();
  expect(writes).toHaveLength(1);
});

test("Variables Injector can observe and recover after a receipt or refreshed snapshot exceeds the Webview limit", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  const writes: string[] = [],
    reads: string[] = [];
  const text = "b".repeat(34 * 1024);
  let applied = false,
    small = false;
  const visible = {
    owner: "client",
    visibility: "visible",
    persistence: "persisted",
  };
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({
      json: stateInspection(
        { owned: applied ? text : 1, other: small ? 2 : "a".repeat(62 * 1024) },
        { owned: visible, other: visible },
        applied ? "2" : "1",
      ),
    }),
  );
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    const body = route.request().postDataJSON();
    writes.push(body.operation_id);
    return route.abort("failed");
  });
  await page.route("**/api/v1/sessions/s1/variables/operations/*", (route) => {
    expect(route.request().method()).toBe("GET");
    const operation_id = route.request().url().split("/").at(-1)!;
    reads.push(operation_id);
    if (reads.length === 1)
      return route.fulfill({
        json: {
          operation_id,
          status: "unknown",
          reason: { code: "timeout", message: "uncertain " + "e".repeat(3072) },
        },
      });
    applied = true;
    return route.fulfill({ json: { operation_id, status: "applied" } });
  });
  await page.goto("/#/session/s1");
  const rail = await openRail(page);
  await edit(rail, text);
  await rail.locator("#modal-save").click();
  await expect(rail.locator("#observe-operation")).toBeVisible();
  await rail.locator("#observe-operation").click();
  await expect(rail.locator("#modal-alert")).toContainText("uncertain");
  await expect(rail.locator("#modal-alert")).toContainText("64 KiB");
  await page.getByTestId("right-rail-close").click();
  await expect(page.getByTestId("client-plugin-sidebar")).toHaveCount(0);
  const next = await openRail(page);
  await next.locator("#restore-draft").click();
  await expect(next.locator("#modal-val")).toHaveValue(text);
  await expect(next.locator("#modal-save")).toBeDisabled();
  await next.locator("#observe-operation").click();
  await expect(next.locator("#edit-modal")).toBeHidden();
  await expect(next.locator("#operation-status")).toContainText("64 KiB");
  await expect(next.locator("#btn-new")).toBeDisabled();
  await expect(next.locator("#btn-refresh")).toBeEnabled();
  small = true;
  await next.locator("#btn-refresh").click();
  await expect(value(next)).toHaveText(text);
  expect(writes).toHaveLength(1);
  expect(reads).toEqual([writes[0], writes[0]]);
});

test("Variables Injector unlocks the unchanged snapshot after a large rejection and explicit refresh", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  const writes: string[] = [];
  const visible = {
    owner: "client",
    visibility: "visible",
    persistence: "persisted",
  };
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({
      json: stateInspection(
        { owned: 1, other: "a".repeat(62 * 1024) },
        { owned: visible, other: visible },
      ),
    }),
  );
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    const body = route.request().postDataJSON();
    writes.push(body.operation_id);
    return route.abort("failed");
  });
  await page.route("**/api/v1/sessions/s1/variables/operations/*", (route) => {
    expect(route.request().method()).toBe("GET");
    const operation_id = route.request().url().split("/").at(-1)!;
    expect(operation_id).toBe(writes[0]);
    return route.fulfill({
      json: {
        operation_id,
        status: "rejected",
        reason: {
          code: "variable_conflict",
          message: "conflict " + "e".repeat(3072),
        },
      },
    });
  });
  await page.goto("/#/session/s1");
  const rail = await openRail(page);
  await edit(rail, "42");
  await rail.locator("#modal-save").click();
  await rail.locator("#observe-operation").click();
  await expect(rail.locator("#modal-alert")).toContainText("conflict");
  await expect(rail.locator("#modal-alert")).toContainText("64 KiB");
  await expect(rail.locator("#modal-val")).toHaveValue("42");
  await rail.locator("#modal-cancel").click();
  await rail.locator("#btn-refresh").click();
  await expect(value(rail)).toHaveText("1");
  await expect(rail.locator('[data-key="owned"] .op-edit')).toBeEnabled();
  await expect(rail.locator("#btn-new")).toBeEnabled();
  expect(writes).toHaveLength(1);
});
