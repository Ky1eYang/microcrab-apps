import { connectHostUI } from "./host-fixture";
import { test, expect } from "@playwright/test";
import { nativeBackend, nativeSnapshot } from "./native-fixture";

test.beforeEach(async ({ page }) => {
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({ json: { version: 1, plugins: [] } }),
  );
});

test("session creation sends only an assigned project and UUID operation identity", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  await page.goto("/");
  await expect(page.getByTitle("选择项目工作区")).toContainText("Assigned");
  await connectHostUI(page);
  await page.getByLabel("消息", { exact: true }).fill("hello native");
  await page.getByTitle("发送 (Enter)").click();
  await expect
    .poll(
      () =>
        backend.requests.find(
          (request) =>
            request.method === "POST" && request.path === "/api/v1/sessions",
        )?.body.project_id,
    )
    .toBe("project-1");
  await expect
    .poll(
      () =>
        backend.commands.filter((command) => command.method === "turn.queue")
          .length,
    )
    .toBe(1);
  const params = backend.requests.find(
    (request) =>
      request.method === "POST" && request.path === "/api/v1/sessions",
  )!.body;
  expect(
    backend.commands.some((command) => command.method === "session.create"),
  ).toBe(false);
  expect(params.component).toBe("component-sha256");
  expect(backend.nativeUrls).toHaveLength(1);
  expect(params.operation_id).toMatch(/^[0-9a-f-]{36}$/);
  expect(params).not.toHaveProperty("host");
  expect(params).not.toHaveProperty("path");
  expect(params).not.toHaveProperty("clientWorkspace");
});

test("first submission enters the conversation immediately and locks navigation until creation succeeds", async ({
  page,
}) => {
  const created = {
    ...nativeSnapshot,
    session: {
      ...nativeSnapshot.session,
      id: "s2",
      title: "New project session",
    },
  };
  const backend = await nativeBackend(page, {
    sessions: [created],
    inboxTurn: (command) => ({
      id: command.params.operation_id,
      method: command.method,
      session_id: created.session.id,
      status: "completed",
      result: { admitted: true },
    }),
  });
  let createRequest: import("@playwright/test").Route | undefined;
  await page.route("**/api/v1/sessions", (route) => {
    if (route.request().method() !== "POST")
      return route.fulfill({
        json: {
          items: [nativeSnapshot.session],
          unavailable: [],
          complete: true,
        },
      });
    createRequest = route;
  });
  await page.goto("/");
  await connectHostUI(page);
  await page.getByLabel("消息", { exact: true }).fill("keep the first message");
  await page.getByTitle("发送 (Enter)").click();
  await expect(
    page.getByRole("status").filter({ hasText: "正在创建会话" }),
  ).toBeVisible();
  await expect.poll(() => !!createRequest).toBe(true);
  await expect(page.getByTestId("session-rail").first()).toHaveAttribute(
    "inert",
    "",
  );
  backend.listEvent("sessions.changed", {
    op: "upsert",
    session: created.session,
  });
  await page.evaluate(() => {
    location.hash = "#/session/s1";
  });
  await expect(page).not.toHaveURL(/s1$/);
  await expect(
    page.getByTestId("session-item").filter({ hasText: created.session.title }),
  ).toHaveCount(0);
  expect(backend.sessionSockets).toHaveLength(0);
  await createRequest!.fulfill({ json: created.session });
  await expect
    .poll(
      () =>
        backend.commands.filter((command) => command.method === "turn.queue")
          .length,
    )
    .toBe(1);
  await expect(page.getByTestId("session-rail").first()).not.toHaveAttribute(
    "inert",
    "",
  );
  await expect(
    page.getByTestId("session-item").filter({ hasText: created.session.title }),
  ).toBeVisible();
});

test("failed creation returns to New Conversation and retains the draft", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.route("**/api/v1/sessions", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    return route.fulfill({
      status: 409,
      json: {
        error: {
          code: "component_unavailable",
          message: "Fixture creation failed",
        },
      },
    });
  });
  await page.goto("/");
  await connectHostUI(page);
  await page.getByLabel("消息", { exact: true }).fill("retain this draft");
  await page.getByTitle("发送 (Enter)").click();
  await expect(page.locator(".toast-body")).toContainText(
    "Fixture creation failed",
  );
  await expect(page.getByLabel("消息", { exact: true })).toHaveValue(
    "retain this draft",
  );
  await expect(page.getByTestId("session-rail").first()).not.toHaveAttribute(
    "inert",
    "",
  );
  await expect(
    page.getByRole("status").filter({ hasText: "正在创建会话" }),
  ).toHaveCount(0);
});

test("uncertain creation reads the same receipt and submits the first turn once", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const creations: string[] = [];
  const lookups: string[] = [];
  await page.route("**/api/v1/sessions", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    creations.push(route.request().postDataJSON().operation_id);
    return route.abort("connectionreset");
  });
  await page.route("**/api/v1/sessions/operations/*", (route) => {
    const id = new URL(route.request().url()).pathname.split("/").at(-1)!;
    lookups.push(id);
    return route.fulfill({
      json: {
        id,
        method: "session.create",
        session_id: "s1",
        status: lookups.length === 1 ? "accepted" : "completed",
        result: nativeSnapshot.session,
      },
    });
  });
  await page.goto("/");
  await connectHostUI(page);
  await page.getByLabel("消息", { exact: true }).fill("create once");
  await page.getByTitle("发送 (Enter)").click();
  await expect(
    page.getByRole("status").filter({ hasText: "正在创建会话" }),
  ).toBeVisible();
  await expect
    .poll(
      () =>
        backend.commands.filter((command) => command.method === "turn.queue")
          .length,
    )
    .toBe(1);
  expect(creations).toHaveLength(1);
  expect(lookups).toEqual([creations[0], creations[0]]);
});
