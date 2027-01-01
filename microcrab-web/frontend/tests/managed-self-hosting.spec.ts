import {
  expect,
  test,
  type Locator,
  type Page,
  type Route,
} from "@playwright/test";
import type {
  InstanceProviderDto,
  InstanceProviderSpecInput,
  InstanceReceiptDto,
} from "../src/client/instance";
import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const FRONTEND_ROOT = path.resolve(HERE, "..");
const REPO_ROOT = path.resolve(FRONTEND_ROOT, "../../..");
const ADMIN_USER = "admin";
const ADMIN_PASS = "StrongLocalPassword!123";
const KEY_CANARY = "sk-ephemeral-l2-canary";
const SEEDED_GOOGLE_KEY = "sk-seeded-google-key";

const resolveServerBin = () =>
  process.env.MICROCRAB_MANAGED_SERVER_BIN ??
  path.join(
    REPO_ROOT,
    "target",
    "root-build",
    "integration",
    "debug",
    process.platform === "win32" ? "microcrab-server.exe" : "microcrab-server",
  );

const resolveAgentPath = () =>
  process.env.MICROCRAB_TEST_UNIVERSAL_COMPONENT ??
  path.join(REPO_ROOT, ".microcrab", "agents", "universal.wasm");

// Capture the route before the UI action. Forward the real request and let the
// caller decide when to deliver its response, even across a page navigation.
async function forwardOnce(page: Page, path: string, method = "GET") {
  let capture!: (route: Route) => void;
  const pending = new Promise<Route>((resolve) => {
    capture = resolve;
  });
  await page.route("**/api/v1/" + path, capture, { times: 1 });
  return async () => {
    const route = await pending;
    const request = route.request();
    expect(request.method(), path).toBe(method);
    const response = await route.fetch();
    expect(response.status(), path).toBe(200);
    return { request, response, release: () => route.fulfill({ response }) };
  };
}

const flushFrames = (page: Page) =>
  page.evaluate(
    () =>
      new Promise<void>((r) =>
        requestAnimationFrame(() => requestAnimationFrame(() => r())),
      ),
  );

function stageFrontendDir(): { dir: string; cleanup: () => void } {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "mc-managed-ui-"));
  const distDir = path.join(FRONTEND_ROOT, "dist");
  const publicBase =
    process.env.MICROCRAB_MANAGED_PUBLIC_DIR ?? path.join(REPO_ROOT, "public");
  if (!fs.existsSync(path.join(distDir, "index.html")))
    throw new Error(
      `Missing built frontend dist at ${distDir}; run cargo xtask frontend build`,
    );
  fs.cpSync(distDir, dir, { recursive: true, dereference: true });
  for (const sub of ["browser-host", "plugins"]) {
    const src = path.join(publicBase, sub);
    const dst = path.join(dir, sub);
    if (fs.existsSync(src) && !fs.existsSync(dst))
      fs.cpSync(src, dst, { recursive: true, dereference: true });
  }
  return {
    dir,
    cleanup: () => fs.rmSync(dir, { recursive: true, force: true }),
  };
}

async function freeLoopbackPort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (!addr || typeof addr === "string")
        return srv.close(() => reject(new Error("port allocation failed")));
      srv.close((err) => (err ? reject(err) : resolve(addr.port)));
    });
  });
}

async function waitForStatus(
  origin: string,
  proc: ChildProcess,
): Promise<void> {
  const deadline = Date.now() + 20_000;
  let lastErr = "";
  while (Date.now() < deadline) {
    if (proc.exitCode !== null)
      throw new Error(
        `managed server exited early (${proc.exitCode}): ${lastErr}`,
      );
    try {
      const res = await fetch(`${origin}/api/v1/setup/status`);
      if (res.ok) return;
      lastErr = `HTTP ${res.status}`;
    } catch (err) {
      lastErr = String(err);
    }
    await new Promise((r) => setTimeout(r, 75));
  }
  throw new Error(
    `Timed out waiting for ${origin}/api/v1/setup/status: ${lastErr}`,
  );
}

async function startManagedServer(
  frontendDir: string,
): Promise<{ origin: string; close: () => Promise<void> }> {
  const serverBin = resolveServerBin();
  const agentPath = resolveAgentPath();
  if (!fs.existsSync(serverBin))
    throw new Error(`Missing candidate server binary at ${serverBin}`);
  if (!fs.existsSync(agentPath))
    throw new Error(`Missing staged universal Agent at ${agentPath}`);
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "mc-managed-"));
  const workDir = path.join(root, "work");
  const dataDir = path.join(root, "data");
  fs.mkdirSync(workDir);
  fs.mkdirSync(dataDir);
  const listen = `127.0.0.1:${await freeLoopbackPort()}`;
  const origin = `http://${listen}`;
  let stderr = "";
  const proc = spawn(
    serverBin,
    [
      "--managed",
      "--listen",
      listen,
      "--work-dir",
      workDir,
      "--data-dir",
      dataDir,
      "--frontend-dir",
      frontendDir,
      "--agent",
      agentPath,
    ],
    { stdio: ["ignore", "ignore", "pipe"] },
  );
  proc.stderr.on("data", (chunk) => {
    stderr += chunk.toString();
  });
  const close = async () => {
    if (proc.exitCode === null && proc.signalCode === null) {
      const exited = once(proc, "exit", { signal: AbortSignal.timeout(5000) });
      proc.kill();
      await exited;
    }
    fs.rmSync(root, { recursive: true, force: true });
  };
  try {
    await waitForStatus(origin, proc);
    return { origin, close };
  } catch (err) {
    await close();
    throw new Error(String(err) + "\nstderr: " + stderr);
  }
}

async function startMockProvider(): Promise<{
  baseUrl: string;
  close: () => Promise<void>;
}> {
  const srv = http.createServer((req, res) => {
    res.setHeader("content-type", "application/json");
    if ((req.url ?? "/").includes("/models")) {
      res.end(
        JSON.stringify({
          object: "list",
          data: [{ id: "mock-model", object: "model" }],
          models: [{ name: "models/gemini-2.5-pro" }],
        }),
      );
      return;
    }
    res.end(
      JSON.stringify({
        id: "chatcmpl-mock",
        object: "chat.completion",
        choices: [
          {
            index: 0,
            message: { role: "assistant", content: "ok" },
            finish_reason: "stop",
          },
        ],
      }),
    );
  });
  await new Promise<void>((r) => srv.listen(0, "127.0.0.1", () => r()));
  const addr = srv.address();
  if (!addr || typeof addr === "string")
    throw new Error("mock provider bind failed");
  return {
    baseUrl: `http://127.0.0.1:${addr.port}`,
    close: () => new Promise<void>((r) => srv.close(() => r())),
  };
}

async function claimAndLoginLocal(page: Page, origin: string) {
  await page.goto(`${origin}/`);
  await expect(page).toHaveURL(/\/login$/);
  const wizard = page.getByTestId("setup-wizard");
  await expect(wizard).toHaveAttribute("data-step", "identity");
  const form = page.getByTestId("setup-local-form");
  await form.locator('input[name="username"]').fill(ADMIN_USER);
  await form.locator('input[name="display_name"]').fill("Local Admin");
  await form.locator('input[name="password"]').fill(ADMIN_PASS);
  await form.locator('input[name="confirm_password"]').fill(ADMIN_PASS);
  await page.getByTestId("setup-local-submit").click();
  await expect(wizard).toHaveAttribute("data-step", "storage_provider");
}

async function readJson(page: Page, url: string) {
  const res = await page.request.get(url);
  expect(res.status(), url).toBe(200);
  return res.json();
}

function responseFor(page: Page, path: string, method = "GET") {
  return page.waitForResponse(
    (r) =>
      r.request().method() === method &&
      new URL(r.url()).pathname === "/api/v1/" + path,
  );
}

async function instanceRead(
  page: Page,
  name: string,
  action: () => Promise<unknown>,
) {
  const [response] = await Promise.all([
    responseFor(page, "instance/" + name),
    action(),
  ]);
  expect(response.status(), name).toBe(200);
  await response.finished();
  return response;
}

// Verify the real apply result before the login page unloads. A legal socket
// cannot race a later test-side readiness poll once the response is released.
async function applyReviewAndVerifyReady(
  page: Page,
  origin: string,
  onReady?: () => void,
) {
  await page.getByTestId("setup-next-review").click();
  await expect(page.getByTestId("setup-review-panel")).toBeVisible();
  const button = page.getByTestId("setup-apply-button");
  await expect(button).toBeEnabled();
  const apply = await forwardOnce(page, "setup/apply", "POST");
  await button.click();
  const { request, response, release } = await apply();
  const { operation_id } = request.postDataJSON();
  expect(operation_id).toMatch(/^[0-9a-f-]{36}$/);
  const body = await response.json();
  expect(body.operation_id).toBe(operation_id);
  const { binding_id } = body;
  expect(binding_id).toMatch(/^[0-9a-f-]{36}$/);
  await expect
    .poll(() => readJson(page, origin + "/api/v1/setup/status"), {
      timeout: 15000,
    })
    .toMatchObject({ phase: "ready", ready: true });
  const op = await readJson(
    page,
    origin + "/api/v1/setup/operations/" + operation_id,
  );
  expect(op).toMatchObject({ operation_id, status: "completed", binding_id });
  onReady?.();
  await release();
  return binding_id as string;
}

async function signInExistingLocal(page: Page, origin: string) {
  await page.goto(`${origin}/login`);
  const form = page.getByTestId("auth-local-login-form");
  await expect(form).toBeVisible();
  await form.locator('input[name="username"]').fill(ADMIN_USER);
  await form.locator('input[name="password"]').fill(ADMIN_PASS);
  await page.getByTestId("auth-login-submit").click();
  await expect(page).not.toHaveURL(/\/login$/);
}

const openProviderEdit = (view: Locator, id: string) =>
  view
    .locator(".setup-field")
    .filter({ hasText: id })
    .getByRole("button")
    .first()
    .click();

const fetchProviders = async (
  page: Page,
  origin: string,
): Promise<{ has_default: boolean; items: InstanceProviderDto[] }> =>
  readJson(page, origin + "/api/v1/instance/providers");

const fetchReceipts = async (
  page: Page,
  origin: string,
): Promise<InstanceReceiptDto[]> =>
  (await readJson(page, origin + "/api/v1/instance/receipts?limit=100")).items;

let staged: { dir: string; cleanup: () => void };
test.beforeAll(() => {
  staged = stageFrontendDir();
});
test.afterAll(() => {
  staged?.cleanup();
});

test("L1: fresh managed root completes Local setup, preserves bootstrap navigation, checks identity/history/socket, and persists", async ({
  page,
  context,
}) => {
  const srv = await startManagedServer(staged.dir);
  let prematureSockets = 0;
  let wsFramesSent = 0;
  let wsFramesRecv = 0;
  let claimPosts = 0;
  let applyPosts = 0;
  const instanceVaultHeaders: string[] = [];
  let isReadyPhase = false;

  context.on("request", (req) => {
    if (
      req.method() === "POST" &&
      req.url().endsWith("/api/v1/setup/identity/local")
    )
      claimPosts += 1;
    if (req.method() === "POST" && req.url().endsWith("/api/v1/setup/apply"))
      applyPosts += 1;
    if (
      req.url().includes("/api/v1/instance/") &&
      req.headers()["x-microcrab-vault-key"]
    )
      instanceVaultHeaders.push(req.url());
  });
  const attachWs = (target: Page) => {
    target.on("websocket", (ws) => {
      if (!ws.url().includes("/api/v1/ws")) return;
      if (isReadyPhase) {
        ws.on("framesent", () => {
          wsFramesSent += 1;
        });
        ws.on("framereceived", () => {
          wsFramesRecv += 1;
        });
      } else prematureSockets++;
    });
  };
  attachWs(page);
  context.on("page", attachWs);

  try {
    await claimAndLoginLocal(page, srv.origin);
    await page.goto(`${srv.origin}/#/dashboard/instance/providers`);
    await expect(page).toHaveURL(/\/login$/);
    await expect(page.getByTestId("setup-wizard")).toHaveAttribute(
      "data-step",
      "storage_provider",
    );
    expect(prematureSockets).toBe(0);

    await page.reload();
    await expect(page.getByTestId("setup-wizard")).toHaveAttribute(
      "data-step",
      "storage_provider",
    );
    const secondTab = await context.newPage();
    try {
      await secondTab.goto(`${srv.origin}/`);
      await expect(secondTab).toHaveURL(/\/login$/);
      await expect(secondTab.getByTestId("setup-wizard")).toHaveAttribute(
        "data-step",
        "storage_provider",
      );
    } finally {
      await secondTab.close();
    }

    // Saved draft vs unsaved edits & stale banner clearing.
    await page.getByTestId("setup-storage-test").click();
    const storageStatus = page.locator("form").first().getByRole("status");
    await expect(storageStatus).toBeVisible();
    await page
      .locator('input[name="storage_backend"][value="postgres"]')
      .check();
    await expect(storageStatus).toHaveCount(0);
    await page.locator('input[name="storage_backend"][value="sqlite"]').check();
    await page.getByTestId("setup-storage-test").click();
    await expect(storageStatus).toBeVisible();

    await page
      .locator('input[name="provider_mode"][value="configured"]')
      .check();
    await page.getByTestId("setup-next-review").click();
    const reviewPanel = page.getByTestId("setup-review-panel");
    await expect(reviewPanel).toContainText("sqlite");
    await expect(reviewPanel).toContainText("skip");
    await reviewPanel.getByRole("button").first().click();
    await expect(page.getByTestId("setup-wizard")).toHaveAttribute(
      "data-step",
      "storage_provider",
    );
    await page.locator('input[name="provider_mode"][value="skip"]').check();
    await page.getByTestId("setup-provider-save").click();
    await expect(page.locator("form").nth(1).getByRole("status")).toBeVisible();

    const bindingId = await applyReviewAndVerifyReady(page, srv.origin, () => {
      isReadyPhase = true;
    });
    expect(claimPosts).toBe(1);
    expect(applyPosts).toBe(1);
    await expect(page).toHaveURL(/#\/dashboard\/instance\/providers$/, {
      timeout: 15_000,
    });
    await expect(page.getByTestId("instance-providers-view")).toBeVisible();
    await expect.poll(() => wsFramesSent).toBeGreaterThan(0);
    await expect.poll(() => wsFramesRecv).toBeGreaterThan(0);

    const ownerOfInstallation = async (target: Page) => {
      const status = await readJson(
        target,
        srv.origin + "/api/v1/instance/status",
      );
      expect(status.binding.binding_id).toBe(bindingId);
      const session = await readJson(target, srv.origin + "/api/auth/session");
      expect(session.principal.owner).toBeTruthy();
      return session.principal.owner;
    };
    const ownerBefore = await ownerOfInstallation(page);

    // One-use return is consumed after first navigation.
    await page.goto(`${srv.origin}/`);
    await expect(page.getByTestId("instance-providers-view")).toHaveCount(0);
    await expect(page).not.toHaveURL(/#\/dashboard\/instance\/providers$/);

    // Hold bootstrap until navigation has committed.
    const visit = (tab: string) =>
      page.goto(srv.origin + "/#/dashboard/instance/" + tab);
    const panel = (tab: string) =>
      page.getByTestId("instance-" + tab + "-view");
    const duringStartup = async () => {
      await page.goto("about:blank");
      const models = await forwardOnce(page, "models");
      await instanceRead(page, "overview", () => visit("overview"));
      const { release } = await models();
      await expect(panel("overview")).toContainText("ready");
      return async () => {
        const settings = responseFor(page, "settings");
        await release();
        expect((await settings).status()).toBe(200);
        await flushFrames(page);
      };
    };
    const finishNavigation = await duringStartup();
    await instanceRead(page, "limits", () =>
      page.getByTestId("dashboard-nav-instance-limits").click(),
    );
    const limits = panel("limits").locator("form");
    await expect(page).toHaveURL(/#\/dashboard\/instance\/limits$/);
    await expect(limits).toBeVisible();
    await finishNavigation();
    await expect(page).toHaveURL(/#\/dashboard\/instance\/limits$/);
    await expect(limits).toBeVisible();
    await expect(panel("overview")).toHaveCount(0);

    const finishExit = await duringStartup();
    await page.getByTestId("dashboard-back").click();
    await expect(page.getByTestId("dashboard")).toHaveCount(0);
    await finishExit();
    await expect(page.getByTestId("dashboard")).toHaveCount(0);

    // The installation contains the staged Agent and no shared providers yet.
    const loaded = async (tab: string, action = () => visit(tab)) => {
      const resp = await instanceRead(page, tab, action);
      const view = panel(tab);
      await expect(view).toBeVisible();
      await expect(view.getByRole("status")).toHaveCount(0);
      await expect(view.getByRole("alert")).toHaveCount(0);
      return resp.json();
    };
    await loaded("limits");
    await expect(limits).toBeVisible();
    const agents = await loaded("agents");
    expect(agents.items.length).toBeGreaterThan(0);
    await expect(panel("agents")).toContainText(agents.items[0].agent_id);
    const providers = await loaded("providers");
    expect(providers.items).toHaveLength(0);
    await expect(
      panel("providers").locator("section").first().locator(".setup-help"),
    ).toBeVisible();
    const status = responseFor(page, "instance/status");
    await loaded("settings");
    expect((await status).status()).toBe(200);
    await expect(page.getByTestId("instance-settings-save")).toBeVisible();
    await page.goto(srv.origin + "/#/dashboard/instance");
    await expect(panel("settings")).toBeVisible();
    await page.goto(srv.origin + "/#/admin");
    await expect(page.getByTestId("dashboard")).toBeVisible();

    const emptyHistory = async (navigate: () => Promise<unknown>) => {
      const res = await instanceRead(page, "receipts", navigate);
      expect((await res.json()).items).toHaveLength(0);
      const history = panel("history");
      await expect(history.locator(".setup-help").nth(1)).toBeVisible();
      await expect(history.getByRole("alert")).toHaveCount(0);
      await expect(history.locator("table")).toHaveCount(0);
    };
    await emptyHistory(() => visit("history"));
    await page.goBack();
    await expect(page).toHaveURL(/#\/admin$/);
    await emptyHistory(() => page.goForward());
    await emptyHistory(() => page.getByTestId("dashboard-refresh").click());

    // Keyboard focus + scroll reset on overflowing dashboard content.
    await page.setViewportSize({ width: 1280, height: 320 });
    await page.goto(`${srv.origin}/#/dashboard/instance/providers`);
    await expect(page.getByTestId("instance-providers-view")).toBeVisible();
    const scrolled = await page.evaluate(() => {
      const el = document.querySelector(".sb-dashboard-content") as HTMLElement;
      el.scrollTop = 120;
      return el.scrollTop;
    });
    expect(scrolled).toBeGreaterThan(0);
    const agentsNav = page.getByTestId("dashboard-nav-instance-agents");
    await agentsNav.focus();
    await expect(agentsNav).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("instance-agents-view")).toBeVisible();
    expect(
      await page.evaluate(
        () =>
          (document.querySelector(".sb-dashboard-content") as HTMLElement)
            .scrollTop,
      ),
    ).toBe(0);
    await page.setViewportSize({ width: 1440, height: 1000 });

    // Reconnect from dashboard preserves selected tab.
    await page.getByTestId("dashboard").locator("button.user-card-btn").click();
    await page.getByRole("menu").getByRole("button").first().click();
    const reconnectSettings = responseFor(page, "settings");
    await page.getByRole("button", { name: /^(Reconnect|重新连接)$/ }).click();
    expect((await reconnectSettings).status()).toBe(200);
    await page.keyboard.press("Escape");
    await flushFrames(page);
    await expect(page).toHaveURL(/#\/dashboard\/instance\/agents$/);
    await expect(page.getByTestId("instance-agents-view")).toBeVisible();

    // Narrow 390px drawer navigation and return to chat.
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByTestId("dashboard").getByTestId("header-open-rail").click();
    await expect(page.getByTestId("dashboard-instance-group")).toBeVisible();
    await page.getByTestId("dashboard-nav-instance-overview").click();
    await expect(page.getByTestId("instance-overview-view")).toBeVisible();
    await page.getByTestId("dashboard").getByTestId("header-open-rail").click();
    await page.getByTestId("dashboard-back").click();
    await expect(page.getByTestId("dashboard")).toHaveCount(0);
    expect(instanceVaultHeaders).toEqual([]);
    expect(prematureSockets).toBe(0);

    // Fresh context preserves owner and binding identity.
    const fresh = await page.context().browser()!.newContext();
    try {
      const freshPage = await fresh.newPage();
      await signInExistingLocal(freshPage, srv.origin);
      expect(await ownerOfInstallation(freshPage)).toBe(ownerBefore);
      await freshPage.goto(`${srv.origin}/#/dashboard/instance/overview`);
      await expect(
        freshPage.getByTestId("instance-overview-view"),
      ).toContainText("ready");
    } finally {
      await fresh.close();
    }
  } finally {
    await srv.close();
  }
});

test("L2: ready Local instance verifies provider saves, readbacks, receipts, race safety, and key mutations without secret echo", async ({
  page,
}) => {
  const srv = await startManagedServer(staged.dir);
  const mockProvider = await startMockProvider();
  let getCount = 0;

  const seedProvider = async (
    id: string,
    spec: InstanceProviderSpecInput,
    opts: { isDefault: boolean; apiKey?: string },
  ) => {
    const res = await page.request.post(
      `${srv.origin}/api/v1/instance/providers`,
      {
        headers: { origin: srv.origin },
        data: {
          operation_id: crypto.randomUUID(),
          provider_id: id,
          expected_revision: 0,
          spec: {
            timeout_ms: 30000,
            max_request_bytes: null,
            google_function_response_media: false,
            ...spec,
          },
          api_key_mode: opts.apiKey ? "replace" : "remove",
          ...(opts.apiKey ? { api_key: opts.apiKey } : {}),
          is_default: opts.isDefault,
        },
      },
    );
    expect(res.status()).toBe(200);
  };

  const view = page.getByTestId("instance-providers-view");
  const submit = view.locator('button[type="submit"]');
  const refresh = () => page.getByTestId("dashboard-refresh").click();
  const refreshProviders = async () => {
    await instanceRead(page, "providers", refresh);
    await flushFrames(page);
  };
  const testProvider = async () => {
    const response = responseFor(page, "instance/providers/test", "POST");
    await view.locator("form button.ghost-btn").first().click();
    const res = await response;
    expect(res.status()).toBe(200);
    const request = res.request().postDataJSON();
    expect(request.api_key_mode).toBe("unchanged");
    expect(Object.hasOwn(request, "api_key")).toBe(false);
    await expect(view.getByRole("status")).toBeVisible();
    return request.spec;
  };
  const submitProvider = async () => {
    const response = responseFor(page, "instance/providers", "POST");
    await submit.click();
    return response;
  };
  const saveAndVerify = async (
    id: string,
    revision: number,
    mode: "unchanged" | "replace" | "remove",
    expected: Partial<InstanceProviderDto>,
  ) => {
    const res = await submitProvider();
    expect(res.status()).toBe(200);
    const req = res.request().postDataJSON();
    expect(req.provider_id).toBe(id);
    expect(req.expected_revision).toBe(revision - 1);
    expect(req.api_key_mode).toBe(mode);
    if (mode === "replace") expect(req.api_key === KEY_CANARY).toBe(true);
    else expect(Object.hasOwn(req, "api_key")).toBe(false);
    const body = await res.json();
    expect(body.operation_id).toBe(req.operation_id);
    const result = { provider_id: id, revision, ...expected };
    expect(body.provider).toMatchObject(result);
    const catalog = await fetchProviders(page, srv.origin);
    const serialized = JSON.stringify(catalog);
    for (const key of [KEY_CANARY, SEEDED_GOOGLE_KEY])
      expect(serialized.includes(key)).toBe(false);
    expect(catalog.items.find((row) => row.provider_id === id)).toMatchObject(
      result,
    );
    const receipts = await fetchReceipts(page, srv.origin);
    const matches = receipts.filter(
      (row) => row.operation_id === req.operation_id,
    );
    expect(matches).toHaveLength(1);
    expect(matches[0]).toMatchObject({
      action: "provider.upsert",
      object_label: "provider:" + id,
      revision,
      outcome: "succeeded",
    });
    return {
      spec: req.spec as InstanceProviderSpecInput,
      isDefault: req.is_default,
      preserveHeaders: req.preserve_headers,
      hasDefault: catalog.has_default,
    };
  };

  try {
    await claimAndLoginLocal(page, srv.origin);
    await page.getByTestId("setup-storage-test").click();
    await expect(
      page.locator("form").first().getByRole("status"),
    ).toBeVisible();
    await page.locator('input[name="provider_mode"][value="skip"]').check();
    await page.getByTestId("setup-provider-save").click();
    await expect(page.locator("form").nth(1).getByRole("status")).toBeVisible();
    await applyReviewAndVerifyReady(page, srv.origin);

    await seedProvider(
      "null-bytes",
      {
        protocol: "openai-compatible",
        auth: "bearer",
        endpoint: `${mockProvider.baseUrl}/v1/chat/completions`,
        model: "mock-model",
      },
      { isDefault: false },
    );

    page.on("request", (req) => {
      if (
        req.method() === "GET" &&
        req.url().endsWith("/api/v1/instance/providers")
      )
        getCount += 1;
    });

    await page.goto(`${srv.origin}/#/dashboard/instance/providers`);
    await expect(view).toContainText("null-bytes");
    const defaultBox = view.locator('form input[type="checkbox"]');
    await expect(defaultBox).toBeChecked();

    // 1. Timeout-only edit saved BEFORE manually toggling checkbox: rev 1 -> 2, is_default: false, no key.
    const getsBeforeEdit = getCount;
    await openProviderEdit(view, "null-bytes");
    expect(getCount).toBe(getsBeforeEdit);
    await expect(defaultBox).not.toBeChecked();
    await view.locator('input[inputmode="numeric"]').fill("15000");
    await refreshProviders();
    await expect(defaultBox).not.toBeChecked();
    await testProvider();
    const keyless = {
      timeout_ms: 15000,
      max_request_bytes: null,
      google_function_response_media: false,
    };
    const edited = await saveAndVerify("null-bytes", 2, "unchanged", {
      ...keyless,
      is_default: false,
      has_api_key: false,
    });
    expect(edited.spec).toMatchObject(keyless);
    expect(edited.isDefault).toBe(false);
    expect(edited.hasDefault).toBe(false);
    await expect(defaultBox).toBeChecked();
    await page.reload();
    await expect(view).toContainText("null-bytes");
    await expect(defaultBox).toBeChecked();

    // 2. Delayed real forwarded GET read-before-edit race + explicit check/refresh/uncheck/cancel.
    const nextCatalog = await forwardOnce(page, "instance/providers");
    await refresh();
    const { release } = await nextCatalog();
    await openProviderEdit(view, "null-bytes");
    await expect(defaultBox).not.toBeChecked();
    await instanceRead(page, "providers", release);
    await flushFrames(page);
    await expect(defaultBox).not.toBeChecked();

    await defaultBox.check();
    await refreshProviders();
    await expect(defaultBox).toBeChecked();
    await defaultBox.uncheck();
    await view.locator("form button.ghost-btn").last().click();
    await expect(defaultBox).toBeChecked();

    // 3. Keyed Google default: test AND save preserve headers, max_request_bytes, media; protocol switch clears media.
    await seedProvider(
      "google-media",
      {
        protocol: "google",
        auth: "native",
        endpoint: `${mockProvider.baseUrl}/v1beta`,
        model: "gemini-2.5-pro",
        timeout_ms: 60000,
        max_request_bytes: 2097152,
        google_function_response_media: true,
        headers: { "X-Tenant": "acme" },
      },
      { isDefault: true, apiKey: SEEDED_GOOGLE_KEY },
    );
    await refreshProviders();
    await expect(view).toContainText("google-media");
    await expect(defaultBox).not.toBeChecked();

    await openProviderEdit(view, "google-media");
    await expect(defaultBox).toBeChecked();
    await expect(view).toContainText("X-Tenant");
    await view.locator('input[inputmode="numeric"]').fill("45000");
    const google = {
      timeout_ms: 45000,
      max_request_bytes: 2097152,
      google_function_response_media: true,
    };
    expect(await testProvider()).toMatchObject(google);
    const retained = {
      header_names: ["X-Tenant"],
      has_api_key: true,
      is_default: true,
    };
    const saved = await saveAndVerify("google-media", 2, "unchanged", {
      ...retained,
      ...google,
      protocol: "google",
    });
    expect(saved.spec).toMatchObject(google);
    expect(saved.preserveHeaders).toBe(true);
    await expect(defaultBox).not.toBeChecked();

    await openProviderEdit(view, "google-media");
    await view.locator("form select").first().selectOption("openai-compatible");
    const switched = {
      ...google,
      protocol: "openai-compatible",
      google_function_response_media: false,
    };
    const changed = await saveAndVerify("google-media", 3, "unchanged", {
      ...retained,
      ...switched,
    });
    expect(changed.spec).toMatchObject(switched);
    expect(changed.preserveHeaders).toBe(true);

    // 4. Key replace (rev 3), remove (rev 4), empty replace 400 invariance, and redacted leak checks.
    await openProviderEdit(view, "null-bytes");
    await view.locator('input[name="provider_api_key_mode"]').nth(1).check();
    await view.locator('input[type="password"]').fill(KEY_CANARY);
    await saveAndVerify("null-bytes", 3, "replace", { has_api_key: true });
    const domText = await page.evaluate(
      () =>
        document.body.innerHTML +
        JSON.stringify({ ...localStorage, ...sessionStorage }),
    );
    expect(domText.includes(KEY_CANARY)).toBe(false);

    await openProviderEdit(view, "null-bytes");
    await view.locator('input[name="provider_api_key_mode"]').nth(2).check();
    await saveAndVerify("null-bytes", 4, "remove", { has_api_key: false });

    const receiptsBeforeEmpty = await fetchReceipts(page, srv.origin);
    const beforeEmpty = await fetchProviders(page, srv.origin);
    await openProviderEdit(view, "null-bytes");
    await view.locator('input[name="provider_api_key_mode"]').nth(1).check();
    const res = await submitProvider();
    expect(res.status()).toBe(400);
    const empty = res.request().postDataJSON();
    expect(empty.api_key_mode).toBe("replace");
    expect(Object.hasOwn(empty, "api_key")).toBe(false);
    expect((await res.json()).error.code).toBe("api_key_required");
    await expect(view.getByRole("alert")).toContainText(/api_key/i);
    expect(await fetchProviders(page, srv.origin)).toEqual(beforeEmpty);
    expect(await fetchReceipts(page, srv.origin)).toEqual(receiptsBeforeEmpty);

    await view.locator("form button.ghost-btn").last().click();
    await expect(
      view.locator('input[name="provider_api_key_mode"]'),
    ).toHaveCount(2);
    await expect(
      view.locator('input[name="provider_api_key_mode"]').nth(1),
    ).toBeChecked();
    await expect(defaultBox).not.toBeChecked();

    // 5. Verify populated provider.upsert receipt renders in Instance History.
    await instanceRead(page, "receipts", () =>
      page.goto(srv.origin + "/#/dashboard/instance/history"),
    );
    const row = page
      .getByTestId("instance-history-view")
      .locator("tbody tr")
      .first();
    await expect(row.locator("td").nth(0)).toHaveText("provider.upsert");
    await expect(row.locator("td").nth(1)).toHaveText("provider:null-bytes");
    await expect(row.locator("td").nth(3)).toHaveText("succeeded");
    await expect(row.locator("td").nth(4)).toHaveText("4");
  } finally {
    await srv.close();
    await mockProvider.close();
  }
});
