import { selectSidebarPlugin } from "./plugin-sidebar-selection";
import { expect, test, type Page } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { stateInspection } from "./state-inspection-fixture";

const id = "microcrab.variables-injector";

async function zigBundle(page: Page) {
  const { plugins } = await maintainedPluginBundle(page);
  const records = plugins.filter((entry) => entry.id === id);
  expect(records).toHaveLength(1);
  return records[0];
}

async function openExpanded(page: Page) {
  if (!page.url().endsWith("/#/session/s1")) await page.goto("/#/session/s1");
  const sidebar = page.getByTestId("client-plugin-sidebar");
  if (!(await sidebar.isVisible()))
    await page.locator(".header-right-toggle-btn").click();
  await selectSidebarPlugin(sidebar, "Variables Injector");
  await sidebar.getByTestId("plugin-expand").click();
  const webview = page
    .getByTestId("expanded-plugin-page")
    .getByTestId("plugin-webview");
  await expect(webview).toHaveAttribute("data-status", "ready");
  return webview;
}

async function screenshot(page: Page, name: string) {
  await page.screenshot({
    path: test.info().outputPath(name),
    fullPage: true,
    animations: "disabled",
  });
}

test("real Zig Injector declares only editing targets and rejects undeclared views before State calls", async ({
  page,
}) => {
  await nativeBackend(page);
  const artifact = await zigBundle(page);
  await page.route("**/zig-acceptance", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: "<!doctype html><title>Zig acceptance</title>",
    }),
  );
  await page.goto("/zig-acceptance");
  const result = await page.evaluate(async ({ file, sha256 }) => {
    const path = "/src/plugins/component.ts";
    const { inspectComponent, instantiate } = await import(path);
    const bytes = new Uint8Array(
      await (await fetch(`/plugins/${file}`)).arrayBuffer(),
    );
    const digest = [
      ...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)),
    ]
      .map((v) => v.toString(16).padStart(2, "0"))
      .join("");
    if (digest !== sha256) throw new Error("Zig route digest mismatch");
    const inspection = await inspectComponent(bytes);
    const effects: string[] = [];
    const { guest, manifest } = await instantiate(inspection, {
      "microcrab:client-plugin/view-types@0.4.0": {},
      "microcrab:client-plugin/session-state@0.4.0": {
        request: (kind: string) => {
          effects.push(kind);
          return effects.length;
        },
      },
      "microcrab:client-plugin/session-state-write@0.4.0": {
        request: (kind: string) => {
          effects.push(kind);
          return effects.length;
        },
      },
    });
    const contexts = [null, "s1"].flatMap((session_id) =>
      ["en", "zh-CN"].map((locale) => ({
        schema_version: 1,
        server_origin: location.origin,
        owner_id: "zig-acceptance",
        session_id,
        locale,
        instance_generation: 1,
        surface: {
          surface_id: `setting-${locale}-${session_id}`,
          target: "setting-page",
        },
      })),
    );
    const unsupported = contexts.flatMap((ctx) => {
      const initialized = JSON.parse(guest.init(JSON.stringify(ctx)));
      const vars = JSON.stringify(initialized.vars_patch ?? {});
      const views = ["setting-page", "session-tab", "block-slot"].map(
        (target) => guest.renderView(target, vars, JSON.stringify(ctx)),
      );
      // Invalid context proves undeclared targets return before context parsing.
      views.push(guest.renderView("setting-page", vars, "not JSON"));
      for (const action of [
        "refresh",
        "save-json",
        "delete-field",
        "observe-operation",
      ])
        guest.onAction(
          action,
          JSON.stringify({
            key: "owned",
            value: 99,
            operation_id: "93b8007f-c111-4b5a-a819-e222cf000001",
          }),
          vars,
          JSON.stringify(ctx),
        );
      return views;
    });
    const absent = contexts
      .filter((ctx) => ctx.session_id === null)
      .flatMap((ctx) =>
        ["sidebar", "expanded-page"].map((target) => {
          const context = {
            ...ctx,
            surface: { surface_id: `absent-${ctx.locale}-${target}`, target },
          };
          const initialized = JSON.parse(guest.init(JSON.stringify(context)));
          return {
            locale: ctx.locale,
            view: guest.renderView(
              target,
              JSON.stringify(initialized.vars_patch ?? {}),
              JSON.stringify(context),
            ),
          };
        }),
      );
    return {
      imports: inspection.imports,
      manifest,
      effects,
      unsupported,
      absent,
      digest,
    };
  }, artifact);
  expect([...result.imports].sort()).toEqual(
    [
      "microcrab:client-plugin/session-state@0.4.0",
      "microcrab:client-plugin/session-state-write@0.4.0",
      "microcrab:client-plugin/view-types@0.4.0",
    ].sort(),
  );
  expect(result.manifest).toMatchObject({
    id,
    name: "Variables Injector",
    version: "0.4.0",
    targets: ["sidebar", "expanded-page"],
  });
  expect(result.effects).toEqual([]);
  expect(result.absent).toHaveLength(4);
  for (const { view, locale } of result.absent) {
    expect(view.mode).toBe("webview-html");
    expect(view.content).toContain(
      locale === "en"
        ? "Select a conversation to inspect its session state."
        : "请选择一个会话以查看其状态。",
    );
    expect(view.content).not.toMatch(/<(?:input|textarea|form|button)\b/i);
  }
  expect(result.unsupported).toHaveLength(16);
  for (const view of result.unsupported) {
    expect(view.mode).toBe("native-json");
    expect(JSON.parse(view.content)).toBeNull();
    expect(view.error).toBeUndefined();
  }
});

for (const session of [false, true]) {
  test(`real Zig manager never mounts inspection views with Session=${session}`, async ({
    page,
  }) => {
    await nativeBackend(page);
    await zigBundle(page);
    const stateCalls: string[] = [];
    await page.route("**/api/v1/sessions/s1/state/inspection", (route) => {
      stateCalls.push(route.request().url());
      return route.fulfill({
        json: stateInspection({ owned: "inspection-view" }, {}),
      });
    });
    await page.goto(session ? "/#/session/s1/plugins" : "/#/plugins");
    const manager = page.getByTestId("client-plugins-manager");
    await manager.locator(`[data-plugin-nav-id="${id}"]`).click();
    await expect(
      manager.locator(`article[data-plugin-id="${id}"]`),
    ).toHaveAttribute("data-status", "ready");
    await expect(manager.getByTestId("plugin-webview")).toHaveCount(0);
    await expect(
      manager.getByRole("button", { name: "展开", exact: true }),
    ).toHaveCount(0);
    expect(stateCalls).toEqual([]);
  });
}

test("real Zig sidebar and expanded editor follow live host themes without losing the document or draft", async ({
  page,
}) => {
  await nativeBackend(page);
  await zigBundle(page);
  await page.emulateMedia({ colorScheme: "light" });
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({
      json: stateInspection(
        { owned: { original: true }, framework: "locked" },
        {
          owned: { visibility: "visible", persistence: "persisted" },
        },
      ),
    }),
  );
  await page.goto("/#/session/s1");
  await page.locator(".header-right-toggle-btn").click();
  const sidebar = page
    .getByTestId("client-plugin-sidebar")
    .getByTestId("plugin-webview");
  await expect(sidebar).toHaveAttribute("data-status", "ready");

  const assertTheme = async (
    webview: ReturnType<Page["getByTestId"]>,
    theme: "light" | "dark",
  ) => {
    await page.emulateMedia({ colorScheme: theme });
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    const frame = webview.contentFrame();
    await expect(frame.locator("html")).toHaveAttribute("data-theme", theme);
    const host = await page.locator("html").evaluate((root) => {
      const style = getComputedStyle(root);
      const probe = document.createElement("span");
      document.body.appendChild(probe);
      const color = (token: string) => {
        probe.style.color = style.getPropertyValue(token);
        return getComputedStyle(probe).color;
      };
      const colors = {
        background: color("--bg"),
        text: color("--text"),
        surface: color("--surface"),
        subtle: color("--bg-subtle"),
        ink: color("--ink"),
        contrast: color("--ink-contrast"),
        danger: color("--danger"),
        control: color("--control-border"),
      };
      probe.remove();
      return colors;
    });
    await expect(frame.locator("body")).toHaveCSS(
      "background-color",
      host.background,
    );
    await expect(frame.locator("body")).toHaveCSS("color", host.text);
    await expect(frame.locator('[data-key="owned"].var-card')).toHaveCSS(
      "background-color",
      host.surface,
    );
    await expect(frame.locator('[data-key="owned"] .val-preview')).toHaveCSS(
      "background-color",
      host.subtle,
    );
    await expect(frame.locator('[data-key="owned"] .card-title')).toHaveCSS(
      "color",
      host.text,
    );
    await expect(frame.locator('[data-key="framework"]')).toHaveCount(0);
    await expect(frame.locator("#btn-new")).toHaveCSS(
      "background-color",
      host.ink,
    );
    await expect(frame.locator("#btn-new")).toHaveCSS("color", host.contrast);
    await expect(frame.locator("#search")).toHaveCSS(
      "border-top-color",
      host.control,
    );
    await expect(frame.locator("#delete-confirm")).toHaveCSS(
      "border-top-color",
      host.danger,
    );
    return host;
  };

  for (const theme of ["light", "dark"] as const)
    await assertTheme(sidebar, theme);
  const webview = await openExpanded(page);
  const frame = webview.contentFrame();
  await expect(frame.locator('[data-key="owned"].var-card')).toBeVisible();
  await frame
    .locator("body")
    .evaluate((body) => body.setAttribute("data-theme-document", "retained"));
  await frame.locator('[data-key="owned"] .op-edit').click();
  await frame.locator("#modal-val").fill('{"unsaved":"theme draft"}');
  for (const theme of ["light", "dark", "light"] as const) {
    const host = await assertTheme(webview, theme);
    await expect(frame.locator("body")).toHaveAttribute(
      "data-theme-document",
      "retained",
    );
    await expect(frame.locator("#edit-modal")).toHaveClass(/open/);
    await expect(frame.locator("#modal-val")).toHaveValue(
      '{"unsaved":"theme draft"}',
    );
    await expect(frame.locator("#edit-modal .modal-box")).toHaveCSS(
      "background-color",
      host.surface,
    );
    await expect(frame.locator("#modal-val")).toHaveCSS("color", host.text);
  }
  await frame.locator("#modal-cancel").click();
  await frame.locator('[data-key="owned"] .op-del').click();
  for (const theme of ["light", "dark"] as const) {
    const host = await assertTheme(webview, theme);
    await expect(frame.locator("#delete-modal")).toHaveClass(/open/);
    await frame.locator("#delete-confirm").hover();
    await expect(frame.locator("#delete-confirm")).toHaveCSS(
      "background-color",
      host.ink,
    );
    await expect(frame.locator("#delete-confirm")).toHaveCSS(
      "color",
      host.contrast,
    );
  }
});

test("real Zig Worker renders sidebar and expanded Webview with inspection governance and updates projection without iframe reload", async ({
  page,
}) => {
  await nativeBackend(page);
  await zigBundle(page);
  let revision = 1;
  let reads = 0;
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) => {
    reads++;
    return route.fulfill({
      json: stateInspection(
        {
          framework: `framework-${revision}`,
          owned: { revision },
          delegated: 7,
          secret: "invisible-source",
        },
        {
          owned: { visibility: "visible", persistence: "persisted" },
          delegated: {
            owner: "agent",
            editors: ["agent", "client"],
            visibility: "visible",
            persistence: "ephemeral",
          },
          secret: { visibility: "invisible", persistence: "ephemeral" },
        },
        String(revision),
      ),
    });
  });
  await page.goto("/#/session/s1");
  await page.locator(".header-right-toggle-btn").click();
  const sidebar = page
    .getByTestId("client-plugin-sidebar")
    .getByTestId("plugin-webview");
  await expect(sidebar).toHaveAttribute("data-status", "ready");
  await expect(
    sidebar.contentFrame().locator("#observe-operation"),
  ).toBeHidden();
  await expect(
    sidebar.contentFrame().locator('[data-key="owned"].var-card'),
  ).toContainText('"revision": 1');
  for (const key of ["framework", "delegated", "secret"])
    await expect(
      sidebar.contentFrame().locator('[data-key="' + key + '"]'),
    ).toHaveCount(0);
  await screenshot(page, "sidebar.png");
  const webview = await openExpanded(page);
  const frame = webview.contentFrame();
  await expect(frame.locator('[data-key="owned"].var-card')).toContainText(
    '"revision": 1',
  );
  await frame
    .locator("body")
    .evaluate((node) => node.setAttribute("data-zig-document", "survived"));
  await expect(frame.getByText("invisible-source")).toHaveCount(0);
  revision = 2;
  const beforeReads = reads;
  await frame.locator("#btn-refresh").click();
  await expect.poll(() => reads).toBeGreaterThan(beforeReads);
  await expect(frame.locator('[data-key="owned"].var-card')).toContainText(
    '"revision": 2',
  );
  await expect(frame.locator("body")).toHaveAttribute(
    "data-zig-document",
    "survived",
  );
  for (const key of ["framework", "delegated", "secret"])
    await expect(frame.locator('[data-key="' + key + '"]')).toHaveCount(0);
  await screenshot(page, "expanded-live.png");
});

test("real Zig unknown writes are observed by exact operation identity through queued to applied without replay", async ({
  page,
}) => {
  await nativeBackend(page);
  await zigBundle(page);
  let revision = 1;
  let current = 1;
  const snapshot = () =>
    stateInspection(
      { owned: current },
      {
        owned: { visibility: "visible", persistence: "persisted" },
      },
      String(revision),
    );
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({ json: snapshot() }),
  );
  const writes: any[] = [];
  await page.route("**/api/v1/sessions/s1/variables", async (route) => {
    const body = route.request().postDataJSON();
    writes.push(body);
    if (writes.length === 1) return route.abort("failed");
    const before = snapshot().witness;
    current = body.change.set.owned;
    revision++;
    return route.fulfill({
      json: {
        operation_id: body.operation_id,
        status: "applied",
        boundary: "next_state_patch",
        commit: { before, after: snapshot().witness, changed: true },
      },
    });
  });
  const observations: string[] = [];
  await page.route("**/api/v1/sessions/s1/variables/operations/*", (route) => {
    expect(route.request().method()).toBe("GET");
    const operation_id = decodeURIComponent(
      route.request().url().split("/").at(-1)!,
    );
    observations.push(operation_id);
    if (observations.length === 1)
      return route.fulfill({
        json: {
          operation_id,
          status: "unknown",
          reason: {
            code: "outcome_unknown",
            message: "Receipt not yet certified",
          },
        },
      });
    if (observations.length === 2)
      return route.fulfill({ json: { operation_id, status: "queued" } });
    const before = snapshot().witness;
    current = 2;
    revision++;
    return route.fulfill({
      json: {
        operation_id,
        status: "applied",
        boundary: "next_state_patch",
        commit: { before, after: snapshot().witness, changed: true },
      },
    });
  });
  const webview = await openExpanded(page);
  const frame = webview.contentFrame();
  const card = frame.locator('[data-key="owned"].var-card');
  await expect(card).toContainText("1");
  await card.locator(".op-edit").click();
  await frame.locator("#modal-val").fill("2");
  await frame.locator("#modal-save").click();
  await expect.poll(() => writes.length).toBe(1);
  const observe = frame.locator("#observe-operation");
  await expect(observe).toBeVisible();
  await expect(frame.locator("#modal-save")).toBeDisabled();
  await expect(frame.locator("#modal-val")).toHaveValue("2");
  await expect(card.locator(".val-preview")).toHaveText("1");
  await screenshot(page, "edit-unknown.png");
  await observe.click();
  await expect.poll(() => observations.length).toBe(1);
  await expect(frame.locator("#modal-alert")).toHaveText(
    "Receipt not yet certified",
  );
  await expect(frame.locator("#modal-save")).toBeDisabled();
  await observe.click();
  await expect.poll(() => observations.length).toBe(2);
  await expect(frame.locator("#modal-alert")).toBeEmpty();
  await expect(frame.locator("#modal-save")).toBeDisabled();
  await expect(observe).toBeEnabled();
  expect(writes).toHaveLength(1);
  await observe.click();
  await expect(card.locator(".val-preview")).toHaveText("2");
  expect(observations).toEqual([
    writes[0].operation_id,
    writes[0].operation_id,
    writes[0].operation_id,
  ]);
  expect(writes).toHaveLength(1);
  await expect(frame.locator("#edit-modal")).not.toHaveClass(/open/);
  await card.locator(".op-edit").click();
  await frame.locator("#modal-val").fill("3");
  await frame.locator("#modal-save").click();
  await expect(card.locator(".val-preview")).toHaveText("3");
  expect(writes).toHaveLength(2);
  expect(writes[1].operation_id).not.toBe(writes[0].operation_id);
  expect(writes[1].expected.variables_revision).toBe("2");
  await screenshot(page, "edit-observed-applied.png");
});

for (const outcome of ["applied", "rejected", "conflict"] as const) {
  test(`real Zig edit keeps its draft pending until the checked ${outcome} receipt`, async ({
    page,
  }) => {
    await nativeBackend(page);
    await zigBundle(page);
    const failureMessage =
      outcome === "conflict"
        ? "variable inspection is stale; inspect current variables and explicitly save again"
        : "Client write authority revoked by fixture";
    let revision = 1;
    let current = { before: true } as Record<string, boolean>;
    const snapshot = () =>
      stateInspection(
        { owned: current },
        {
          owned: { visibility: "visible", persistence: "persisted" },
        },
        String(revision),
      );
    let inspections = 0;
    await page.route("**/api/v1/sessions/s1/state/inspection", (route) => {
      inspections++;
      return route.fulfill({ json: snapshot() });
    });
    let release!: () => void;
    const held = new Promise<void>((done) => {
      release = done;
    });
    const writes: any[] = [];
    await page.route("**/api/v1/sessions/s1/variables", async (route) => {
      const body = route.request().postDataJSON();
      writes.push(body);
      await held;
      if (outcome !== "applied") {
        await route.fulfill({
          status: outcome === "conflict" ? 409 : 403,
          json: {
            error: {
              code:
                outcome === "conflict"
                  ? "variable_conflict"
                  : "variable_permission_denied",
              message: failureMessage,
              details: { operation_id: body.operation_id },
            },
          },
        });
      } else {
        const before = snapshot().witness;
        current = body.change.set.owned;
        revision++;
        await route.fulfill({
          json: {
            operation_id: body.operation_id,
            status: "applied",
            boundary: "next_state_patch",
            commit: { before, after: snapshot().witness, changed: true },
          },
        });
      }
    });
    const webview = await openExpanded(page);
    const frame = webview.contentFrame();
    const card = frame.locator('[data-key="owned"].var-card');
    await expect(card).toContainText('"before": true');
    await card.locator(".op-edit").click();
    await frame.locator("#modal-val").fill('{"after":true}');
    const readsBefore = inspections;
    await frame.locator("#modal-save").click();
    try {
      await expect.poll(() => writes.length).toBe(1);
      expect(Object.keys(writes[0]).sort()).toEqual([
        "change",
        "expected",
        "operation_id",
      ]);
      expect(writes[0]).toMatchObject({
        expected: snapshot().witness,
        change: { set: { owned: { after: true } } },
      });
      expect(writes[0].operation_id).toMatch(
        /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
      );
      await expect(frame.locator("#edit-modal")).toHaveClass(/open/);
      await expect(frame.locator("#modal-save")).toBeDisabled();
      await expect(frame.locator("#modal-val")).toHaveValue('{"after":true}');
      await expect(card).toContainText('"before": true');
      expect(inspections).toBe(readsBefore);
      await screenshot(page, `edit-${outcome}-pending.png`);
    } finally {
      release();
    }
    if (outcome === "applied") {
      await expect(card).toContainText('"after": true');
      await expect(frame.locator("#edit-modal")).not.toHaveClass(/open/);
      await expect.poll(() => inspections).toBeGreaterThan(readsBefore);
    } else {
      await expect(frame.locator("#edit-modal")).toHaveClass(/open/);
      await expect(frame.locator("#modal-val")).toHaveValue('{"after":true}');
      await expect(page.locator('.toast[data-kind="error"]')).toContainText(
        failureMessage,
      );
      await expect(frame.locator("#modal-alert")).toContainText(failureMessage);
      await expect(frame.locator("#modal-save")).toBeEnabled();
      await expect(card).toContainText('"before": true');
      expect(current).toEqual({ before: true });
    }
    expect(writes).toHaveLength(1);
    await screenshot(page, `edit-${outcome}-receipt.png`);
  });
}

test("real Zig Worker rechecks deletion permission after opening the confirmation", async ({
  page,
}) => {
  await nativeBackend(page);
  await zigBundle(page);
  let reads = 0;
  let writes = 0;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/v1/sessions/s1/state/inspection", async (route) => {
    const deletable = ++reads === 1;
    if (!deletable) await gate;
    const result = stateInspection(
      { owned: "retained" },
      {
        owned: {
          owner: "client",
          visibility: "visible",
          persistence: "persisted",
        },
      },
      deletable ? "1" : "2",
    );
    result.descriptors.owned.deletable = deletable;
    return route.fulfill({ json: result });
  });
  await page.route("**/api/v1/sessions/s1/variables", (route) => {
    writes++;
    return route.fulfill({ status: 403 });
  });
  const view = await openExpanded(page);
  const frame = view.contentFrame();
  const button = frame.locator('[data-key="owned"] .op-del');
  await expect(button).toBeEnabled();
  // Finish an in-flight refresh while the confirmation covers the toolbar.
  try {
    await frame.locator("#btn-refresh").click();
    await expect.poll(() => reads).toBe(2);
    await button.click();
    await expect(frame.locator("#delete-modal")).toHaveClass(/open/);
  } finally {
    release();
  }
  await expect(button).toBeDisabled();
  const confirm = frame.locator("#delete-confirm");
  if (await confirm.isEnabled()) await confirm.click();
  await expect(frame.locator("#delete-modal")).toHaveClass(/open/);
  await frame.locator("#delete-cancel").click();
  await expect(frame.locator('[data-key="owned"] .val-preview')).toHaveText(
    "retained",
  );
  expect(writes).toBe(0);
});
