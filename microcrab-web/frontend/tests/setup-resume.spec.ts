import { expect, test, type Page } from "@playwright/test";

const ORIGIN = "http://127.0.0.1:18080";
const OP_ID = "11111111-2222-3333-4444-555555555555";
const BINDING_ID = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const APPLY_OP_KEY = "microcrab.setup.apply-op.v1";

const makeDraft = (overrides: Record<string, unknown> = {}) => ({
  draft_revision: 3,
  public_origin: ORIGIN,
  storage: { backend: "sqlite", checked: true, target: { backend: "sqlite" } },
  provider: { mode: "skip", checked: true, config: null },
  pending_apply_operation_id: null,
  pending_binding_id: null,
  ...overrides,
});

const makeSession = (overrides: Record<string, unknown> = {}) => ({
  authenticated: true,
  effective_role: { role: "admin" as const },
  principal: {
    owner: "admin-owner",
    subject: "admin-sub",
    display_name: "Admin",
    expires_at: Math.floor(Date.now() / 1000) + 3600,
  },
  ...overrides,
});

const makeStatus = (
  phase: "configuring" | "applying" | "ready",
  ready: boolean,
  overrides: Record<string, unknown> = {},
) => ({
  phase,
  authority_kind: "local",
  initialized: true,
  ready,
  server_origin: ORIGIN,
  ...overrides,
});

const readPendingOp = (page: Page) =>
  page.evaluate((k) => sessionStorage.getItem(k), APPLY_OP_KEY);

test("F1: entry decisions bypass setup or hold signed-out, deny personal console access, and clear PostgreSQL success banners", async ({
  page,
}) => {
  const oidcCfg = makeStatus("configuring", false, { authority_kind: "oidc" });
  const personal = makeSession({ effective_role: { role: "personal" } });
  const admin = makeSession();
  const declarative = makeSession({
    effective_role: undefined,
    principal: {
      ...admin.principal,
      owner: "decl-owner",
      subject: "decl-sub",
      display_name: "Decl",
    },
  });
  const dev = makeSession({ dev_oidc: true, effective_role: undefined });
  const degraded = makeStatus("ready", false, { authority_kind: "oidc" });
  const bypassCases = [
    { name: "personal", session: personal, setup: oidcCfg, probes: 0 },
    {
      name: "personal login",
      session: personal,
      setup: oidcCfg,
      probes: 1,
      url: "/login",
    },
    { name: "declarative", session: declarative, probes: 0 },
    { name: "dev_oidc", session: dev, probes: 0 },
    { name: "admin 404", session: admin, probes: 1 },
    { name: "degraded", session: admin, setup: degraded, probes: 1 },
  ];

  let active = bypassCases[0];
  let setupProbes = 0;
  let sessionChecks = 0;
  let wsAttempts = 0;
  page.on("websocket", (ws) => {
    if (ws.url().includes("/api/v1/ws")) wsAttempts += 1;
  });
  await page.route("**/api/auth/session", (route) => {
    sessionChecks += 1;
    return route.fulfill({ json: active.session });
  });
  await page.route("**/api/v1/setup/status", (route) => {
    setupProbes += 1;
    return route.fulfill({
      status: active.setup ? 200 : 404,
      json: active.setup ?? {},
    });
  });
  await page.route("**/api/v1/capabilities", (route) =>
    route.fulfill({ status: 503, json: { error: { code: "unavailable" } } }),
  );
  for (const tc of bypassCases) {
    active = tc;
    setupProbes = 0;
    sessionChecks = 0;
    wsAttempts = 0;
    await page.goto(tc.url ?? "/");
    await expect
      .poll(() => sessionChecks, { message: tc.name })
      .toBeGreaterThan(0);
    if (tc.probes > 0)
      await expect
        .poll(() => setupProbes, { message: tc.name })
        .toBe(tc.probes);
    else
      await expect
        .poll(() => wsAttempts, { message: tc.name })
        .toBeGreaterThan(0);
    await expect(page, tc.name).not.toHaveURL(/\/login$/);
    await expect(page.getByTestId("setup-wizard"), tc.name).toHaveCount(0);
    expect(setupProbes, tc.name).toBe(tc.probes);
  }

  // Personal user sees adminRequired alert and sends zero /api/v1/instance calls.
  await page.goto("about:blank");
  await page.unrouteAll({ behavior: "ignoreErrors" });
  const instanceHits: string[] = [];
  await page.routeWebSocket("**/api/v1/ws**", () => {});
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      json: personal,
    }),
  );
  await page.route("**/api/v1/setup/status", (route) =>
    route.fulfill({ json: makeStatus("ready", true) }),
  );
  await page.route("**/api/v1/instance/**", (route) => {
    instanceHits.push(route.request().url());
    return route.fulfill({
      status: 403,
      json: { error: { code: "forbidden", message: "forbidden" } },
    });
  });
  for (const seg of [
    "overview",
    "limits",
    "history",
    "agents",
    "providers",
    "settings",
  ]) {
    await page.goto(`/#/dashboard/instance/${seg}`);
    await expect(page.getByRole("alert")).toBeVisible();
    await expect(page.getByTestId(`instance-${seg}-view`)).toHaveCount(0);
  }
  expect(instanceHits).toEqual([]);

  // Explicit signed_out hold + PostgreSQL and provider success banner clearing.
  await page.unrouteAll({ behavior: "ignoreErrors" });
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({ json: makeSession() }),
  );
  await page.route("**/api/v1/setup/status", (route) =>
    route.fulfill({
      json: makeStatus("configuring", false, { draft: makeDraft() }),
    }),
  );
  await page.route("**/api/v1/setup/storage/test", (route) =>
    route.fulfill({
      json: {
        draft_revision: 4,
        ok: true,
        probe: {
          reachable: true,
          backend_kind: "postgres",
          classification: "empty",
        },
      },
    }),
  );
  await page.route("**/api/v1/setup/provider/test", (route) =>
    route.fulfill({
      json: { draft_revision: 5, ok: true, mode: "configured" },
    }),
  );
  await page.goto("/login?signed_out=1");
  await expect(page.getByTestId("setup-wizard")).toHaveCount(0);
  await expect(page.getByTestId("auth-login-submit")).toBeVisible();

  await page.goto("/login");
  await expect(page.getByTestId("setup-wizard")).toHaveAttribute(
    "data-step",
    "storage_provider",
  );
  const storageStatus = page.locator("form").first().getByRole("status");
  await page.locator('input[name="storage_backend"][value="postgres"]').check();
  await page.locator('input[name="pg_username"]').fill("microcrab");
  await page.getByTestId("setup-storage-test").click();
  await expect(storageStatus).toBeVisible();
  await page.locator('input[name="pg_host"]').fill("db.example.test");
  await expect(storageStatus).toHaveCount(0);

  await page.locator('input[name="provider_mode"][value="configured"]').check();
  await page
    .locator('input[name="endpoint"]')
    .fill("https://api.example.com/v1");
  await page.locator('input[name="model"]').fill("gpt-4o-mini");
  await page.getByTestId("setup-provider-save").click();
  const providerStatus = page.locator("form").nth(1).getByRole("status");
  await expect(providerStatus).toBeVisible();
  await page.locator('input[name="model"]').fill("gpt-4o");
  await expect(providerStatus).toHaveCount(0);
  await page.getByTestId("setup-provider-save").click();
  await expect(providerStatus).toBeVisible();
  await page.locator('input[name="provider_id"]').fill("primary");
  await expect(providerStatus).toHaveCount(0);
});

test("F2: interrupted apply resumes with server pending op, surfaces binding detail, and retries same operation ID", async ({
  page,
}) => {
  let wsAttempts = 0;
  let opStatus: "binding" | "completed" = "binding";
  let liveReady = false;
  const applyIds: string[] = [];

  page.on("websocket", (ws) => {
    if (ws.url().includes("/api/v1/ws")) wsAttempts += 1;
  });
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({ json: makeSession() }),
  );
  await page.route("**/api/v1/setup/status", (route) =>
    route.fulfill({
      json: makeStatus(liveReady ? "ready" : "applying", liveReady, {
        draft: makeDraft({
          pending_apply_operation_id: OP_ID,
          pending_binding_id: BINDING_ID,
        }),
      }),
    }),
  );
  await page.route(`**/api/v1/setup/operations/${OP_ID}`, (route) =>
    route.fulfill({
      json: {
        operation_id: OP_ID,
        kind: "apply",
        status: opStatus,
        binding_id: BINDING_ID,
        result:
          opStatus === "binding"
            ? {
                code: "target_bind_failed",
                message: "Target business store bind failed",
              }
            : { phase: "ready", backend: "sqlite", provider_mode: "skip" },
      },
    }),
  );
  await page.route("**/api/v1/setup/apply", async (route) => {
    const body = route.request().postDataJSON() as { operation_id?: string };
    if (body?.operation_id) applyIds.push(body.operation_id);
    liveReady = true;
    opStatus = "completed";
    return route.fulfill({
      json: {
        phase: "ready",
        status: "completed",
        operation_id: body.operation_id,
        binding_id: BINDING_ID,
      },
    });
  });

  await page.goto("/");
  await expect(page).toHaveURL(/\/login$/);
  await expect(page.getByTestId("setup-apply-panel")).toBeVisible();
  await expect.poll(() => readPendingOp(page)).toBe(OP_ID);
  expect(wsAttempts).toBe(0);

  await page.getByTestId("setup-check-operation").click();
  await expect(page.locator(".setup-error")).toContainText(
    "Target business store bind failed",
  );
  expect(await readPendingOp(page)).toBe(OP_ID);

  opStatus = "completed";
  liveReady = false;
  await page.getByTestId("setup-check-operation").click();
  await expect(page.getByTestId("setup-apply-panel")).toBeVisible();
  await expect(page.locator(".setup-error")).toBeVisible();
  expect(await readPendingOp(page)).toBe(OP_ID);

  await page.getByTestId("setup-retry-apply").click();
  await expect.poll(() => applyIds).toEqual([OP_ID]);
  await expect.poll(() => readPendingOp(page)).toBeNull();
});
