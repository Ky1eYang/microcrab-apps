import { test, expect, type Page } from "@playwright/test";
import { nativeBackend, nativeSnapshot } from "./native-fixture";
import { connectHostUI } from "./host-fixture";
import { emptyPluginInventory } from "./empty-plugin-fixture";
import { CLIENT_TOOL_DEFINITIONS } from "../src/client/client-tools";
import type { ClientBinding } from "../src/client/client-tool-controller";
import type { PermissionRequest } from "../src/client/types";

test("NewChat clears a pending attach and permits reattaching the same session", async ({
  page,
}) => {
  const { backend, pending, succeed, row } = await heldSessionNavigation(page);
  const target = row("待打开会话");
  await target.click();
  await expect.poll(() => pending.length).toBe(1);
  await expect(target).toHaveAttribute("aria-busy", "true");
  const abandoned = pending[0].socket;
  await page.getByRole("button", { name: "新对话", exact: true }).click();
  await expect(target).toHaveAttribute("aria-busy", "false");
  await expect(page).not.toHaveURL(/#session\//);
  // NewChat closes the obsolete pending socket, not just the committed one.
  await expect.poll(() => backend.connection(abandoned)?.closed).toBe(true);
  expect(pending).toHaveLength(0);
  await expect(page).not.toHaveURL(/#session\//);
  await expect(page.getByText("Opened s2", { exact: true })).toHaveCount(0);
  await target.click();
  await expect.poll(() => pending.length).toBe(1);
  await expect(target).toHaveAttribute("aria-busy", "true");
  succeed(0);
  await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
  await expect(target).toHaveAttribute("aria-busy", "false");
  await expect(page).toHaveURL(/#session\/s2$/);
});

test("NewChat during the initial list read does not resurrect its captured session route", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  let release: (() => Promise<void>) | undefined;
  await page.route("**/api/v1/sessions", (route) => {
    release = () =>
      route.fulfill({
        json: {
          items: [nativeSnapshot.session],
          unavailable: [],
          complete: true,
        },
      });
  });
  await page.goto("/#session/s1");
  await expect.poll(() => !!release).toBe(true);
  await page.getByRole("button", { name: "新对话", exact: true }).click();
  await expect(page).not.toHaveURL(/#session\//);
  await release!();
  await expect(
    page.getByTestId("session-item").filter({ hasText: "原生会话" }),
  ).toBeVisible();
  await page.waitForLoadState("networkidle");
  // The completed list is still useful, but its old route is no longer intent.
  await expect(page.getByText("历史回答", { exact: true })).toHaveCount(0);
  await expect(page).not.toHaveURL(/#session\//);
  // A subscription is the session socket itself. The abandoned route never
  // opens one.
  expect(backend.sessionSockets).toHaveLength(0);
});

test("runtime open failure preserves observable history and a live Host", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  await page.route("**/api/v1/sessions/s1/runtime", (route) =>
    route.fulfill({
      status: 409,
      json: {
        error: {
          code: "workspace_conflict",
          message: "Workspace differs; reconcile before execution",
        },
      },
    }),
  );
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await connectHostUI(page);
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s1$/);
  await expect(page.locator(".toast-body")).toContainText("Workspace differs");
  expect(
    backend.commands.filter((c) => c.method === "turn.queue"),
  ).toHaveLength(0);
});

test("saved creation checks serialize across independent drafts", async ({ page }) => {
  await nativeBackend(page, { selectProject: false });
  const posts: string[] = [];
  const reads: string[] = [];
  let finish: (() => Promise<void>) | undefined;
  await page.route("**/api/v1/sessions", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    posts.push(route.request().postDataJSON().operation_id);
    return route.abort("connectionreset");
  });
  await page.route("**/api/v1/sessions/operations/*", (route) => {
    reads.push(route.request().url().split("/").at(-1)!);
    const missing = () => route.fulfill({ status: 404,
      json: { error: { code: "operation_not_found", message: "No receipt" } } });
    if (reads.length < 3) return missing();
    finish = missing;
  });
  await page.goto("/");
  const input = page.getByLabel("消息", { exact: true });
  for (const text of ["first draft", "second draft"]) {
    await input.fill(text);
    await input.press("Enter");
    await expect(page.locator(".transcript-creation-status")).toContainText("No receipt");
    await page.getByTestId("leave-creation").click();
  }
  const checks = page.getByTestId("check-creation");
  await checks.first().click();
  await expect.poll(() => !!finish).toBe(true);
  await expect(checks.last()).toBeDisabled();
  await finish!();
  await expect(checks.last()).toBeEnabled();
  expect(posts).toHaveLength(2);
  expect(reads).toEqual([...posts, posts[0]]);
});

for (const action of ["open", "rebuild", "send"]) {
  test(`saved creation checks keep Project observation separate from explicit ${action}`, async ({ page }) => {
    const ready = {
      project_id: "project-1", carrier_mode: "server_direct_grpc", connection_generation: "101",
      ready: true, connected: true, reconciling: false,
      descriptor: { host_id: "h1", workspace_id: "w1", workspace_root: "/assigned", platform: "test", tool_capabilities: ["read"], supported_primitives: [] },
    };
    const backend = await nativeBackend(page, {
      clientTools: navigationExecutor(), extraMethods: ["session.retry_agent_init", "project.host_watch", "project.host_unwatch"],
      projectHostSummary: () => ready,
    });
    await page.route("**/api/v1/projects/project-1/host-state", (route) => route.fulfill({ json: ready }));
    const session = backend.snapshot().session;
    const requests: string[] = [];
    let operation = "";
    let complete = false;
    await page.route("**/api/v1/sessions", (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      const body = route.request().postDataJSON();
      expect(body.project_id).toBe(session.project_id);
      operation = body.operation_id;
      return route.abort("connectionreset");
    });
    await page.route("**/api/v1/sessions/operations/*", (route) => route.fulfill({ json: {
      id: operation, method: "session.create", session_id: session.id,
      status: complete ? "completed" : "accepted", result: complete ? session : null,
    } }));
    backend.handleSessionCommand((command) => {
      if (command.method === "client_tools.bind") requests.push("bind");
      if (command.method === "turn.queue" || command.method === "turn.submit") requests.push(command.method);
    });
    for (const [path, name] of [["runtime", "open"], ["agent-init/retry", "rebuild"]]) {
      await page.route(`**/api/v1/sessions/s1/${path}`, (route) => {
        requests.push(name);
        return route.fulfill({ json: backend.snapshot() });
      });
    }
    await page.goto("/");
    const input = page.getByLabel("消息", { exact: true });
    await input.fill("kept project draft");
    await input.press("Enter");
    await page.getByTestId("leave-creation").click({ timeout: 3500 });
    complete = true;
    session.agent_init_retry_required = action === "rebuild";
    await page.getByTestId("check-creation").click();
    await expect(input).toHaveValue("kept project draft");
    const header = page.getByTestId("header-host-connection");
    backend.projectHostEvent({ ...ready, carrier_mode: "detached", descriptor: null, ready: false, connected: false });
    await expect(header).toHaveAttribute("data-host-state", "detached");
    ready.connection_generation = "102";
    backend.projectHostEvent(ready);
    await expect(header).toHaveAttribute("data-host-state", "ready");
    await page.waitForLoadState("networkidle");
    expect(requests).toEqual([]);
    if (action === "send") {
      await input.press("Enter");
      await expect.poll(() => requests).toEqual(["bind", "open", "turn.queue"]);
      return;
    }
    if (action === "rebuild") await page.getByTestId("retry-agent-init").click();
    else await page.getByTestId("session-item").filter({ hasText: session.title }).click();
    await expect.poll(() => requests).toEqual(["bind", action]);
    await expect(input).toHaveValue("kept project draft");
  });
}

for (const initial of ["accepted", "missing", "late response", "late rejection", "lost receipt", "dashboard", "same session", "rejected", "reconnect"]) {
  test(`leave creation wait and observe only the original request: ${initial}`, async ({ page }) => {
    const backend = await nativeBackend(page, { selectProject: false, images: initial === "late response" });
    const session = backend.snapshot().session;
    const posts: string[] = [];
    const reads: string[] = [];
    let finish: (() => Promise<void>) | undefined;
    let complete = false;
    let opens = 0;
    await page.route("**/api/v1/sessions/*/runtime", (route) => {
      opens++;
      return route.fallback();
    });
    await page.route("**/api/v1/sessions", (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      const body = route.request().postDataJSON();
      posts.push(body.operation_id);
      session.id = body.conversation_id;
      session.project_id = null;
      session.host_flavor = "browser_sandbox";
      if (initial === "lost receipt") {
        finish = () => route.fulfill({ status: 500, json: { error: {
          code: "storage_unavailable", message: "Acceptance write failed",
          details: { creation_session_id: session.id, creation_stage: "acceptance" },
        } } });
        return;
      }
      if (initial === "late rejection") {
        finish = () => route.fulfill({ status: 404,
          json: { error: { code: "not_found", message: "Project no longer available" } } });
        return;
      }
      if (initial !== "late response") return route.abort("connectionreset");
      finish = () => route.fulfill({ json: session });
    });
    await page.route("**/api/v1/sessions/operations/*", (route) => {
      reads.push(route.request().url().split("/").at(-1)!);
      if ((!complete && initial === "missing") || initial === "lost receipt") return route.fulfill({ status: 404,
        json: { error: { code: "operation_not_found", message: `Creation receipt unavailable ${reads.length}` } } });
      if (complete && initial === "rejected") return route.fulfill({ json: {
        id: posts[0], method: "session.create", session_id: session.id, status: "failed",
        result: { error: { code: "operation_failed", message: "Creation declined" } },
      } });
      return route.fulfill({ json: { id: posts[0], method: "session.create", session_id: session.id,
        status: complete ? "completed" : "accepted", result: complete ? session : null } });
    });
    await page.goto("/");
    const input = page.getByLabel("消息", { exact: true });
    await input.fill("original unsent draft");
    if (initial === "late response") {
      await input.evaluate((element) => {
        const data = new DataTransfer();
        const bytes = atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==");
        data.items.add(new File([Uint8Array.from(bytes, (c) => c.charCodeAt(0))], "clip.png", { type: "image/png" }));
        element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      });
      await expect(page.getByTestId("composer-images")).toBeVisible();
    }
    await input.press("Enter");
    await expect.poll(() => posts.length).toBe(1);
    if (!finish) await expect.poll(() => reads.length).toBeGreaterThan(0);
    if (initial === "accepted") {
      await expect(page.locator(".transcript-creation-status")).toContainText("已停止自动查询");
      expect(reads).toHaveLength(3);
    }
    await page.getByTestId("leave-creation").click({ timeout: 2500 });
    await expect(input).toHaveValue("");
    await input.fill("independent draft");
    await finish?.();
    const pending = page.getByTestId("saved-creation");
    await expect(pending).toContainText("original unsent draft");
    if (initial === "lost receipt") await expect(pending).toContainText("Acceptance write failed");
    if (initial === "late rejection") {
      await expect(pending).toContainText("Project no longer available");
      await expect(input).toHaveValue("independent draft");
      await input.fill("");
      await pending.getByTestId("check-creation").click();
      await expect(input).toHaveValue("original unsent draft");
      expect(reads).toHaveLength(0);
      expect(posts).toHaveLength(1);
      return;
    }
    if (initial === "missing") {
      await pending.getByTestId("check-creation").click();
      await expect(pending).toContainText("Creation receipt unavailable 2");
    }
    complete = true;
    if (initial === "dashboard") {
      backend.holdSubscriptions(true);
      await pending.getByTestId("check-creation").click();
      await expect.poll(() => backend.pendingSubscriptions.length).toBe(1);
      await page.getByTestId("nav-dashboard").first().click();
      await expect(page).toHaveURL(/dashboard/);
      backend.holdSubscriptions(false);
      if (backend.pendingSubscriptions.length) backend.releaseSubscription(0, backend.snapshot());
      await page.waitForLoadState("networkidle");
      await expect(page).toHaveURL(/dashboard/);
      await page.getByTestId("dashboard-back").click();
      await expect(input).toHaveValue("independent draft");
    }
    if (initial === "same session" || initial === "rejected") {
      await page.evaluate((id) => { location.hash = `session/${id}`; }, session.id);
      await expect(input).toHaveValue("");
      await page.goBack();
      await expect(pending).toBeVisible();
      opens = 0;
    }
    await pending.getByTestId("check-creation").click();
    if (initial === "rejected") {
      await expect(pending).toContainText("Creation declined");
      await pending.getByTestId("check-creation").click();
      await expect(input).not.toHaveValue("original unsent draft");
      await expect(pending).toBeVisible();
      return;
    }
    await expect(page).toHaveURL(new RegExp(`#session/${session.id}$`));
    await expect(input).toHaveValue("original unsent draft");
    if (initial === "reconnect") {
      const before = backend.sessionSockets.length;
      await backend.sockets.at(-1)!.close({ code: 1012, reason: "restart" });
      await expect.poll(() => backend.sessionSockets.length).toBeGreaterThan(before);
      await page.waitForLoadState("networkidle");
      await expect(input).toHaveValue("original unsent draft");
    }
    if (initial === "late response") {
      await expect(page.getByTestId("composer-images")).toBeVisible();
      await expect.poll(() => page.getByTestId("composer-images").locator("img").first()
        .evaluate((image: HTMLImageElement) => image.naturalWidth)).toBe(1);
    }
    expect(posts).toHaveLength(1);
    if (initial === "lost receipt") expect(reads).toHaveLength(0);
    else expect(new Set(reads)).toEqual(new Set(posts));
    expect(opens).toBe(0);
    expect(backend.commands.filter((c) => c.method === "turn.queue")).toHaveLength(0);
    await page.getByTestId("nav-new-chat").first().click();
    await expect(input).toHaveValue("independent draft");
    await expect(pending).toHaveCount(0);
  });
}

for (const response of ["direct", "receipt", "restart before Resolve", "restart after intent", "failure before Resolve"]) {
test(`lost Guest on Chat Only creation selects the persisted Session without sending: ${response}`, async ({ page }) => {
  const backend = await nativeBackend(page, { selectProject: false });
  const session = backend.snapshot().session;
  let created = "";
  let operation = "";
  let creations = 0;
  const failure = () => ({
    code: "operation_failed", message: "Resolve failed before publication",
    details: { creation_session_id: created },
  });
  await page.route("**/api/v1/sessions/operations/*", (route) => {
    expect(route.request().url().split("/").at(-1)).toBe(operation);
    return route.fulfill({ json: {
      id: operation, method: "session.create", session_id: created,
      ...(response.startsWith("restart")
        ? { status: "interrupted", result: { error: { code: "process_restarted", message: "Server restarted" } } }
        : { status: "failed", result: { error: failure() } }),
    } });
  });
  let opens = 0;
  await page.route("**/api/v1/sessions/*/runtime", (route) => {
    opens++;
    return route.fallback();
  });
  await page.route("**/api/v1/sessions", (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    creations++;
    operation = route.request().postDataJSON().operation_id;
    created = route.request().postDataJSON().conversation_id;
    session.id = created;
    session.project_id = null;
    session.host_flavor = "browser_sandbox";
    session.agent_init_retry_required = !response.endsWith("before Resolve");
    session.agent_initialization_deferred = !session.agent_init_retry_required;
    session.accepts_user_input = false;
    if (response !== "direct" && response !== "failure before Resolve") return route.abort("connectionreset");
    return route.fulfill({ status: 409, json: { error: failure() } });
  });
  await page.goto("/");
  const input = page.getByLabel("消息", { exact: true });
  await input.fill("unsubmitted Chat Only draft");
  await page.getByTitle("发送 (Enter)").click();
  await expect.poll(() => created).not.toBe("");
  await expect(page).toHaveURL(new RegExp(`#session/${created}$`));
  if (response.endsWith("before Resolve"))
    await expect(page.getByTestId("retry-agent-init")).toHaveCount(0);
  else await expect(page.getByTestId("retry-agent-init")).toBeEnabled();
  expect(created).toBeTruthy();
  expect(creations).toBe(1);
  await expect(input).toHaveValue("unsubmitted Chat Only draft");
  expect(opens).toBe(0);
  expect(backend.commands.filter((c) => c.method === "turn.queue")).toHaveLength(0);
});
}

for (const timing of ["mounted", "before response", "after response", "Chat Only after response"]) {
  test(`lost Guest keeps history readable and allows one manual rebuild: ${timing}`, async ({ page }) => {
    const chat = timing === "Chat Only after response";
    await emptyPluginInventory(page);
    const backend = await nativeBackend(page, {
      selectProject: !chat,
      extraMethods: ["session.retry_agent_init"],
    });
    const session = backend.snapshot().session;
    if (chat) {
      session.project_id = null;
      session.host_flavor = "browser_sandbox";
    }
    const loseGuest = () => {
      session.agent_init_retry_required = true;
      session.accepts_user_input = false;
      session.revision = 17;
      if (timing === "before response") backend.event("session", session);
    };
    if (timing === "mounted") loseGuest();
    const rebuild = page.getByTestId("retry-agent-init");
    const attempts: { operation_id: string; expected_revision: number }[] = [];
    let opens = 0;
    await page.route("**/api/v1/sessions/s1/runtime", async (route) => {
      opens++;
      if (timing === "before response") {
        loseGuest();
        await expect(rebuild).toBeVisible();
      }
      if (timing.endsWith("after response")) loseGuest();
      await route.fulfill({
        status: 409,
        json: {
          error: timing === "before response" ? {
            code: "operation_failed",
            message: "Resolve failed before publication",
            details: { guest_rebuild_session_id: session.id },
          } : {
            code: "agent_init_failed",
            message: "Guest lost before publication",
            details: { retry_required: true, reason: "guest_rebuild_required" },
          },
        },
      });
    });
    await page.route("**/api/v1/sessions/s1/agent-init/retry", (route) => {
      attempts.push(route.request().postDataJSON());
      session.revision++;
      session.agent_init_retry_required = false;
      session.accepts_user_input = true;
      return route.fulfill({ json: backend.snapshot() });
    });
    await page.goto("/#session/s1");
    const history = page.getByText("历史回答", { exact: true });
    await expect(history).toBeVisible();
    if (timing === "mounted") await expect(rebuild).toBeDisabled();
    if (!chat) await connectHostUI(page);
    await expect(rebuild).toBeEnabled();
    if (timing.endsWith("after response")) expect(backend.sessionSockets).toHaveLength(2);
    const input = page.getByTestId("composer").locator("textarea");
    await input.fill("keep this draft");
    await input.press("Enter");
    await expect(input).toHaveValue("keep this draft");
    expect(attempts).toHaveLength(0);
    await rebuild.click();
    await expect(rebuild).toHaveCount(0);
    expect(attempts).toEqual([{
      operation_id: expect.stringMatching(/^[a-f0-9-]{36}$/),
      expected_revision: 17,
    }]);
    expect(opens).toBe(timing === "mounted" ? 0 : 1);
    await expect(history).toBeVisible();
    await expect(input).toHaveValue("keep this draft");
    const queued = () => backend.commands.filter((c) => c.method === "turn.queue");
    expect(queued()).toHaveLength(0);
    await input.press("Enter");
    await expect.poll(() => queued().length).toBe(1);
  });
}

for (const outcome of ["completed", "failed"]) {
  test(`lost manual rebuild response observes the original ${outcome} receipt`, async ({ page }) => {
    const backend = await nativeBackend(page, {
      extraMethods: ["session.retry_agent_init"],
    });
    const session = backend.snapshot().session;
    session.agent_init_retry_required = true;
    session.accepts_user_input = false;
    session.revision = 17;
    const attempts: { operation_id: string; expected_revision: number }[] = [];
    const queries: string[] = [];
    const message = "Resolve failed while reading the pinned component";
    await page.route("**/api/v1/sessions/s1/agent-init/retry", (route) => {
      attempts.push(route.request().postDataJSON());
      session.revision++;
      session.agent_init_retry_required = outcome === "failed";
      session.accepts_user_input = outcome === "completed";
      return route.abort("connectionreset");
    });
    await page.route("**/api/v1/sessions/s1/operations/*", (route) => {
      queries.push(new URL(route.request().url()).pathname.split("/").at(-1)!);
      return route.fulfill({ json: {
        id: queries.length === 3 ? "another-operation" : attempts[0].operation_id,
        method: queries.length === 4 ? "session.retry_auto_compaction" : "session.retry_agent_init",
        session_id: queries.length === 2 ? "another-session" : "s1",
        status: queries.length === 1 ? "accepted" : outcome,
        result: queries.length === 1 ? null : outcome === "completed"
          ? { ready: true } : { error: { code: "operation_failed", message } },
      } });
    });
    await page.goto("/#session/s1");
    await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
    await connectHostUI(page);
    const input = page.getByTestId("composer").locator("textarea");
    const rebuild = page.getByTestId("retry-agent-init");
    const check = page.getByRole("button", { name: "检查恢复状态" });
    await input.fill("draft after lost response");
    await rebuild.click();
    await check.click();
    await expect.poll(() => queries.length).toBe(1);
    await expect(check).toBeEnabled();
    for (const count of [2, 3, 4]) {
      await check.click();
      await expect.poll(() => queries.length).toBe(count);
      await expect(page.locator(".toast-body")).toContainText("请先确认上次恢复操作的回执");
      await expect(check).toBeEnabled();
      expect(attempts).toHaveLength(1);
    }
    if (outcome === "failed") {
      backend.failNextSubscription("temporarily_unavailable", "Retry observation");
      await check.click();
      await expect.poll(() => queries.length).toBe(5);
      await expect.poll(() => backend.sessionSockets.length).toBeGreaterThanOrEqual(3);
      await expect(check).toBeEnabled();
      expect(attempts).toHaveLength(1);
    }
    await check.click();
    await expect(check).toHaveCount(0);
    expect(queries).toEqual(Array(outcome === "failed" ? 6 : 5).fill(attempts[0].operation_id));
    expect(attempts).toHaveLength(1);
    await expect(input).toHaveValue("draft after lost response");
    expect(backend.commands.filter((c) => c.method === "turn.queue")).toHaveLength(0);
    if (outcome === "completed") {
      await expect(rebuild).toHaveCount(0);
      await expect(page.getByTitle("发送 (Enter)")).toBeEnabled();
    } else {
      await expect(page.locator(".toast-body")).toContainText(message);
      await expect(rebuild).toBeEnabled();
      await rebuild.click();
      await expect.poll(() => attempts.length).toBe(2);
      expect(attempts[1].expected_revision).toBe(18);
      expect(attempts[1].operation_id).not.toBe(attempts[0].operation_id);
    }
  });
}

test("failed subscription refresh retains conversation and can retry", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  // A resync closes the committed session socket and reopens it. Refusing that
  // next connection is the typed failure; the reopen catch only schedules a
  // silent retry (1s, 2s, 4s…), so it no longer surfaces a toast.
  const before = backend.sessionSockets.length;
  backend.failNextSubscription(
    "temporarily_unavailable",
    "History retry required",
  );
  backend.event("resync_required", {});
  await expect.poll(() => backend.sessionSockets.length).toBe(before + 1);
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s1$/);
});

/** A session subscription is the socket to `/api/v1/sessions/{id}/ws`. Holding
 * it defers the `subscribed` frame the same way a deferred command result used
 * to. `succeed` and `fail` address the live held list, which drops an entry as
 * it is settled. */
async function heldSessionNavigation(
  page: Page,
  options: Parameters<typeof nativeBackend>[1] = {},
) {
  const backend = await nativeBackend(page, options);
  await page.route("**/api/v1/sessions", (route) =>
    route.fulfill({
      json: {
        unavailable: [],
        complete: true,
        items: [
          nativeSnapshot.session,
          { ...nativeSnapshot.session, id: "s2", title: "待打开会话" },
          { ...nativeSnapshot.session, id: "s3", title: "另一个会话" },
        ],
      },
    }),
  );
  // Native navigation now checks the selected Session's activation even when
  // it shares the already-connected Project with the outgoing Session.
  await page.route(/\/api\/v1\/sessions\/s[23]\/runtime$/, (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    const id = new URL(route.request().url()).pathname.split("/").at(-2);
    return route.fulfill({ json: { ...nativeSnapshot, session: { ...nativeSnapshot.session, id } } });
  });
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await connectHostUI(page);
  // Session commands (`client_tools.*`, `permission.reply`) travel on the
  // session socket, which the fixture already answers and records into
  // `backend.commands`. Nothing here replaces that handler.
  backend.holdSubscriptions(true);
  const pending = backend.pendingSubscriptions;
  const fail = (index: number, message: string) =>
    backend.refuseSubscription(index, "temporarily_unavailable", message);
  const succeed = (index: number, frame: Record<string, unknown> = {}) => {
    const sessionId = pending[index].sessionId;
    backend.releaseSubscription(
      index,
      {
        ...nativeSnapshot,
        ...(options.clientTools
          ? {
              client_tools: {
                ...options.clientTools,
                calls: [],
                pending: [],
              },
            }
          : {}),
        session: {
          ...nativeSnapshot.session,
          id: sessionId,
          title: sessionId === "s2" ? "待打开会话" : "另一个会话",
        },
        messages: [
          {
            id: "opened-answer",
            role: "assistant",
            text: `Opened ${sessionId}`,
            parts: [],
            tool_calls: [],
          },
        ],
      },
      frame,
    );
  };
  const row = (title: string) =>
    page.getByTestId("session-item").filter({ hasText: title });
  return { backend, pending, fail, succeed, row };
}

test("slow failed session navigation keeps history and permits a retry without deletion", async ({
  page,
}) => {
  const { backend, pending, fail, succeed, row } =
    await heldSessionNavigation(page);
  const target = row("待打开会话");
  await page.getByLabel("消息", { exact: true }).fill("preserved draft");
  await target.click();
  await expect.poll(() => pending.length).toBe(1);
  expect(pending[0].sessionId).toBe("s2");
  await expect(target).toHaveAttribute("aria-busy", "true");
  await expect(target).toHaveAttribute("data-loading", "true");
  await expect(target.getByTitle("正在打开会话…")).toBeVisible();
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s1$/);
  await target.click();
  fail(0, "History temporarily unavailable");
  await expect(page.locator(".toast-body")).toContainText(
    "History temporarily unavailable",
  );
  expect(pending).toHaveLength(0);
  await expect(target).toHaveAttribute("aria-busy", "false");
  await expect(target).toHaveAttribute("data-loading", "false");
  await expect(target.getByTitle("正在打开会话…")).toHaveCount(0);
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(page.getByLabel("消息", { exact: true })).toHaveValue(
    "preserved draft",
  );
  await target.click();
  await expect.poll(() => pending.length).toBe(1);
  await expect(target).toHaveAttribute("aria-busy", "true");
  succeed(0);
  await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s2$/);
  await expect(target).toHaveAttribute("aria-busy", "false");
  expect(
    backend.requests.filter((request) => request.method === "DELETE"),
  ).toHaveLength(0);
});

test("stale session failure does not clear a newer navigation or show its error", async ({
  page,
}) => {
  const { backend, pending, succeed, row } = await heldSessionNavigation(page);
  const older = row("待打开会话");
  const newer = row("另一个会话");
  await older.click();
  await expect.poll(() => pending.length).toBe(1);
  const abandoned = pending[0].socket;
  await newer.click();
  await expect.poll(() => pending.map((held) => held.sessionId)).toEqual(["s3"]);
  await expect(newer).toHaveAttribute("aria-busy", "true");
  expect(backend.connection(abandoned)?.closed).toBe(true);
  // A duplicate click remains suppressed after the old waiter is cancelled.
  await newer.click();
  await expect(newer).toHaveAttribute("data-loading", "true");
  await expect(newer.getByTitle("正在打开会话…")).toBeVisible();
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(page.locator(".toast-body")).toHaveCount(0);
  succeed(0);
  await expect(page.getByText("Opened s3", { exact: true })).toBeVisible();
  expect(pending).toHaveLength(0);
  await expect(page).toHaveURL(/#session\/s3$/);
  await expect(newer).toHaveAttribute("aria-busy", "false");
  await expect(page.locator(".toast-body")).toHaveCount(0);
});

for (const trigger of ["gap", "resync", "terminal"] as const) {
  test(`old-session ${trigger} cannot supersede a deferred explicit navigation`, async ({
    page,
  }) => {
    const { backend, pending, succeed, row } =
      await heldSessionNavigation(page);
    const target = row("待打开会话");
    await target.click();
    await expect.poll(() => pending.length).toBe(1);
    if (trigger === "gap") backend.event("session", nativeSnapshot.session, 2);
    else if (trigger === "resync") backend.event("resync_required", {});
    else backend.event("turn", { id: "old-operation", status: "completed" });
    // A second real click exercises duplicate suppression after the event is delivered.
    await target.click();
    await expect(target).toHaveAttribute("aria-busy", "true");
    expect(pending.map((held) => held.sessionId)).toEqual(["s2"]);
    await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
    succeed(0);
    await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
    await expect(page).toHaveURL(/#session\/s2$/);
    expect(pending.map((held) => held.sessionId)).toEqual([]);
  });
}

test("an old Session gap waits for explicit navigation failure before recovering the retained view", async ({
  page,
}) => {
  const { backend, pending, fail, row } = await heldSessionNavigation(page);
  const before = backend.sessionSockets.length;
  await row("待打开会话").click();
  await expect.poll(() => pending.length).toBe(1);
  backend.event("resync_required", {});
  await expect(row("待打开会话")).toHaveAttribute("aria-busy", "true");
  expect(pending.map((held) => held.sessionId)).toEqual(["s2"]);
  fail(0, "Target unavailable");
  await expect(page.locator(".toast-body")).toContainText("Target unavailable");
  await expect.poll(() => pending.length).toBe(1);
  expect(pending[0].sessionId).toBe("s1");
  expect(backend.sessionSockets).toHaveLength(before + 2);
  backend.releaseSubscription(0);
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s1$/);
});

for (const targetFails of [false, true]) {
  test(`queued old resync cannot restart after explicit navigation ${targetFails ? "fails" : "starts"}`, async ({
    page,
  }) => {
    const { backend, pending, fail, succeed, row } =
      await heldSessionNavigation(page);
    // A resync closes the committed socket and opens exactly one replacement.
    // There is no command result left to queue: the closed socket accepts no
    // further frame, so a second resync cannot start another refresh.
    const first = await heldResync(backend, pending);
    expect(first.sessionId).toBe("s1");
    const target = row("待打开会话");
    await target.click();
    await expect.poll(() => pending.length).toBe(2);
    expect(pending.map((held) => held.sessionId)).toEqual(["s1", "s2"]);
    if (targetFails) {
      fail(1, "Target unavailable");
      await expect(page.locator(".toast-body")).toContainText(
        "Target unavailable",
      );
      await expect(target).toHaveAttribute("aria-busy", "false");
    }
    // s2 has not committed, so this held socket is still the current s1
    // subscription. A replacement snapshot would be adopted. Release the
    // original one instead: it must not open another s1 socket.
    const s1Before = backend.sessionSockets.filter(
      (socket) => sessionOf(socket) === "s1",
    ).length;
    backend.releaseSubscription(0);
    expect(pending.map((held) => held.sessionId)).toEqual(
      targetFails ? [] : ["s2"],
    );
    await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
    await expect(page.getByText("Opened s1", { exact: true })).toHaveCount(0);
    expect(
      backend.sessionSockets.filter((socket) => sessionOf(socket) === "s1"),
    ).toHaveLength(s1Before);
    if (targetFails) {
      await target.click();
      await expect.poll(() => pending.length).toBe(1);
      expect(pending[0].sessionId).toBe("s2");
    } else {
      await target.click();
      expect(pending).toHaveLength(1);
      await expect(target).toHaveAttribute("aria-busy", "true");
    }
    succeed(0);
    await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
    await expect(page).toHaveURL(/#session\/s2$/);
  });
}

test("new-session resync survives an outstanding old-session refresh", async ({
  page,
}) => {
  const { backend, pending, succeed, row } = await heldSessionNavigation(page);
  await heldResync(backend, pending);
  await row("待打开会话").click();
  await expect.poll(() => pending.length).toBe(2);
  expect(pending.map((held) => held.sessionId)).toEqual(["s1", "s2"]);
  succeed(1, {
    subscription_id: "navigation-1",
    generation: "navigation-generation",
  });
  await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s2$/);
  // The fixture stamps a fresh identity on every connection and `backend.event`
  // addresses the first socket, so neither names the subscription s2 accepted.
  await sendResync(backend, pending, "s2");
  // Replacing s1 closes its outstanding refresh before s2 recovers.
  await expect.poll(() => pending.map((held) => held.sessionId)).toEqual(["s2"]);
  // Committing s2 stops the previous socket, which also closes this held
  // reconnect. A closed route cannot accept another frame, so the observable
  // result is that the s2 view stays and no further s1 socket opens.
  const s1Before = backend.sessionSockets.filter(
    (socket) => sessionOf(socket) === "s1",
  ).length;
  await expect(page).toHaveURL(/#session\/s2$/);
  await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
  await expect(page.getByText("Opened s1", { exact: true })).toHaveCount(0);
  expect(
    backend.sessionSockets.filter((socket) => sessionOf(socket) === "s1"),
  ).toHaveLength(s1Before);
  expect(pending.map((held) => held.sessionId)).toEqual(["s2"]);
  const refresh = pending.findIndex((held) => held.sessionId === "s2");
  succeed(refresh);
  await expect(page).toHaveURL(/#session\/s2$/);
  await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
});

test("same-session resync still drains a queued canonical refresh", async ({
  page,
}) => {
  const { backend, pending, succeed } = await heldSessionNavigation(page);
  const before = backend.sessionSockets.filter(
    (socket) => sessionOf(socket) === "s1",
  ).length;
  // The first resync closes the committed socket, so it cannot carry a second
  // event. The canonical refresh it opened is the one a later resync drains.
  await heldResync(backend, pending);
  expect(pending.map((held) => held.sessionId)).toEqual(["s1"]);
  succeed(0);
  await heldResync(backend, pending);
  expect(pending.map((held) => held.sessionId)).toEqual(["s1"]);
  succeed(0);
  await expect(page.getByText("Opened s1", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s1$/);
  expect(
    backend.sessionSockets.filter((socket) => sessionOf(socket) === "s1"),
  ).toHaveLength(before + 2);
});

/** A `resync_required` closes the committed session socket and reopens it.
 * The fixture keeps each socket's accepted identity, so this names that
 * identity rather than the connection-global value. */
async function heldResync(
  backend: Awaited<ReturnType<typeof nativeBackend>>,
  pending: { socket: unknown; sessionId: string }[],
  sessionId = "s1",
) {
  const before = pending.length;
  await sendResync(backend, pending, sessionId);
  await expect.poll(() => pending.length).toBe(before + 1);
  return pending[before]!;
}

async function sendResync(
  backend: Awaited<ReturnType<typeof nativeBackend>>,
  pending: { socket: unknown; sessionId: string }[],
  sessionId: string,
) {
  const committed = [...backend.sessionSockets]
    .reverse()
    .find(
      (socket) =>
        sessionOf(socket) === sessionId &&
        !pending.some((held) => held.socket === socket),
    );
  const accepted = committed ? backend.connection(committed) : undefined;
  if (!committed || !accepted)
    throw Error(`No committed socket for ${sessionId}`);
  committed.send(
    JSON.stringify({
      v: 1,
      type: "event",
      subscription_id: accepted.subscription,
      generation: accepted.generation,
      sequence: accepted.sequence + 1,
      session_id: sessionId,
      event: "resync_required",
      data: {},
    }),
  );
}

function sessionOf(socket: { url: () => string }) {
  return decodeURIComponent(new URL(socket.url()).pathname.split("/")[4]);
}

function navigationExecutor(): ClientBinding {
  const question = {
    invocation_id: "navigation-question",
    parent_session_id: "s1",
    session_id: "s1",
    call_id: "navigation-question-call",
    tool: "ask_user_question",
    arguments: {
      questions: [{ id: "keep", question: "Keep this pending question?" }],
    },
    epoch: 0,
    turn_id: 1,
    round_id: 1,
    catalog_digest: "navigation-digest",
    status: "pending" as const,
    created_at_ms: Date.now(),
    deadline_ms: Date.now() + 300000,
  };
  return {
    role: "executor",
    lease_id: "navigation-lease",
    catalog_digest: "navigation-digest",
    definitions: CLIENT_TOOL_DEFINITIONS,
    calls: [question],
    pending: [question],
  };
}

function navigationPermission(): PermissionRequest {
  return {
    request_id: "navigation-permission",
    parent_session_id: "s1",
    session_id: "s1",
    call_id: "navigation-permission-call",
    agent: "coding",
    mode: "execute",
    tool: "shell",
    arguments: { command: "echo navigation" },
    revision: 4,
    created_at_ms: Date.now(),
    expires_at_ms: Date.now() + 300000,
  };
}

test("target subscription precedes old executor unbind and commits while unbind is deferred", async ({
  page,
}) => {
  const { backend, pending, succeed, row } = await heldSessionNavigation(page, {
    clientTools: navigationExecutor(),
  });
  const unbinds: { sessionId: string; params: unknown }[] = [];
  backend.handleSessionCommand((command, sessionId) => {
    if (command.method === "client_tools.unbind")
      unbinds.push({ sessionId, params: command.params });
  });
  await expect(
    page.getByText("Keep this pending question?", { exact: true }),
  ).toBeVisible();
  const target = row("待打开会话");
  const start = backend.commands.length;
  await target.click();
  await expect.poll(() => pending.length).toBe(1);
  // The visible conversation keeps its executor until the replacement snapshot
  // commits, so the unbind cannot precede that subscription.
  expect(
    backend.commands
      .slice(start)
      .filter((command) => command.method === "client_tools.unbind"),
  ).toHaveLength(0);
  await expect(
    page.getByText("Keep this pending question?", { exact: true }),
  ).toBeVisible();
  succeed(0);
  await expect(page.getByText("Opened s2", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/#session\/s2$/);
  // The fixture answers the unbind itself; the observable ordering is that the
  // target snapshot committed before the old executor was released.
  await expect
    .poll(
      () =>
        backend.commands.filter(
          (command) => command.method === "client_tools.unbind",
        ).length,
    )
    .toBe(1);
  expect(unbinds).toEqual([
    { sessionId: "s1", params: { lease_id: "navigation-lease" } },
  ]);
  await expect(
    page.getByText("Keep this pending question?", { exact: true }),
  ).toHaveCount(0);
});

test("failed target retains old executor lease, pending question and actionable permission", async ({
  page,
}) => {
  const { backend, pending, fail, row } = await heldSessionNavigation(page, {
    clientTools: navigationExecutor(),
    permissionRequests: [navigationPermission()],
  });
  const permission = page.getByTestId("permission-request");
  const allow = permission.getByRole("button", {
    name: "允许本次",
    exact: true,
  });
  await expect(allow).toBeEnabled();
  await expect(
    page.getByText("Keep this pending question?", { exact: true }),
  ).toBeVisible();
  const start = backend.commands.length;
  await row("待打开会话").click();
  await expect.poll(() => pending.length).toBe(1);
  await expect(allow).toBeEnabled();
  await expect(
    page.getByText("Keep this pending question?", { exact: true }),
  ).toBeVisible();
  fail(0, "Target subscription failed");
  await expect(page.locator(".toast-body")).toContainText(
    "Target subscription failed",
  );
  await expect(page).toHaveURL(/#session\/s1$/);
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await expect(
    page.getByText("Keep this pending question?", { exact: true }),
  ).toBeVisible();
  await expect(allow).toBeEnabled();
  expect(
    backend.commands
      .slice(start)
      .filter((command) => command.method === "client_tools.unbind"),
  ).toHaveLength(0);
  await allow.click();
  await expect
    .poll(
      () =>
        backend.commands.filter(
          (command) => command.method === "permission.reply",
        ).length,
    )
    .toBe(1);
  const reply = backend.commands.find(
    (command) => command.method === "permission.reply",
  );
  expect(reply.params).toEqual({
    request_id: "navigation-permission",
    lease_id: "navigation-lease",
    decision: "allow",
  });
  await expect(permission).toHaveCount(0);
});

test("two completed turns settle idle and leave the composer ready for a third", async ({
  page,
}) => {
  await emptyPluginInventory(page);
  const backend = await nativeBackend(page);
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await connectHostUI(page);
  for (const [index, prompt] of ["first input", "second input"].entries()) {
    await page.getByLabel("消息", { exact: true }).fill(prompt);
    await page.getByTitle("发送 (Enter)").click();
    await expect
      .poll(
        () => backend.commands.filter((c) => c.method === "turn.queue").length,
      )
      .toBe(index + 1);
    // The fixture publishes the admitted turn as running. The observation uses
    // the operation id the queued command actually sent.
    const queued = backend.commands.filter((c) => c.method === "turn.queue");
    const operationId = String(queued[index].params.operation_id);
    await expect(page.locator(".composer-busy-actions")).toBeVisible();
    backend.event("model_observation", {
      operation_id: operationId,
      call_id: `call-${index}`,
      phase: "text_delta",
      text: `preview-${index}`,
    });
    await expect(
      page.getByText(`preview-${index}`, { exact: true }),
    ).toBeVisible();
    backend.finish(`canonical answer ${index}`);
    backend.event("turn", { id: operationId, status: "completed" });
    await expect(
      page.getByText(`canonical answer ${index}`, { exact: true }),
    ).toBeVisible();
    await expect(page.locator(".composer-busy-actions")).toHaveCount(0);
    await expect(
      page.getByText(`preview-${index}`, { exact: true }),
    ).toHaveCount(0);
    await expect(page.getByLabel("消息", { exact: true })).toBeEnabled();
    await expect(page.locator('[data-busy="true"]')).toHaveCount(0);
  }
  await page
    .getByLabel("消息", { exact: true })
    .fill("third input remains editable");
  await expect(page.getByTitle("发送 (Enter)")).toBeEnabled();
  expect(
    backend.commands
      .filter((c) => c.method === "turn.queue")
      .map((c) => c.params.operation_id),
  ).toHaveLength(2);
  expect(
    backend.nativeUrls.every((url) => new URL(url).pathname === "/api/v1/ws"),
  ).toBe(true);
});


test("reconnect preserves the draft and observes the original lost input receipt", async ({ page }) => {
  await emptyPluginInventory(page);
  const backend = await nativeBackend(page, {
    sessionCommand: (command) => command.method === "turn.queue"
      ? new Promise<{ data: unknown }>(() => {})
      : undefined,
  });
  const observed: string[] = [];
  await page.route("**/api/v1/sessions/s1/operations/*", (route) => {
    observed.push(new URL(route.request().url()).pathname.split("/").at(-1)!);
    return route.fulfill({ status: 404, json: { error: { code: "not_found", message: "Not observed yet" } } });
  });
  await page.goto("/#session/s1");
  await connectHostUI(page);
  const composer = page.getByLabel("消息", { exact: true });
  await composer.fill("draft whose receipt is lost");
  await page.getByTitle("发送 (Enter)").click();
  const mutations = () => backend.commands.filter((command) => command.method === "turn.queue");
  await expect.poll(() => mutations().length).toBe(1);
  const operation = mutations()[0].params.operation_id;
  const live = backend.sessionSockets.at(-1)!;
  backend.holdNextSubscription();
  await live.close({ code: 4001 });
  await expect(page.getByRole("status").filter({ hasText: "正在恢复会话连接" })).toBeVisible();
  await expect.poll(() => observed).toContain(operation);
  await expect(composer).toHaveValue("draft whose receipt is lost");
  await expect(composer).toBeEnabled();
  await expect(page.getByTitle("发送 (Enter)")).toHaveCount(0);
  await composer.press("Enter");
  expect(mutations()).toHaveLength(1);
  await expect.poll(() => backend.pendingSubscriptions.length).toBe(1);
  backend.releaseSubscription();
  await expect(page.getByRole("status").filter({ hasText: "正在恢复会话连接" })).toHaveCount(0);
  await expect(composer).toHaveValue("draft whose receipt is lost");
  expect(observed.every((id) => id === operation)).toBe(true);
  expect(mutations()).toHaveLength(1);
});

test("agentInitRetryRequired disables SessionRail Fork and composer + menu Undo/Redo/Compact/Checkpoint actions", async ({
  page,
}) => {
  const backend = await nativeBackend(page, {
    extraMethods: [
      "session.retry_agent_init",
      "session.fork",
      "session.compact",
      "history.travel",
      "checkpoint.create",
    ],
  });
  const snapshot = backend.snapshot();
  snapshot.messages_truncated = true;
  snapshot.session.agent_init_retry_required = true;
  snapshot.session.accepts_user_input = false;
  snapshot.history = {
    undo: true,
    redo: true,
    checkpoint: true,
  } as any;
  await page.goto("/#session/s1");
  await connectHostUI(page);
  await expect(page.getByTestId("retry-agent-init")).toBeEnabled();

  const row = page.getByTestId("session-item").first();
  await row.hover();
  await row.getByTitle("更多操作", { exact: true }).click();
  const forkBtn = page
    .locator(".session-menu")
    .getByRole("button", { name: "分叉会话", exact: true });
  const compactBtn = page
    .locator(".session-menu")
    .getByRole("button", { name: "压缩上下文", exact: true });
  const archiveBtn = page
    .locator(".session-menu")
    .getByRole("button", { name: "归档会话", exact: true });
  const deleteBtn = page
    .locator(".session-menu")
    .getByRole("button", { name: "删除会话", exact: true });
  await expect(forkBtn).toBeDisabled();
  await expect(compactBtn).toBeDisabled();
  await expect(archiveBtn).toBeEnabled();
  await expect(deleteBtn).toBeEnabled();
  await page.keyboard.press("Escape");

  await page.getByLabel("快捷操作与工具", { exact: true }).click();
  const actionMenu = page.getByTestId("composer-action-menu");
  for (const label of ["压缩", "撤销上一轮", "重做上一轮", "保存检查点"]) {
    await expect(actionMenu.getByRole("option", { name: new RegExp(label) })).toBeDisabled();
  }

  await expect(actionMenu.getByRole("option", { name: /加载更早历史/ })).toBeEnabled();
  await expect(page.getByTestId("composer-agent-pill")).toBeDisabled();
  await expect(page.getByTestId("composer-model-pill")).toBeDisabled();
  const dispatchResult = await page.evaluate(async () => {
    const { handleSecondaryDispatch } = await import(
      "/src/state/store/dispatch-actions.ts"
    );
    const { handlePopupDispatch } = await import(
      "/src/state/store/dispatch-popups.ts"
    );
    const rpcCalls: string[] = [];
    const updates: any[] = [];
    const ctx: any = {
      getState: () => ({
        sessionId: "s1",
        agentInitRetryRequired: true,
        sessions: [{ id: "s1", title: "原生会话", revision: 1 }],
        popup: { type: "none" },
      }),
      update: (value: any) => updates.push(value),
      call: async (method: string) => {
        rpcCalls.push(method);
        return {};
      },
    };
    const errors: Record<string, string> = {};
    for (const action of [
      { type: "Checkpoint" },
      { type: "RevertTurn", value: "m1" },
      { type: "RetryTurn", value: "op1" },
      { type: "HistoryUndo" },
      { type: "HistoryRedo" },
    ]) {
      try {
        await handleSecondaryDispatch(ctx, action as any);
      } catch (err) {
        errors[action.type] = err instanceof Error ? err.message : String(err);
      }
    }
    const compactOpened = await handlePopupDispatch(
      ctx,
      { type: "OpenCompact", value: "s1" } as any,
    );
    return {
      rpcCalls,
      errors,
      compactOpened,
      popupOpened: updates.some((u) => u.popup),
    };
  });
  expect(dispatchResult.rpcCalls).toEqual([]);
  expect(dispatchResult.compactOpened).toBe(true);
  expect(dispatchResult.popupOpened).toBe(false);
  for (const key of ["Checkpoint", "RevertTurn", "RetryTurn", "HistoryUndo", "HistoryRedo"]) {
    expect(dispatchResult.errors[key]).toBeTruthy();
  }
});
