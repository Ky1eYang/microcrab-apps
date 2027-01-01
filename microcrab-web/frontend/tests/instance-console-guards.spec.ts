import { expect, test, type Page, type Route } from "@playwright/test";

const ORIGIN = "http://127.0.0.1:18080";
const SCOPE_KEY = `${ORIGIN}/\0admin-owner`;

const sessionPayload = (owner: string, role: "admin" | "personal") => ({
  authenticated: true,
  effective_role: { role },
  principal: {
    owner,
    subject: `${owner}-sub`,
    display_name: owner,
    expires_at: Math.floor(Date.now() / 1000) + 3600,
  },
});

async function vaultSeed(page: Page, write = false) {
  return page.evaluate(
    ({ scopeKey, write }) =>
      new Promise<boolean>((resolve, reject) => {
        const open = indexedDB.open("microcrab.vault-local.v1", 1);
        open.onupgradeneeded = () =>
          open.result.createObjectStore("seeds", { keyPath: "scopeKey" });
        open.onerror = () => reject(open.error);
        open.onsuccess = () => {
          const db = open.result;
          const tx = db.transaction("seeds", write ? "readwrite" : "readonly");
          const seeds = tx.objectStore("seeds");
          if (write)
            seeds.put({
              scopeKey,
              seedBytes: new Uint8Array(32).fill(7),
              createdAt: Date.now(),
            });
          const count = seeds.count(scopeKey);
          tx.oncomplete = () => resolve(count.result === 1);
          tx.onabort = () => reject(tx.error);
          db.close();
        };
      }),
    { scopeKey: SCOPE_KEY, write },
  );
}

const flushFrames = (page: Page) =>
  page.evaluate(
    () =>
      new Promise<void>((r) =>
        requestAnimationFrame(() => requestAnimationFrame(() => r())),
      ),
  );

async function mockReadyAdmin(page: Page) {
  const auth = { valid: true, checks: 0 };
  await page.routeWebSocket("**/api/v1/ws**", () => {});
  await page.route("**/api/auth/session", (route) => {
    auth.checks++;
    if (!auth.valid)
      return route.fulfill({ status: 401, json: { authenticated: false } });
    return route.fulfill({ json: sessionPayload("admin-owner", "admin") });
  });
  await page.route("**/api/v1/setup/status", (route) =>
    route.fulfill({
      json: {
        phase: "ready",
        authority_kind: "local",
        initialized: true,
        ready: true,
        server_origin: ORIGIN,
      },
    }),
  );
  return auth;
}

const OVERVIEW_OK = {
  versions: { server_version: "0.9.19", instance_schema_version: 8 },
  business_availability: "ready",
  restart_required: false,
  storage: { backend: "sqlite", bound: true },
  resources: {
    providers_total: 1,
    providers_active: 1,
    has_default_provider: true,
    agents_total: 1,
    agents_active: 1,
    has_default_agent: true,
    web_entry_ready: true,
    sandbox_ready: true,
    plugins_ready: true,
  },
  sessions: { available: true, total: 1, active: 1, archived: 0 },
  usage: { available: true, range: "7d", kpi: null },
};

const PROVIDER_ROW = {
  provider_id: "acme-anthropic",
  revision: 4,
  status: "active",
  is_default: true,
  protocol: "anthropic",
  auth: "native",
  endpoint: "https://api.acme.example/v1/messages",
  model: "claude-3-7-sonnet",
  timeout_ms: 42000,
  max_request_bytes: 1048576,
  google_function_response_media: false,
  has_api_key: true,
  header_names: ["X-Org"],
  updated_at_ms: 1000,
};

const STATUS_OK = {
  liveness: "ok",
  setup_phase: "ready",
  authority_kind: "local",
  ready: true,
  degraded: false,
  business_state: { state: "ready" },
  data_dir: "/tmp/mc",
  server_origin: ORIGIN,
  binding: null,
  restart_required: false,
};

const SETTINGS_OK = {
  revision: 1,
  authority_kind: "local",
  public_origin: ORIGIN,
  server_origin: ORIGIN,
  cookie_secure: false,
  oidc: null,
  binding: null,
  restart_required: false,
};

function makeGate() {
  let resolve!: () => void;
  const promise = new Promise<void>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

function makeHold() {
  return { arrived: makeGate(), release: makeGate(), settled: makeGate() };
}

type ReadOutcome = 200 | 401 | 403 | "abort";

async function respondOutcome(
  route: Route,
  out: ReadOutcome,
  json: object,
  hold?: ReturnType<typeof makeHold> | null,
  message = "Expired",
) {
  if (hold) {
    hold.arrived.resolve();
    await hold.release.promise;
  }
  try {
    if (out === "abort") return await route.abort("failed");
    if (out === 200) return await route.fulfill({ json });
    const code = out === 401 ? "unauthenticated" : "forbidden";
    await route.fulfill({ status: out, json: { error: { code, message } } });
  } finally {
    hold?.settled.resolve();
  }
}

test("F3: 403 clears limits and provider edit state, blocks old GET restoration after denied save, and preserves vault seeds", async ({
  page,
}) => {
  let limitsCalls = 0;
  let providerGetCalls = 0;
  let providerPostCalls = 0;
  let denyRefresh = false;
  let getHold: ReturnType<typeof makeHold> | null = null;

  const auth = await mockReadyAdmin(page);
  await page.route("**/api/v1/instance/limits", (route) => {
    limitsCalls += 1;
    if (limitsCalls === 1)
      return route.fulfill({
        json: {
          revision: 1,
          updated_at_ms: 1000,
          applies_to: "new_sessions_and_turns",
          limits: { max_rounds: 64 },
          defaults: { max_rounds: 64 },
          hard_limits: { max_rounds: 128 },
        },
      });
    return route.fulfill({
      status: 403,
      json: { error: { code: "forbidden", message: "Role demoted" } },
    });
  });
  await page.route("**/api/v1/instance/providers", async (route) => {
    if (route.request().method() === "GET") {
      providerGetCalls += 1;
      const hold = getHold;
      getHold = null;
      return respondOutcome(
        route,
        denyRefresh ? 403 : 200,
        { has_default: true, restart_required: false, items: [PROVIDER_ROW] },
        hold,
        "Refresh forbidden",
      );
    }
    providerPostCalls += 1;
    return route.fulfill({
      status: 403,
      json: { error: { code: "forbidden", message: "Save forbidden" } },
    });
  });

  await page.goto("/#/dashboard/instance/limits");
  expect(await vaultSeed(page, true)).toBe(true);
  const limitsView = page.getByTestId("instance-limits-view");
  await expect(limitsView).toContainText("max_rounds");
  const checksBefore = auth.checks;
  await page.getByTestId("dashboard-refresh").click();
  await expect(limitsView.getByRole("alert")).toContainText("Role demoted");
  await expect(limitsView.locator("form")).toHaveCount(0);
  expect(auth.checks).toBe(checksBefore);
  expect(await vaultSeed(page)).toBe(true);

  const pView = page.getByTestId("instance-providers-view");
  const assertProviderCleared = async () => {
    const form = pView.locator("form");
    const text = form.locator('input[type="text"]');
    const modes = form.locator('input[name="provider_api_key_mode"]');
    await expect(text.first()).toBeEnabled();
    await expect(text.first()).toHaveValue("");
    await expect(form.locator("select").nth(0)).toHaveValue(
      "openai-compatible",
    );
    await expect(form.locator("select").nth(1)).toHaveValue("bearer");
    await expect(form.locator('input[type="url"]')).toHaveValue("");
    await expect(text.nth(1)).toHaveValue("");
    await expect(form.locator('input[inputmode="numeric"]')).toHaveValue(
      "60000",
    );
    await expect(form.locator('input[type="checkbox"]')).not.toBeChecked();
    await expect(modes).toHaveCount(2);
    await expect(modes.nth(1)).toBeChecked();
    await expect(form.locator('input[type="password"]')).toHaveCount(0);
    await expect(pView).not.toContainText("acme-anthropic");
    await expect(pView).not.toContainText("X-Org");
    await expect(pView.locator('[role="status"]')).toHaveCount(0);
    expect(page.url()).not.toContain("/login");
    expect(
      await page.evaluate(() =>
        document.body.innerHTML.includes("typed-secret-"),
      ),
    ).toBe(false);
  };

  const editProvider = async (secret: string) => {
    await expect(pView).toContainText(PROVIDER_ROW.provider_id);
    await pView
      .locator(".setup-field")
      .filter({ hasText: PROVIDER_ROW.provider_id })
      .getByRole("button")
      .first()
      .click();
    await pView.locator('input[name="provider_api_key_mode"]').nth(1).check();
    await pView.locator('form input[type="password"]').fill(secret);
  };
  await page.goto("/#/dashboard/instance/providers");
  await editProvider("typed-secret-refresh");
  denyRefresh = true;
  await page.getByTestId("dashboard-refresh").click();
  await expect(pView.getByRole("alert")).toContainText("Refresh forbidden");
  await assertProviderCleared();
  expect(auth.checks).toBe(checksBefore);

  denyRefresh = false;
  await page.getByTestId("dashboard-refresh").click();
  await editProvider("typed-secret-save");

  const activeHold = makeHold();
  getHold = activeHold;
  await page.getByTestId("dashboard-refresh").click();
  await activeHold.arrived.promise;

  const postsBefore = providerPostCalls;
  await pView.locator('button[type="submit"]').click();
  await expect(pView.getByRole("alert")).toContainText("Save forbidden");
  await assertProviderCleared();

  activeHold.release.resolve();
  await activeHold.settled.promise;
  await flushFrames(page);
  await assertProviderCleared();
  await expect(pView.getByRole("alert")).toContainText("Save forbidden");
  expect(providerPostCalls - postsBefore).toBe(1);
  expect(auth.checks).toBe(checksBefore);
  expect(await vaultSeed(page)).toBe(true);

  const getsBefore = providerGetCalls;
  await page.getByTestId("dashboard-refresh").click();
  await expect.poll(() => providerGetCalls).toBeGreaterThan(getsBefore);
  await expect(pView).toContainText("acme-anthropic");
});

test("F4: InstanceSettingsView clears immediately on 403/401 before held peer settles, handles paired matrix, and preserves expiry redirect", async ({
  page,
}) => {
  const auth = await mockReadyAdmin(page);
  const view = page.getByTestId("instance-settings-view");
  const alert = view.getByRole("alert");
  const forms = view.locator("form");
  const refresh = () => page.getByTestId("dashboard-refresh").click();
  const url = "/#/dashboard/instance/settings";
  const results: Record<"status" | "settings", ReadOutcome> = {
    status: 200,
    settings: 200,
  };
  const holds: Partial<
    Record<keyof typeof results, ReturnType<typeof makeHold>>
  > = {};
  for (const endpoint of ["status", "settings"] as const) {
    const body = endpoint === "status" ? STATUS_OK : SETTINGS_OK;
    await page.route("**/api/v1/instance/" + endpoint, (route) => {
      const hold = holds[endpoint];
      delete holds[endpoint];
      const out = results[endpoint];
      return respondOutcome(
        route,
        out,
        body,
        hold,
        out === 403 ? endpoint + " denied" : "Expired",
      );
    });
  }
  const populate = async () => {
    results.status = results.settings = 200;
    await refresh();
    await expect(forms.first()).toBeVisible();
    await expect(alert).toHaveCount(0);
  };
  await page.goto(url);
  await expect(forms.first()).toBeVisible();

  // Both reads must have started. Release the first and check the UI before its peer.
  const ordered = async (
    first: "status" | "settings",
    early: ReadOutcome,
    late: ReadOutcome,
  ) => {
    const peer = first === "status" ? "settings" : "status";
    const label = first + " " + early + " before " + peer + " " + late;
    if (early !== "abort") await populate();
    const before = auth.checks;
    results[first] = early;
    results[peer] = late;
    const a = (holds[first] = makeHold());
    const b = (holds[peer] = makeHold());
    await refresh();
    await Promise.all([a.arrived.promise, b.arrived.promise]);
    const failure =
      early === "abort"
        ? page.waitForEvent("requestfailed", (req) =>
            req.url().endsWith("/instance/" + first),
          )
        : undefined;
    a.release.resolve();
    await a.settled.promise;
    const message = early === 403 ? first + " denied" : "Expired";
    if (failure) await failure;
    else {
      await expect(forms, label).toHaveCount(0);
      await expect(alert, label).toContainText(message);
    }
    if (early === 401)
      await expect.poll(() => auth.checks - before, { message: label }).toBe(1);
    else expect(auth.checks - before, label).toBe(0);
    b.release.resolve();
    await b.settled.promise;
    await flushFrames(page);
    await expect(forms, label).toHaveCount(0);
    await expect(alert, label).toContainText(message);
    await expect
      .poll(() => auth.checks - before, { message: label })
      .toBe(early === 401 || late === 401 ? 1 : 0);
  };
  for (const first of ["status", "settings"] as const) {
    await ordered(first, 403, 200);
    await ordered(first, 403, 401);
    await ordered(first, 401, "abort");
    await ordered(first, "abort", 401);
  }
  await ordered("status", 403, "abort");
  await ordered("status", 401, 200);

  // Simultaneous failures retain a single recheck and distinguish transport errors.
  for (const [status, settings] of [
    [401, 401],
    [200, "abort"],
    ["abort", "abort"],
  ] as const) {
    const label = "status " + status + " and settings " + settings;
    const before = auth.checks;
    results.status = status;
    results.settings = settings;
    const a = (holds.status = makeHold());
    const b = (holds.settings = makeHold());
    await refresh();
    await Promise.all([a.arrived.promise, b.arrived.promise]);
    a.release.resolve();
    b.release.resolve();
    await Promise.all([a.settled.promise, b.settled.promise]);
    await flushFrames(page);
    await expect(alert, label).toBeVisible();
    if (status === 401) await expect(alert, label).toContainText("Expired");
    await expect(forms, label).toHaveCount(0);
    await expect
      .poll(() => auth.checks - before, { message: label })
      .toBe(status === 401 ? 1 : 0);
  }

  // Discard an old denial after a newer successful read or after leaving the view.
  for (const leave of [false, true]) {
    results.status = leave ? "abort" : 200;
    results.settings = 401;
    const old = (holds.settings = makeHold());
    const before = auth.checks;
    await refresh();
    await old.arrived.promise;
    if (leave) {
      await page.goto("/#/dashboard");
      await expect(view).toHaveCount(0);
    } else await populate();
    old.release.resolve();
    await old.settled.promise;
    await flushFrames(page);
    expect(auth.checks).toBe(before);
    expect(page.url()).not.toContain("/login");
    if (!leave) {
      await expect(forms.locator('input[type="url"]').first()).toHaveValue(
        ORIGIN,
      );
      await expect(alert).toHaveCount(0);
    }
  }
  auth.valid = false;
  results.status = 401;
  results.settings = "abort";
  await page.goto(url);
  await expect(page).toHaveURL(/\/login/);
});

test("F5: overview handles transient/stale/unmount 401s, keeps drawer re-renders free of extra reads, and redirects on confirmed expiry", async ({
  page,
}) => {
  let overviewCalls = 0;
  const unmountHold = makeHold();

  const auth = await mockReadyAdmin(page);
  await page.route("**/api/v1/instance/overview**", async (route) => {
    overviewCalls += 1;
    if (overviewCalls === 1) return route.fulfill({ json: OVERVIEW_OK });
    if (overviewCalls > 3) auth.valid = false;
    return respondOutcome(
      route,
      401,
      OVERVIEW_OK,
      overviewCalls === 3 ? unmountHold : null,
    );
  });

  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/#/dashboard/instance/overview");
  expect(await vaultSeed(page, true)).toBe(true);
  await expect(page.getByTestId("instance-overview-view")).toContainText(
    "server v" + OVERVIEW_OK.versions.server_version,
  );
  expect(overviewCalls).toBe(1);

  const drawerBtn = page
    .getByTestId("dashboard")
    .getByTestId("header-open-rail");
  await drawerBtn.click();
  await expect(page.getByTestId("dashboard-instance-group")).toBeVisible();
  await page.getByRole("navigation").getByRole("button").first().click();
  await expect(drawerBtn).toHaveAttribute("aria-expanded", "false");
  await flushFrames(page);
  expect(overviewCalls).toBe(1);

  const checksBeforeTransient = auth.checks;
  await page.getByTestId("dashboard-refresh").click();
  await expect.poll(() => auth.checks - checksBeforeTransient).toBe(1);
  expect(page.url()).toContain("#/dashboard/instance/overview");
  expect(page.url()).not.toContain("/login");

  await page.getByTestId("dashboard-refresh").click();
  await unmountHold.arrived.promise;
  const checksBeforeUnmount = auth.checks;
  await page.goto("/#/dashboard");
  await expect(page.getByTestId("instance-overview-view")).toHaveCount(0);
  unmountHold.release.resolve();
  await unmountHold.settled.promise;
  await flushFrames(page);
  expect(auth.checks).toBe(checksBeforeUnmount);
  expect(page.url()).not.toContain("/login");

  await page.goto("/#/dashboard/instance/overview");
  await expect(page).toHaveURL(/\/login/);
  expect(await vaultSeed(page)).toBe(true);
});
