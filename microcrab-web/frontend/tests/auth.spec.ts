import { test, expect } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { connectHostUI } from "./host-fixture";
test("startup unauthenticated probe navigates once without a second auth request", async ({
  page,
}) => {
  const paths: string[] = [];
  let navigations = 0;
  await page.route("**/api/auth/session", (route) => {
    paths.push(new URL(route.request().url()).pathname);
    return route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated" } },
    });
  });
  await page.route("**/api/auth/login", (route) => {
    navigations++;
    return route.fulfill({
      contentType: "text/html",
      body: "<h1>Fixture identity provider</h1>",
    });
  });
  await page.goto("/");
  await expect(
    page.getByRole("heading", { name: "Fixture identity provider" }),
  ).toBeVisible();
  expect(navigations).toBe(1);
  expect(paths).toEqual(["/api/auth/session", "/api/auth/session"]);
  await page.goto("/");
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page).toHaveURL(/\/login$/);
  expect(paths).toEqual(Array(4).fill("/api/auth/session"));
  expect(navigations).toBe(1);
});
test("credentials are absent from query and localStorage; logout uses the auth POST exception", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  await page.goto("/");
  await expect
    .poll(() =>
      backend.requests.some(
        (request) =>
          request.method === "GET" && request.path === "/api/v1/capabilities",
      ),
    )
    .toBe(true);
  await page.getByRole("button", { name: "Test User", exact: true }).click();
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await expect(page.getByText(/HttpOnly Cookie/)).toBeVisible();
  const keys = await page.evaluate(() => Object.keys(localStorage));
  expect(keys.some((key) => /apiKey|token/i.test(key))).toBe(false);
  await page.getByRole("button", { name: "退出登录", exact: true }).click();
  await expect.poll(() => backend.http.includes("/api/auth/logout")).toBe(true);
  expect(backend.nativeUrls.length).toBeGreaterThan(0);
  expect(backend.nativeUrls.every((url) => !new URL(url).search)).toBe(true);
});

test("logout from a conversation POSTs auth logout and returns to the sign-in home", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const methods: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname === "/api/auth/logout")
      methods.push(request.method());
  });
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await page.locator(".user-card-btn").first().click();
  await page.getByRole("button", { name: "退出登录", exact: true }).click();
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page.locator(".user-card-name")).toHaveCount(0);
  await expect(page.getByText("历史回答", { exact: true })).toHaveCount(0);
  await expect.poll(() => backend.http.includes("/api/auth/logout")).toBe(true);
  expect(methods).toEqual(["POST"]);
  await expect(page).toHaveURL(/\/login\?signed_out=1$/);
});

test("logout follows the AuthPortal end-session redirect from the server", async ({
  page,
  baseURL,
}) => {
  const target = new URL("/login?signed_out=1", baseURL).toString();
  await nativeBackend(page, { logoutRedirect: target });
  await page.goto("/");
  await page.getByRole("button", { name: "Test User", exact: true }).click();
  await page.getByRole("button", { name: "退出登录", exact: true }).click();
  await expect(page).toHaveURL(target);
});

async function mockFixtureIdp(page: import("@playwright/test").Page, expireSession = false) {
  if (expireSession)
    await page.route("**/api/auth/session", (route) =>
      route.fulfill({
        status: 401,
        json: { error: { code: "unauthenticated", message: "Sign in" } },
      }),
    );
  await page.route("**/api/auth/login", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<h1>Fixture identity provider</h1>",
    }),
  );
}

test("session deadline alone shows sign-in feedback without replaying mutations", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  const start = new Date("2030-01-01T00:00:00Z");
  await page.clock.install({ time: start });
  let expired = false;
  let checks = 0;
  await page.route("**/api/auth/session", (route) => {
    checks++;
    return route.fulfill(
      expired
        ? {
            status: 401,
            json: { error: { code: "unauthenticated", message: "Sign in" } },
          }
        : {
            json: {
              authenticated: true,
              principal: {
                owner: "u1",
                subject: "sub1",
                display_name: "Test User",
                expires_at: start.getTime() / 1000 + 60,
              },
            },
          },
    );
  });
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await connectHostUI(page);
  const composer = page.locator('[data-testid="composer"] textarea');
  await composer.fill("deadline draft");
  const mutations = () =>
    backend.requests.filter((request) => request.method !== "GET");
  const before = mutations().length;
  const sent = backend.commands.length;
  const checked = checks;
  expired = true;
  await mockFixtureIdp(page);
  await page.clock.fastForward(61000);
  await expect(
    page.getByRole("heading", { name: "Fixture identity provider" }),
  ).toBeVisible();
  const saved = await page.evaluate(() =>
    JSON.parse(sessionStorage.getItem("microcrab.auth-return.v1")!),
  );
  expect(saved).toMatchObject({
    owner: "u1",
    route: "/#session/s1",
    composer: "deadline draft",
  });
  expect(checks).toBeGreaterThan(checked);
  expect(mutations()).toHaveLength(before);
  expect(backend.commands).toHaveLength(sent);
});

test("foreground expiry preserves the conversation and draft with immediate sign-in feedback", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await connectHostUI(page);
  const composer = page.locator('[data-testid="composer"] textarea');
  await composer.fill("keep my unsent draft");
  await mockFixtureIdp(page, true);
  await page.evaluate(() => {
    window.dispatchEvent(new Event("focus"));
    window.dispatchEvent(new Event("focus"));
  });
  await expect(
    page.getByRole("heading", { name: "Fixture identity provider" }),
  ).toBeVisible();
  const saved = await page.evaluate(() =>
    JSON.parse(sessionStorage.getItem("microcrab.auth-return.v1")!),
  );
  expect(saved).toMatchObject({
    owner: "u1",
    route: "/#session/s1",
    composer: "keep my unsent draft",
  });
  await page.unroute("**/api/auth/session");
  await page.goto("/");
  await expect(page).toHaveURL(/#session\/s1$/);
  await expect(page.locator('[data-testid="composer"] textarea')).toHaveValue(
    "keep my unsent draft",
  );
  expect(
    await page.evaluate(() =>
      sessionStorage.getItem("microcrab.auth-return.v1"),
    ),
  ).toBeNull();
});

test("same-owner authentication return restores the Session manager and draft", async ({ page }) => {
  await nativeBackend(page);
  await page.goto("/#/session/s1");
  await connectHostUI(page);
  const composer = page.getByTestId("composer").locator("textarea");
  await composer.fill("manager return draft");
  const management = page.getByRole("tab", { name: "插件管理", exact: true });
  await management.click();
  await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
  await mockFixtureIdp(page, true);
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByRole("heading", { name: "Fixture identity provider" })).toBeVisible();
  await page.unroute("**/api/auth/session");
  await page.goto("/");
  await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
  await expect(management).toHaveAttribute("aria-selected", "true");
  await expect(page.getByTestId("client-plugins-manager")).toBeVisible();
  await expect(composer).toHaveValue("manager return draft");
  await expect(composer).toBeHidden();
  await page.getByRole("tab", { name: "对话", exact: true }).click();
  await expect(composer).toBeVisible();
});

test("HTTP 401 publishes authentication failure even when the body is unreadable", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  const value = await page.evaluate(async () => {
    const path = "/src/client/api.ts";
    const { ApiClient } = await import(path);
    const client = new ApiClient(location.origin);
    let required = 0;
    client.connect({ authRequired: () => required++ });
    const original = window.fetch;
    window.fetch = async () => new Response("not-json", { status: 401 });
    try {
      await client.request("server.capabilities");
      return { required, code: "unexpected_success" };
    } catch (error: any) {
      return { required, code: error.code, unknown: error.outcomeUnknown };
    } finally {
      window.fetch = original;
      client.stop();
    }
  });
  expect(value).toEqual({
    required: 1,
    code: "unauthenticated",
    unknown: false,
  });
});

test("HTTP 401 keeps an admitted mutation receipt while auth suspension stops the client", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  let sent = 0;
  await page.route("**/api/v1/sessions", (route) => {
    sent++;
    return route.fulfill({
      status: 401,
      json: {
        error: {
          code: "outcome_unknown",
          message: "Authentication revoked after admission",
          details: { operation_id: "retained-operation" },
        },
      },
    });
  });
  const result = await page.evaluate(async () => {
    const path = "/src/client/api.ts";
    const { ApiClient } = await import(path);
    const client = new ApiClient(location.origin);
    let required = 0;
    client.connect({
      authRequired: () => {
        required++;
        client.stop();
      },
    });
    try {
      await client.request("session.create", {
        operation_id: "retained-operation",
      });
      return { code: "unexpected_success", required };
    } catch (error: any) {
      return {
        code: error.code,
        unknown: error.outcomeUnknown,
        details: error.details,
        required,
      };
    } finally {
      client.stop();
    }
  });
  expect(result).toEqual({
    code: "outcome_unknown",
    unknown: true,
    details: { operation_id: "retained-operation" },
    required: 1,
  });
  expect(sent).toBe(1);
});

test("login page explains an identity-provider error", async ({ page }) => {
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated", message: "Sign in" } },
    }),
  );
  await page.goto("/login?auth_error=access_denied");
  await expect(page.locator("body")).toContainText(/拒绝|取消/);
  const messages = await page.evaluate(async () => {
    const localePath = "/src/i18n/index.ts";
    const loginPath = "/src/login.tsx";
    const { setActiveLocale } = await import(localePath);
    const { authErrorMessage } = await import(loginPath);
    setActiveLocale("en");
    try {
      return {
        denied: authErrorMessage("?auth_error=access_denied"),
        unknown: authErrorMessage(
          "?auth_error=provider-secret&error_description=private-details",
        ),
        absent: authErrorMessage("?error_description=private-details"),
      };
    } finally {
      setActiveLocale("zh-CN");
    }
  });
  expect(messages).toEqual({
    denied: "Sign-in was cancelled or denied.",
    unknown: "Sign-in failed. Try again.",
    absent: "",
  });
});

test("auth navigation barrier waits for the complete received401 operation receipt", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async () => {
    const { ApiClient } = await import("/src/client/api.ts");
    const client = new ApiClient(location.origin);
    const original = window.fetch;
    const caller = new AbortController();
    let body!: ReadableStreamDefaultController<Uint8Array>;
    let notified!: () => void;
    const required = new Promise<void>((resolve) => {
      notified = resolve;
    });
    let navigationReady = false;
    let barrier: Promise<void> | undefined;
    client.connect({
      authRequired: () => {
        caller.abort(new DOMException("Owner revoked", "AbortError"));
        client.stop();
        barrier = client.finishAuthReceipts().then(() => {
          navigationReady = true;
        });
        notified();
      },
    });
    window.fetch = async (_input, init) =>
      new Response(
        new ReadableStream<Uint8Array>({
          start(controller) {
            body = controller;
            init?.signal?.addEventListener(
              "abort",
              () => controller.error(init.signal?.reason),
              { once: true },
            );
          },
        }),
        { status: 401 },
      );
    try {
      const receipt = client
        .request(
          "session.create",
          { operation_id: "delayed-receipt" },
          undefined,
          10000,
          undefined,
          caller.signal,
        )
        .catch((error: any) => ({
          code: error.code,
          unknown: error.outcomeUnknown,
          details: error.details,
        }));
      await required;
      await Promise.resolve();
      const beforeBody = navigationReady;
      body.enqueue(
        new TextEncoder().encode(
          JSON.stringify({
            error: {
              code: "outcome_unknown",
              message: "Authentication revoked after admission",
              details: { operation_id: "delayed-receipt" },
            },
          }),
        ),
      );
      body.close();
      const outcome = await receipt;
      await barrier;
      return { beforeBody, navigationReady, outcome };
    } finally {
      window.fetch = original;
      client.stop();
    }
  });
  expect(result).toEqual({
    beforeBody: false,
    navigationReady: true,
    outcome: {
      code: "outcome_unknown",
      unknown: true,
      details: { operation_id: "delayed-receipt" },
    },
  });
});

test("A1: return context validates routes, owner/apiBase one-use isolation, malformed records, and worst-case draft escaping", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  const result = await page.evaluate(async () => {
    const {
      hasAuthReturn,
      rememberAuthReturn,
      takeAuthReturn,
      validAuthReturnRoute,
    } = await import("/src/client/auth.ts");
    const valid = [
      "/",
      "/#dashboard",
      "/dashboard",
      "/admin",
      "/#/admin",
      "/#/dashboard/overview",
      "/#/dashboard/cache",
      "/#/dashboard/library",
      "/#/dashboard/keys",
      "/#/dashboard/logs",
      "/#/dashboard/plugins",
      "/#/dashboard/agents",
      "/#/dashboard/settings",
      "/#/dashboard/settings/providers",
      "/#/dashboard/settings/defaults",
      "/#/dashboard/settings/preferences",
      "/#/dashboard/settings/agents",
      "/#/dashboard/instance",
      "/#/dashboard/instance/overview",
      "/#/dashboard/instance/settings",
      "/#/dashboard/instance/providers",
      "/#/dashboard/instance/agents",
      "/#/dashboard/instance/limits",
      "/#/dashboard/instance/history",
      "/dashboard/instance/providers/",
      "/session/s1",
      "/#session/s1/sub/c1",
      "/plugins",
      "/#plugins/state",
      "/#session/s1/plugins/state",
    ];
    const invalid = [
      "https://evil.example/",
      "//evil.example/",
      "/login",
      "/api/auth/callback",
      "/?return_to=evil",
      "/#session/s1#other",
      "/\\\\evil",
      "/#session/s1\n",
      "/#/dashboard/unknown",
      "/#/dashboard/instance/unknown",
      "/#/dashboard/settings/unknown",
      "/#/dashboard/library/extra",
      "/#/dashboard/dashboard",
      "/#/dashboard/instance/providers//",
      "/#/dashboard/instance/providers?x=1",
    ];

    // One-use owner isolation (failed foreign read clears stored record).
    rememberAuthReturn("owner-a", "#session/s1", "unsent");
    const foreign = takeAuthReturn("owner-b");
    const consumed = takeAuthReturn("owner-a");

    // Peek + consume scoped by owner and apiBase.
    const api = "http://127.0.0.1:18080";
    rememberAuthReturn("u1", "/#/dashboard/instance/providers", "draft", api);
    const peekOwn = hasAuthReturn("u1", api);
    const peekWrongOwner = hasAuthReturn("u2", api);
    const peekWrongBase = hasAuthReturn("u1", "http://127.0.0.1:19999");
    const takeWrongBase = takeAuthReturn("u1", "http://127.0.0.1:19999");
    const wrongBaseCleared = sessionStorage.getItem("microcrab.auth-return.v1");
    rememberAuthReturn("u1", "/#/dashboard/instance/providers", "draft", api);
    const taken = takeAuthReturn("u1", api);
    const replay = takeAuthReturn("u1", api);

    // Malformed / expired / future-skewed / missing-apiBase records fail closed and clear storage.
    const badRecords = [
      JSON.stringify({ owner: "u1", route: "/#/dashboard/instance/providers", composer: "", expires: Date.now() - 1000, apiBase: api }),
      JSON.stringify({ owner: "u1", route: "/#/dashboard/instance/providers", composer: "", expires: Date.now() + 30 * 60 * 1000, apiBase: api }),
      JSON.stringify({ owner: "u1", route: "/#/dashboard/instance/providers", composer: "", expires: Date.now() + 60000 }),
      "null",
      "{bad-json",
    ];
    const badResults = badRecords.map((raw) => {
      sessionStorage.setItem("microcrab.auth-return.v1", raw);
      const peek = hasAuthReturn("u1", api);
      const take = takeAuthReturn("u1", api);
      const cleared = sessionStorage.getItem("microcrab.auth-return.v1");
      return { peek, take, cleared };
    });

    // Bounded drafts survive worst-case JSON escaping.
    const drafts = ['"\\'.repeat(131072), "\u0000".repeat(262144)];
    const escaping = drafts.map((draft) => {
      rememberAuthReturn("owner-a", "#/session/s1", draft + "overflow");
      const raw = sessionStorage.getItem("microcrab.auth-return.v1")!;
      const own = takeAuthReturn("owner-a");
      return {
        encodedGt300k: raw.length > 300000,
        exact: own?.composer === draft,
        route: own?.route,
        replay: takeAuthReturn("owner-a"),
      };
    });

    return {
      validAll: valid.every(validAuthReturnRoute),
      invalidRejected: invalid.filter((r) => validAuthReturnRoute(r)),
      foreign,
      consumed,
      peekOwn,
      peekWrongOwner,
      peekWrongBase,
      takeWrongBase,
      wrongBaseCleared,
      takenRoute: taken?.route ?? null,
      takenComposer: taken?.composer ?? null,
      replay,
      badResults,
      escaping,
    };
  });
  expect(result).toEqual({
    validAll: true,
    invalidRejected: [],
    foreign: null,
    consumed: null,
    peekOwn: true,
    peekWrongOwner: false,
    peekWrongBase: false,
    takeWrongBase: null,
    wrongBaseCleared: null,
    takenRoute: "/#/dashboard/instance/providers",
    takenComposer: "draft",
    replay: null,
    badResults: Array(5).fill({ peek: false, take: null, cleared: null }),
    escaping: [
      { encodedGt300k: true, exact: true, route: "/#/session/s1", replay: null },
      { encodedGt300k: true, exact: true, route: "/#/session/s1", replay: null },
    ],
  });
});

test("cancelled auth leave retains read-only dirty text after editor teardown; discard resumes login", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  await page.evaluate(async () => {
    const reactPath = "/node_modules/.vite/deps/react.js";
    const domPath = "/node_modules/.vite/deps/react-dom_client.js";
    const viewerPath = "/src/features/content-inspection/ContentViewer.tsx";
    const { default: React } = await import(reactPath);
    const { default: ReactDOM } = await import(domPath);
    const { ContentViewer } = await import(viewerPath);
    const element = document.createElement("div");
    element.dataset.testid = "revoked-editor";
    document.body.append(element);
    const fixture = { root: ReactDOM.createRoot(element), saves: 0 };
    (window as any).__revokedEditor = fixture;
    fixture.root.render(
      React.createElement(ContentViewer, {
        source: "original",
        title: "Document draft",
        onEdit: async () => {
          fixture.saves++;
        },
      }),
    );
    window.addEventListener("beforeunload", () => fixture.root.unmount(), {
      once: true,
    });
  });
  const editor = page.getByTestId("revoked-editor");
  await editor.getByTestId("content-viewer-edit").click();
  await editor
    .getByTestId("content-viewer-editor")
    .fill("unsaved text must remain recoverable");
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({ status: 401, json: {} }),
  );
  await page.route("**/api/auth/login", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<h1>Fixture identity provider</h1>",
    }),
  );
  const warning = page.waitForEvent("dialog");
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  const dialog = await warning;
  expect(dialog.type()).toBe("beforeunload");
  await dialog.dismiss();
  const recovery = page.getByTestId("recovered-document-drafts");
  await expect(recovery).toContainText("unsaved text must remain recoverable");
  await expect(editor.getByTestId("content-viewer-editor")).toHaveCount(0);
  await expect(recovery.getByTestId("content-viewer-edit")).toHaveCount(0);
  expect(await page.evaluate(() => (window as any).__revokedEditor.saves)).toBe(
    0,
  );
  const snapshot = await page.evaluate(async () => {
    const path = "/src/client/document-leave.ts";
    const { recoveredDraftsSnapshot } = await import(path);
    return recoveredDraftsSnapshot();
  });
  expect(snapshot).toEqual({
    owner: "u1",
    drafts: [
      { label: "Document draft", text: "unsaved text must remain recoverable" },
    ],
  });
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "关闭", exact: true })
    .click();
  await recovery.getByRole("button", { name: "放弃修改", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Fixture identity provider" }),
  ).toBeVisible();
});

test("foreground verified owner change discards old recovery without capturing drafts or invoking its leave", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/");
  await expect(
    page.getByRole("button", { name: "Test User", exact: true }),
  ).toBeVisible();
  const result = await page.evaluate(async () => {
    const storePath = "/src/state/store.ts";
    const leavePath = "/src/client/document-leave.ts";
    const authPath = "/src/client/auth.ts";
    const { AppStore } = await import(storePath);
    const {
      registerDocumentLeave,
      retainDocumentDrafts,
      recoveredDraftsSnapshot,
      discardRecoveredDrafts,
    } = await import(leavePath);
    const { rememberAuthReturn } = await import(authPath);
    const root = document.createElement("div");
    document.body.append(root);
    let captures = 0;
    let oldLeave = 0;
    const unregister = registerDocumentLeave(
      () => root,
      () => false,
      () => {
        captures++;
        return { label: "Old owner's document", text: "private unsaved text" };
      },
    );
    retainDocumentDrafts("u1", () => {
      oldLeave++;
    });
    rememberAuthReturn("u1", "/#session/s1", "private composer");
    captures = 0;
    const store: any = new AppStore();
    store.started = true;
    store.state = {
      ...store.state,
      authSession: {
        authenticated: true,
        principal: {
          owner: "u1",
          subject: "old",
          display_name: "Old owner",
          expires_at: 9999999999,
        },
      },
      composer: "private composer",
    };
    store.api.browserSession = async () => ({
      authenticated: true,
      principal: {
        owner: "u2",
        subject: "new",
        display_name: "New owner",
        expires_at: 9999999999,
      },
    });
    // Hold document navigation so it cannot hide an incorrect recovery snapshot.
    store.api.finishAuthReceipts = () => new Promise<void>(() => {});
    let stopped = 0;
    const stop = store.api.stop.bind(store.api);
    store.api.stop = () => {
      stopped++;
      stop();
    };
    try {
      store.foregroundAuth();
      await store.authCheck;
      const leave = new Event("beforeunload", { cancelable: true });
      window.dispatchEvent(leave);
      return {
        captures,
        oldLeave,
        recovery: recoveredDraftsSnapshot(),
        oldReturn: sessionStorage.getItem("microcrab.auth-return.v1"),
        protectedLeave: leave.defaultPrevented,
        authRequired: store.state.authRequired,
        authenticated: store.state.authSession.authenticated,
        stopped,
      };
    } finally {
      unregister();
      root.remove();
      discardRecoveredDrafts(false);
      store.stop();
    }
  });
  expect(result).toEqual({
    captures: 0,
    oldLeave: 0,
    recovery: null,
    oldReturn: null,
    protectedLeave: false,
    authRequired: true,
    authenticated: false,
    stopped: 1,
  });
});

test("HTTP diagnostics are bounded sanitized snapshots with status and no raw body or live error references", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  const result = await page.evaluate(async () => {
    const { ApiClient } = await import("/src/client/api.ts");
    const {
      diagnosticText,
      diagnosticMessage,
      reportDiagnostic,
      silenceDiagnostic,
    } = await import("/src/client/diagnostics.ts");
    const client = new ApiClient(location.origin);
    const originalFetch = window.fetch,
      originalConsole = console.error;
    const logs: unknown[][] = [];
    console.error = (...args) => {
      logs.push(args);
    };
    window.fetch = async () =>
      new Response(
        JSON.stringify({
          error: {
            code: "provider",
            message: "DNS lookup failed api_key=secret-key",
            details: {
              provider_status: 502,
              raw_os_error: -3,
              reason: "Could not connect",
              body: "secret-body",
              diagnostic: {
                reason: "invalid field",
                json_line: 3,
                tool_args: "secret-args",
              },
            },
          },
        }),
        { status: 502 },
      );
    try {
      await client.request("model.list").catch(() => {});
      const error = Object.assign(
        new Error("TLS handshake failed token=secret-token"),
        { details: { line: 7, prompt: "secret-prompt" } },
      );
      reportDiagnostic("fixture", "local", error);
      error.message = "mutated after reporting";
      error.details.line = 99;
      reportDiagnostic("fixture", "duplicate", error);
      const cancelled = new Error("intentional shutdown");
      silenceDiagnostic(cancelled);
      reportDiagnostic("fixture", "cancelled", cancelled);
      const encoder = new TextEncoder();
      const inputs = ["ab中🙂tail", "中🙂abtail", "é🙂中tail", "🙂中éabcdef"];
      const bounded = inputs.flatMap((input) =>
        Array.from({ length: 9 }, (_, maximum) => {
          const output = diagnosticText(input, maximum);
          return {
            input,
            maximum,
            output,
            bytes: encoder.encode(output).length,
          };
        }),
      );
      const long = "中🙂 ".repeat(2000);
      return {
        logs,
        scanned: diagnosticText("x".repeat(20000), 32768),
        syntax: diagnosticMessage(
          new SyntaxError(
            'Unexpected token in "secret-json-body" at position 7',
          ),
        ),
        retainedError: logs.some((args) => args.includes(error)),
        bounded,
        tiny: [
          diagnosticText("ab中tail", 0),
          diagnosticText("ab中tail", 1),
          diagnosticText("ab中tail", 2),
          diagnosticText("é🙂tail", 1),
          diagnosticText("é🙂tail", 2),
        ],
        invalidCaps: [NaN, Infinity, -Infinity, -1, -0.5].map((maximum) =>
          diagnosticText(long, maximum),
        ),
        fractional: diagnosticText("ab中tail", 2.9),
        ordinary: [
          encoder.encode(diagnosticText(long)).length,
          encoder.encode(diagnosticText(long, 4096)).length,
        ],
      };
    } finally {
      console.error = originalConsole;
      window.fetch = originalFetch;
      client.stop();
    }
  });
  expect(result.logs).toHaveLength(2);
  expect(result.logs[0][1]).toMatchObject({
    source: "http",
    method: "GET",
    status: 502,
    code: "provider",
    details: { raw_os_error: -3, provider_status: 502 },
  });
  expect(result.logs[1][1]).toMatchObject({
    message: "TLS handshake failed token=[redacted]",
    details: { line: 7 },
  });
  expect(result.retainedError).toBe(false);
  expect(result.scanned.endsWith("…")).toBe(true);
  expect(new TextEncoder().encode(result.scanned).length).toBeLessThanOrEqual(
    16387,
  );
  expect(result.syntax).toContain("position 7");
  expect(result.syntax).not.toContain("secret-json-body");
  for (const row of result.bounded) {
    expect(row.bytes).toBeLessThanOrEqual(row.maximum);
    expect(row.output).not.toContain("\uFFFD");
    expect(row.input.startsWith(row.output.replace(/…$/u, ""))).toBe(true);
  }
  expect(result.tiny).toEqual(["", "a", "ab", "", "é"]);
  expect(result.invalidCaps).toEqual(["", "", "", "", ""]);
  expect(result.fractional).toBe("ab");
  expect(result.ordinary[0]).toBeLessThanOrEqual(2048);
  expect(result.ordinary[1]).toBeLessThanOrEqual(4096);
  for (const secret of [
    "secret-key",
    "secret-body",
    "secret-args",
    "secret-token",
    "secret-prompt",
    "mutated after reporting",
  ])
    expect(JSON.stringify(result.logs)).not.toContain(secret);
});

test("normalizeBaseUrl and backend storage validate origins and reject credentials, paths, and queries", async ({
  page,
}) => {
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated" } },
    }),
  );
  await page.goto("/login?signed_out=1");
  const result = await page.evaluate(async () => {
    const mod = await import("/src/client/api/routes.ts");
    const valid = [
      mod.normalizeBaseUrl("http://127.0.0.1:4108"),
      mod.normalizeBaseUrl("127.0.0.1:4108/"),
      mod.normalizeBaseUrl("https://api.example.com"),
    ];
    const invalidInputs = [
      "",
      "   ",
      "ftp://127.0.0.1:4096",
      "https://user:pass@example.com",
      "https://example.com/?a=1",
      "https://example.com/#frag",
      "https://example.com/subpath",
    ];
    const rejected = invalidInputs.map((input) => {
      try {
        mod.normalizeBaseUrl(input);
        return false;
      } catch {
        return true;
      }
    });
    const initial = mod.resolveApiBase();
    const saved = mod.saveConfiguredApiBase("http://127.0.0.1:4108");
    const resolvedCross = mod.resolveApiBase();
    const storedKey = localStorage.getItem(mod.BACKEND_ORIGIN_STORAGE_KEY);
    const reset = mod.saveConfiguredApiBase(null);
    const afterReset = mod.resolveApiBase();
    const removedKey = localStorage.getItem(mod.BACKEND_ORIGIN_STORAGE_KEY);
    return {
      valid,
      rejected,
      initial,
      saved,
      resolvedCross,
      storedKey,
      reset,
      afterReset,
      removedKey,
    };
  });
  expect(result.valid).toEqual([
    "http://127.0.0.1:4108/",
    "http://127.0.0.1:4108/",
    "https://api.example.com/",
  ]);
  expect(result.rejected).toEqual(Array(7).fill(true));
  expect(result.saved).toBe("http://127.0.0.1:4108/");
  expect(result.resolvedCross).toBe("http://127.0.0.1:4108/");
  expect(result.storedKey).toBe("http://127.0.0.1:4108/");
  expect(result.reset).toBe(result.initial);
  expect(result.afterReset).toBe(result.initial);
  expect(result.removedKey).toBeNull();
});

test("standalone /login opens backend controls when default origin has no server and passes return_origin cross-origin", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const remoteOrigin = "http://127.0.0.1:4108";
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers":
      "content-type, accept, x-client-tab-id, x-client-trigger, x-request-id, x-microcrab-executor-lease",
  };
  let loginNavigatedUrl = "";
  await page.route(`${webOrigin}/api/auth/session`, (route) =>
    route.fulfill({ status: 404, json: { error: { code: "not_found" } } }),
  );
  await page.route(`${remoteOrigin}/api/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/health")
      return route.fulfill({
        status: 200,
        headers: corsHeaders,
        json: { status: "ok", protocol: 1 },
      });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        status: 401,
        headers: corsHeaders,
        json: { error: { code: "unauthenticated" } },
      });
    if (url.pathname === "/api/auth/login") {
      loginNavigatedUrl = req.url();
      return route.fulfill({
        contentType: "text/html",
        body: "<h1>Cross-origin IdP</h1>",
      });
    }
    return route.fulfill({ status: 404, headers: corsHeaders });
  });
  await page.route("http://127.0.0.1:4199/api/**", (route) => {
    const req = route.request();
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    return route.fulfill({
      status: 200,
      headers: corsHeaders,
      contentType: "text/html",
      body: "<!doctype html><html><body>SPA fallback</body></html>",
    });
  });

  await page.goto("/login");
  const urlInput = page.getByTestId("backend-url-input");
  await expect(urlInput).toBeVisible();
  await urlInput.fill("https://bad.example/subpath");
  await urlInput.blur();
  await expect(urlInput).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByTestId("backend-status-banner")).toBeVisible();

  await urlInput.fill("http://127.0.0.1:4199");
  await page.getByTestId("backend-test-btn").click();
  await expect(page.getByTestId("backend-status-banner")).toHaveAttribute(
    "data-tone",
    "error",
  );
  await expect(urlInput).toHaveAttribute("aria-invalid", "true");

  await urlInput.fill(remoteOrigin);
  await page.getByTestId("backend-test-btn").click();
  await expect(page.getByTestId("backend-status-banner")).toContainText(
    "127.0.0.1:4108",
  );
  await page.getByTestId("backend-save-btn").click();
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  expect(loginNavigatedUrl).toBe("");

  await page.getByTestId("auth-login-submit").click();
  await expect(
    page.getByRole("heading", { name: "Cross-origin IdP" }),
  ).toBeVisible();
  expect(loginNavigatedUrl).toBe(
    `${remoteOrigin}/api/auth/login?return_origin=${encodeURIComponent(webOrigin)}`,
  );
});

test("cross-origin /login bounce shows cookie guidance without a redirect loop", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const remoteOrigin = "http://127.0.0.1:4108";
  let loginNavigations = 0;
  await page.addInitScript(() => {
    localStorage.setItem(
      "microcrab.backend-origin.v1",
      "http://127.0.0.1:4108/",
    );
    sessionStorage.setItem(
      "microcrab.auth.auto-login.v1:http://127.0.0.1:4108",
      "oauth",
    );
  });
  await page.route(`${remoteOrigin}/api/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const corsHeaders = {
      "access-control-allow-origin": webOrigin,
      "access-control-allow-credentials": "true",
      "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
      "access-control-allow-headers": "content-type, accept, x-client-tab-id",
    };
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        status: 401,
        headers: corsHeaders,
        json: { error: { code: "unauthenticated" } },
      });
    if (url.pathname === "/api/auth/login") {
      loginNavigations++;
      return route.fulfill({ status: 500, body: "unexpected redirect" });
    }
    return route.fulfill({ status: 404, headers: corsHeaders });
  });
  await page.goto("/login");
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page.getByTestId("backend-url-input")).toBeVisible();
  await expect(page.locator(".auth-login-error")).toContainText("Cookie");
  expect(loginNavigations).toBe(0);
});

test("cross-origin RP-initiated logout landing on /login without signed_out does not show cookieBlocked or auto-login", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const remoteOrigin = "http://127.0.0.1:4108";
  let loginNavigations = 0;
  await page.addInitScript(() => {
    localStorage.setItem(
      "microcrab.backend-origin.v1",
      "http://127.0.0.1:4108/",
    );
    sessionStorage.setItem(
      "microcrab.auth.auto-login.v1:http://127.0.0.1:4108",
      "logout",
    );
  });
  await page.route(`${remoteOrigin}/api/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const corsHeaders = {
      "access-control-allow-origin": webOrigin,
      "access-control-allow-credentials": "true",
      "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
      "access-control-allow-headers": "content-type, accept, x-client-tab-id",
    };
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        status: 401,
        headers: corsHeaders,
        json: { error: { code: "unauthenticated" } },
      });
    if (url.pathname === "/api/auth/login") {
      loginNavigations++;
      return route.fulfill({ status: 500, body: "unexpected redirect" });
    }
    return route.fulfill({ status: 404, headers: corsHeaders });
  });
  await page.goto("/login");
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page.locator(".auth-login-error")).toHaveCount(0);
  expect(loginNavigations).toBe(0);
});

test("switching backend in Settings cancels in-flight requests, clears stale state, and resets cleanly", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const remoteOrigin = "http://127.0.0.1:4108";
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers":
      "content-type, accept, x-client-tab-id, x-client-trigger, x-request-id, x-microcrab-executor-lease",
  };
  await nativeBackend(page);

  const healthGate: { release: (() => void) | null } = { release: null };
  let staleAborted = false;
  await page.route(`${webOrigin}/api/v1/health`, (route) => {
    const req = route.request();
    const timer = setTimeout(() => {
      void route.fulfill({ json: { ok: true } }).catch(() => {});
    }, 30000);
    healthGate.release = () => {
      clearTimeout(timer);
      void route.fulfill({ json: { ok: true, stale: true } }).catch(() => {});
    };
    req.frame().page().once("requestfailed", (failed) => {
      if (failed === req) staleAborted = true;
    });
  });

  await page.route(`${remoteOrigin}/api/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        headers: corsHeaders,
        json: {
          authenticated: true,
          principal: {
            owner: "u2",
            subject: "sub2",
            display_name: "Remote User",
            expires_at: 9999999999,
          },
        },
      });
    if (url.pathname === "/api/health")
      return route.fulfill({
        headers: corsHeaders,
        json: { status: "ok", protocol: 1 },
      });
    if (url.pathname === "/api/v1/capabilities")
      return route.fulfill({
        headers: corsHeaders,
        json: {
          protocol: 1,
          limits: { command_bytes: 1048576 },
          features: {},
          methods: [
            "session.list",
            "project.list",
            "model.list",
            "agent.catalog",
            "sessions.watch",
            "conversation.binding",
          ],
        },
      });
    if (url.pathname === "/api/v1/projects")
      return route.fulfill({ headers: corsHeaders, json: { items: [] } });
    if (url.pathname === "/api/v1/models")
      return route.fulfill({ headers: corsHeaders, json: { items: [] } });
    if (url.pathname === "/api/v1/sessions")
      return route.fulfill({
        headers: corsHeaders,
        json: {
          unavailable: [],
          complete: true,
          items: [
            {
              id: "s-remote",
              title: "远端会话",
              project_id: null,
              status: "idle",
              agent: "coding",
              mode: "plan",
              model: "model-1",
              created_at_ms: 10,
              updated_at_ms: 20,
              revision: 1,
              archived: false,
            },
          ],
        },
      });
    if (url.pathname === "/api/v1/teamworks")
      return route.fulfill({ headers: corsHeaders, json: { items: [] } });
    if (url.pathname === "/api/v1/users/u2/preferences")
      return route.fulfill({ headers: corsHeaders, json: {} });
    return route.fulfill({
      status: 200,
      headers: corsHeaders,
      json: { items: [] },
    });
  });

  await page.goto("/#session/s1");
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "Test User", exact: true }).click();
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await page.getByRole("button", { name: "检查服务", exact: true }).click();
  await expect
    .poll(() => healthGate.release !== null)
    .toBe(true);

  await page.getByTestId("backend-url-input").fill(remoteOrigin);
  await page.getByTestId("backend-save-btn").click();

  await expect(page.getByText("历史回答", { exact: true })).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Remote User", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByTestId("session-item").getByText("远端会话", { exact: true }),
  ).toBeVisible();

  healthGate.release?.();
  expect(staleAborted).toBe(true);
  await expect(page.getByText("服务可用", { exact: true })).toHaveCount(0);

  await page.getByRole("button", { name: "Remote User", exact: true }).click();
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await expect(page.getByText("http://127.0.0.1:4108/", { exact: true })).toBeVisible();
  expect(
    await page.evaluate(() =>
      localStorage.getItem("microcrab.backend-origin.v1"),
    ),
  ).toBe("http://127.0.0.1:4108/");

  await page.getByTestId("backend-reset-btn").click();
  await expect(
    page.getByRole("button", { name: "Test User", exact: true }),
  ).toBeVisible();
  expect(
    await page.evaluate(() => localStorage.getItem("microcrab.backend-origin.v1")),
  ).toBeNull();
});

test("late browserSession responses from a superseded backend do not overwrite the new backend state", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers": "content-type, accept, x-client-tab-id",
  };
  await page.route(`${webOrigin}/api/auth/session`, (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated" } },
    }),
  );
  await page.route("http://127.0.0.1:4108/api/**", (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        headers: corsHeaders,
        json: {
          authenticated: true,
          principal: {
            owner: "u-new",
            subject: "new",
            display_name: "New Backend User",
            expires_at: 9999999999,
          },
        },
      });
    return route.fulfill({ status: 404, headers: corsHeaders });
  });
  await page.routeWebSocket(/^wss?:\/\/127\.0\.0\.1:4108\/api\/v1\/ws/, (ws) => {
    ws.onMessage(() => {});
  });
  await page.goto("/login?signed_out=1");
  const result = await page.evaluate(async () => {
    const { AppStore } = await import("/src/state/store.ts");
    const store: any = new AppStore();
    store.started = true;
    let resolveOldSession!: (value: any) => void;
    const oldSessionPromise = new Promise((resolve) => {
      resolveOldSession = resolve;
    });
    const oldApi = store.api;
    oldApi.browserSession = () => oldSessionPromise;
    oldApi.connect = () => {};
    void store.connect();
    await new Promise((r) => setTimeout(r, 0));

    store.update({ authRequired: false });
    await store.dispatch({
      type: "SetApiBase",
      value: "http://127.0.0.1:4108/",
    });

    resolveOldSession({
      authenticated: true,
      principal: {
        owner: "u-old",
        subject: "old",
        display_name: "Stale Old User",
        expires_at: 9999999999,
      },
    });
    await new Promise((r) => setTimeout(r, 10));
    localStorage.removeItem("microcrab.backend-origin.v1");
    store.api.stop();
    return {
      apiBase: store.state.apiBase,
      owner: store.state.authSession?.principal?.owner,
      displayName: store.state.authSession?.principal?.display_name,
    };
  });
  expect(result).toEqual({
    apiBase: "http://127.0.0.1:4108/",
    owner: "u-new",
    displayName: "New Backend User",
  });
});

test("A2: switchApiBase clears transient composer and session locks across backend switch", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers": "content-type, accept, x-client-tab-id",
  };
  await page.route(`${webOrigin}/api/auth/session`, (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated" } },
    }),
  );
  await page.route("http://127.0.0.1:4108/api/**", (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        status: 401,
        headers: corsHeaders,
        json: { error: { code: "unauthenticated" } },
      });
    return route.fulfill({ status: 404, headers: corsHeaders });
  });
  await page.goto("/login?signed_out=1");
  const result = await page.evaluate(async () => {
    const { AppStore } = await import("/src/state/store.ts");

    const store: any = new AppStore();
    store.started = true;
    store.update({
      compactInflight: true,
      compactOperation: { operationId: "op1", sessionId: "s1", stage: "started" },
      autoCompactionRetryAvailable: true,
      sessionRecoveryPending: true,
      sessionRecoveryUnknown: true,
      sessionTransportRecovery: "failed",
      modeSelectionPending: true,
      modelSelectionPending: true,
      imageIntakePending: true,
      conversationIds: ["conv-old"],
    });
    store.requireAuth = () => {};
    store.api.connect = () => {};
    await store.dispatch({ type: "SetApiBase", value: "http://127.0.0.1:4108/" });
    const snapshot = store.getSnapshot();
    localStorage.removeItem("microcrab.backend-origin.v1");
    store.api.stop();
    return {
      compactInflight: snapshot.compactInflight,
      compactOperation: snapshot.compactOperation,
      autoCompactionRetryAvailable: snapshot.autoCompactionRetryAvailable,
      sessionRecoveryPending: snapshot.sessionRecoveryPending,
      sessionRecoveryUnknown: snapshot.sessionRecoveryUnknown,
      sessionTransportRecovery: snapshot.sessionTransportRecovery,
      modeSelectionPending: snapshot.modeSelectionPending,
      modelSelectionPending: snapshot.modelSelectionPending,
      imageIntakePending: snapshot.imageIntakePending,
      conversationIds: snapshot.conversationIds,
    };
  });
  expect(result).toEqual({
    compactInflight: false,
    compactOperation: null,
    autoCompactionRetryAvailable: false,
    sessionRecoveryPending: false,
    sessionRecoveryUnknown: false,
    sessionTransportRecovery: null,
    modeSelectionPending: false,
    modelSelectionPending: false,
    imageIntakePending: false,
    conversationIds: [],
  });
});

test("explicit logout followed by manual sign-in re-arms oauth cookieBlocked bounce detection", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const remoteOrigin = "http://127.0.0.1:4108";
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers": "content-type, accept, x-client-tab-id",
  };
  let loginNavigations = 0;
  await page.route(`${webOrigin}/api/auth/session`, (route) =>
    route.fulfill({ status: 404, json: { error: { code: "not_found" } } }),
  );
  await page.route(`${remoteOrigin}/api/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        status: 401,
        headers: corsHeaders,
        json: { error: { code: "unauthenticated" } },
      });
    if (url.pathname === "/api/auth/login") {
      loginNavigations++;
      return route.fulfill({ contentType: "text/html", body: "<h1>IdP</h1>" });
    }
    return route.fulfill({ status: 404, headers: corsHeaders });
  });

  await page.goto("/login?signed_out=1");
  await page.evaluate(() => {
    localStorage.setItem(
      "microcrab.backend-origin.v1",
      "http://127.0.0.1:4108/",
    );
    sessionStorage.setItem(
      "microcrab.auth.auto-login.v1:http://127.0.0.1:4108",
      "logout",
    );
  });
  await page.goto("/login");
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page.locator(".auth-login-error")).toHaveCount(0);
  expect(loginNavigations).toBe(0);

  await page.getByTestId("auth-login-submit").click();
  await expect(page.getByRole("heading", { name: "IdP" })).toBeVisible();
  expect(loginNavigations).toBe(1);

  await page.goto("/login");
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page.getByTestId("backend-url-input")).toBeVisible();
  await expect(page.locator(".auth-login-error")).toContainText("Cookie");
  expect(loginNavigations).toBe(1);
});

test("saving an unreachable backend on /login shows unavailable error without saved banner", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers": "content-type, accept, x-client-tab-id",
  };
  await page.route(`${webOrigin}/api/auth/session`, (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated" } },
    }),
  );
  await page.route("http://127.0.0.1:4199/api/**", (route) =>
    route.abort("connectionrefused"),
  );
  await page.route("http://127.0.0.1:4108/api/**", (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/health")
      return route.fulfill({
        status: 200,
        headers: corsHeaders,
        json: { status: "ok", protocol: 1 },
      });
    return route.fulfill({
      status: 401,
      headers: corsHeaders,
      json: { error: { code: "unauthenticated" } },
    });
  });

  await page.goto("/login?signed_out=1");
  await page.getByTestId("login-backend-toggle").click();
  const input = page.getByTestId("backend-url-input");
  await input.fill("http://127.0.0.1:4108");
  await page.getByTestId("backend-test-btn").click();
  await expect(page.getByTestId("backend-status-banner")).toHaveAttribute(
    "data-tone",
    "success",
  );

  await input.fill("http://127.0.0.1:4199");
  await page.getByTestId("backend-save-btn").click();
  await expect(page.locator(".auth-login-error")).toBeVisible();
  await expect(page.getByTestId("backend-status-banner")).toHaveCount(0);
  await page.evaluate(() => localStorage.removeItem("microcrab.backend-origin.v1"));
});

test("Settings BackendServerControl preserves apiBase when reset is cancelled/blocked", async ({
  page,
  baseURL,
}) => {
  const webOrigin = new URL(baseURL!).origin;
  const remoteOrigin = "http://127.0.0.1:4108";
  const corsHeaders = {
    "access-control-allow-origin": webOrigin,
    "access-control-allow-credentials": "true",
    "access-control-allow-methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers":
      "content-type, accept, x-client-tab-id, x-client-trigger, x-request-id, x-microcrab-executor-lease",
  };
  await page.addInitScript(() => {
    localStorage.setItem("microcrab.backend-origin.v1", "http://127.0.0.1:4108/");
  });
  await page.route(`${remoteOrigin}/api/**`, (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (req.method() === "OPTIONS")
      return route.fulfill({ status: 204, headers: corsHeaders });
    if (url.pathname === "/api/auth/session")
      return route.fulfill({
        headers: corsHeaders,
        json: {
          authenticated: true,
          principal: {
            owner: "u1",
            subject: "u1",
            display_name: "Owner",
            expires_at: 9999999999,
          },
        },
      });
    if (url.pathname === "/api/v1/capabilities")
      return route.fulfill({
        headers: corsHeaders,
        json: {
          protocol: 1,
          limits: { command_bytes: 1048576 },
          features: {},
          methods: [
            "session.list",
            "project.list",
            "model.list",
            "agent.catalog",
            "sessions.watch",
            "conversation.binding",
          ],
        },
      });
    if (url.pathname === "/api/v1/sessions")
      return route.fulfill({
        headers: corsHeaders,
        json: { items: [], unavailable: [], complete: true },
      });
    return route.fulfill({
      status: 200,
      headers: corsHeaders,
      json: { items: [] },
    });
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Owner", exact: true }).click();
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await page.evaluate(async () => {
    const { registerDocumentLeave } = await import(
      "/src/client/document-leave.ts"
    );
    (window as any).__unregisterLeave = registerDocumentLeave(
      () => document.body,
      () => false,
    );
  });
  const input = page.getByTestId("backend-url-input");
  await expect(input).toHaveValue("http://127.0.0.1:4108/");
  await input.fill("http://127.0.0.1:8000/");
  await page.getByTestId("backend-reset-btn").click();
  await expect(input).toHaveValue("http://127.0.0.1:4108/");
  await expect(page.getByTestId("backend-status-banner")).toHaveCount(0);
  await page.evaluate(() => {
    (window as any).__unregisterLeave?.();
    localStorage.removeItem("microcrab.backend-origin.v1");
  });
});

test("backend changes protect outstanding operations and require consent before discarding drafts", async ({ page }) => {
  await page.goto("/login?signed_out=1");
  const result = await page.evaluate(async () => {
    const { AppStore } = await import("/src/state/store.ts");
    const store: any = new AppStore();
    store.connect = async () => {};
    const key = "microcrab.backend-origin.v1";
    const original = store.api;
    let confirmations = 0;
    window.confirm = () => ++confirmations === 2;
    const change = async () => {
      try {
        await store.dispatch({ type: "SetApiBase", value: "http://127.0.0.1:4108/" });
      } catch { /* a blocked change may report a localized error */ }
      return [store.api === original, localStorage.getItem(key), confirmations];
    };
    store.update({ pendingSessionCreation: { operationId: "pending" }, composer: "keep" });
    const active = await change();
    store.update({ pendingSessionCreation: null, savedCreations: [{ operationId: "saved", composerImages: [] }] });
    const saved = await change();
    store.update({ savedCreations: [], composer: "" });
    store.inboxTurn.setRetryRequest("another", { operationId: "retry", route: 1, history: "" });
    const retry = await change();
    store.inboxTurn.clearAll();
    store.drafts.set("another", { composer: "saved", composerImages: [] });
    const refused = await change();
    const retained = store.drafts.has("another");
    const accepted = await change();
    store.update({ forkUnknown: { another: "fork" } });
    try { await store.dispatch({ type: "ResetApiBase" }); } catch {}
    const afterReset = localStorage.getItem(key);
    store.api.stop();
    return { active, saved, retry, refused, retained, accepted, afterReset };
  });
  expect(result).toEqual({
    active: [true, null, 0], saved: [true, null, 0], retry: [true, null, 0],
    refused: [true, null, 1], retained: true,
    accepted: [false, "http://127.0.0.1:4108/", 2], afterReset: "http://127.0.0.1:4108/",
  });
});

test("late logout cannot sign out a replacement backend", async ({ page }) => {
  await page.goto("/login?signed_out=1");
  expect(await page.evaluate(async () => {
    const { AppStore } = await import("/src/state/store.ts");
    const store: any = new AppStore();
    store.connect = async () => {};
    let release!: () => void;
    const gate = new Promise<void>((done) => { release = done; });
    store.api.disconnectHost = () => gate;
    const logout = store.dispatch({ type: "Logout" });
    await store.dispatch({ type: "SetApiBase", value: "http://127.0.0.1:4108/" });
    let attempts = 0;
    store.api.logout = async () => { attempts++; throw Error("unexpected logout"); };
    release();
    await logout;
    store.api.stop();
    return attempts;
  })).toBe(0);
});

test("backend storage failure keeps the current server and displays an error", async ({ page }) => {
  await page.route("**/api/auth/session", (route) => route.fulfill({ json: { authenticated: false } }));
  await page.goto("/login?signed_out=1");
  await page.getByTestId("login-backend-toggle").click();
  await page.evaluate(() => {
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key === "microcrab.backend-origin.v1") throw Error("unavailable");
      write.call(this, key, value);
    };
  });
  await page.getByTestId("backend-url-input").fill("http://127.0.0.1:4108");
  await page.getByTestId("backend-save-btn").click();
  await expect(page.getByTestId("backend-status-banner")).toHaveAttribute("data-tone", "error");
  await expect(page.getByTestId("login-backend-toggle")).toContainText(new URL(page.url()).origin);
});

test("login page displays development exposure warning only when dev_oidc is active", async ({ page }) => {
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      status: 401,
      json: { authenticated: false, dev_oidc: true, error: { code: "unauthenticated" } },
    }),
  );
  await page.goto("/login?signed_out=1");
  await expect(page.getByTestId("auth-dev-oidc-warning")).toBeVisible();

  await page.unroute("**/api/auth/session");
  await page.route("**/api/auth/session", (route) =>
    route.fulfill({
      status: 401,
      json: { error: { code: "unauthenticated" } },
    }),
  );
  await page.reload();
  await expect(page.getByTestId("auth-login-submit")).toBeEnabled();
  await expect(page.getByTestId("auth-dev-oidc-warning")).toHaveCount(0);
});

test("non-secure-context crypto helpers produce valid v4 UUIDs and NIST SHA-256 digests", async () => {
  const { randomUuid, sha256HexSync } = await import("../src/client/crypto");
  const id = randomUuid();
  expect(id).toMatch(
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
  );
  const enc = new TextEncoder();
  expect(sha256HexSync(enc.encode(""))).toBe(
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  );
  expect(sha256HexSync(enc.encode("abc"))).toBe(
    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
  );
  expect(
    sha256HexSync(
      enc.encode("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
    ),
  ).toBe("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
});
