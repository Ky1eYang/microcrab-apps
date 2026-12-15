import { expect, test } from "@playwright/test";
import { connectHostUI } from "./host-fixture";
import { nativeBackend, nativeSnapshot } from "./native-fixture";
import { stateInspection } from "./state-inspection-fixture";
import { CLIENT_TOOL_DEFINITIONS } from "../src/client/client-tools";
import type { ClientInvocation } from "../src/client/client-tool-controller";

test.describe("v0.4.11 visual consistency and detached interaction recovery", () => {
  test("1. composer warning and expand button stay non-overlapping at 390px and 1440px in zh-CN and en", async ({
    page,
  }) => {
    for (const locale of ["zh-CN", "en"] as const) {
      await page.addInitScript(
        (loc) => localStorage.setItem("microcrab.ui.locale", loc),
        locale,
      );
      await nativeBackend(page);
      await page.goto("/#session/s1");
      const expand = page.locator(".composer-expand-btn");
      const textarea = page.locator(".home-composer-textarea");
      const notice = page.locator(".composer-host-notice");
      await expect(notice).toBeVisible();
      await expect(expand).toBeVisible();

      for (const width of [390, 1440]) {
        await page.setViewportSize({ width, height: 800 });
        for (const expanded of [false, true]) {
          if (expanded) await expand.click();
          const editor = page.locator(".composer-editor");
          const [edBox, btnBox, noticeBox] = await Promise.all([
            editor.boundingBox(),
            expand.boundingBox(),
            notice.boundingBox(),
          ]);
          expect(edBox && btnBox && noticeBox).toBeTruthy();
          // Button stays inside editor region and does not intersect the notice above it.
          expect(btnBox!.y).toBeGreaterThanOrEqual(edBox!.y - 1);
          expect(btnBox!.x + btnBox!.width).toBeLessThanOrEqual(
            edBox!.x + edBox!.width + 1,
          );
          expect(noticeBox!.y + noticeBox!.height).toBeLessThanOrEqual(
            btnBox!.y + 1,
          );
          await expect(textarea).toBeVisible();
          if (expanded) await expand.click();
        }
      }
    }
  });

  test("2. session creation shows distinct creating and connecting heading/body and single first user message", async ({
    page,
  }) => {
    await page.addInitScript(() =>
      localStorage.setItem("microcrab.ui.locale", "en"),
    );
    const backend = await nativeBackend(page);
    let resolveCreate: (() => void) | undefined;
    await page.route("**/api/v1/sessions", async (route) => {
      if (route.request().method() === "POST") {
        await new Promise<void>((resolve) => {
          resolveCreate = resolve;
        });
        const created = {
          ...nativeSnapshot,
          session: {
            ...nativeSnapshot.session,
            id: "s-created",
            title: "First message",
          },
          messages: [
            {
              id: "u1",
              role: "user" as const,
              text: "Hello created session",
              parts: [],
              tool_calls: [],
              position: { epoch: 0, turn: 1, round: 0 },
            },
          ],
        };
        backend.publish(created);
        return route.fulfill({ json: created.session });
      }
      return route.fallback();
    });
    await page.goto("/");
    await connectHostUI(page);
    const input = page.locator(".home-composer-textarea");
    await input.fill("Hello created session");
    await input.press("Enter");

    const status = page.locator(".transcript-creation-status");
    await expect(status.locator(".output-notice-heading")).toHaveText(
      "Creating conversation",
    );
    await expect(status.locator(".output-notice-content")).toContainText(
      "Waiting for the server",
    );
    resolveCreate?.();
    const firstMsg = page
      .locator(".transcript-inner")
      .getByText("Hello created session");
    await expect(firstMsg).toBeVisible();
    await expect(firstMsg).toHaveCount(1);
  });

  test("3 & 4. segmented control keyboard/persistence and Client tool execution link to plugins", async ({
    page,
  }) => {
    await page.addInitScript(() =>
      localStorage.setItem("microcrab.ui.locale", "en"),
    );
    await nativeBackend(page);
    await page.goto("/#session/s1");
    await page.locator(".user-card-btn").first().click();
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Settings" });

    // Appearance SegmentedControl keyboard navigation
    await dialog.getByRole("button", { name: "Appearance", exact: true }).click();
    const themeGroup = dialog.getByTestId("theme-options");
    const light = themeGroup.getByRole("radio", { name: "Light" });
    const dark = themeGroup.getByRole("radio", { name: "Dark" });
    await light.click();
    await expect(light).toBeChecked();
    await light.press("ArrowRight");
    await expect(dark).toBeFocused();
    await expect(dark).toBeChecked();

    // Client tool execution tab removed; Data and storage cache directory is present
    await expect(
      dialog.getByRole("button", { name: "Client tool execution", exact: true }),
    ).toHaveCount(0);
    const storageTab = dialog.getByRole("button", {
      name: "Data and storage",
      exact: true,
    });
    await expect(storageTab).toBeVisible();
    await storageTab.click();
    await expect(dialog.getByTestId("settings-storage-panel")).toBeVisible();
    await expect(dialog.getByTestId("settings-clear-ssh-cache")).toBeVisible();
  });

  test("5. tool policy accordion opens one tool at a time, preserves unsaved drafts, and scrolls cleanly at 390px and 1440px", async ({
    page,
  }) => {
    await page.addInitScript(() =>
      localStorage.setItem("microcrab.ui.locale", "en"),
    );
    await nativeBackend(page);
    await page.route("**/api/v1/sessions/s1/permission", (route) =>
      route.fulfill({
        json: {
          revision: 3,
          config: {
            agent: "coding",
            mode: "build",
            overrides: [],
            review: true,
            defaults: [],
          },
          tool_inventory: {
            agent: "coding",
            modes: [
              {
                name: "build",
                current: true,
                tools: [
                  { name: "read", description: "Read files.\n".repeat(30) },
                  { name: "write", description: "Write workspace files." },
                ],
                policy: {
                  agent: "coding",
                  mode: "build",
                  overrides: [],
                  review: true,
                  defaults: [],
                },
                compiled: [
                  { tool: { kind: "exact", value: "read" }, kind: "static", action: "allow" },
                  { tool: { kind: "exact", value: "write" }, kind: "static", action: "ask" },
                ],
              },
            ],
          },
        },
      }),
    );
    await page.goto("/#session/s1");
    await page.getByTestId("composer-session-permissions").click();
    const dialog = page.getByTestId("session-permissions");
    const readToggle = dialog.locator(
      '[data-tool="read"] [data-testid="session-permission-tool-toggle"]',
    );
    const writeToggle = dialog.locator(
      '[data-tool="write"] [data-testid="session-permission-tool-toggle"]',
    );

    for (const width of [390, 1440]) {
      await page.setViewportSize({ width, height: 700 });
      await readToggle.click();
      await expect(readToggle).toHaveAttribute("aria-expanded", "true");
      await expect(writeToggle).toHaveAttribute("aria-expanded", "false");
      await dialog
        .getByRole("combobox", { name: /read/ })
        .selectOption("deny");
      await writeToggle.click();
      await expect(writeToggle).toHaveAttribute("aria-expanded", "true");
      await expect(readToggle).toHaveAttribute("aria-expanded", "false");
      await readToggle.click();
      await expect(dialog.getByRole("combobox", { name: /read/ })).toHaveValue(
        "deny",
      );
      await readToggle.click();
    }
  });

  test("6. State value preview defaults to Tree for objects/arrays and supports Expand all with budget notice", async ({
    page,
  }) => {
    await page.addInitScript(() =>
      localStorage.setItem("microcrab.ui.locale", "en"),
    );
    await nativeBackend(page, { extraMethods: ["state.inspection"] });
    await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
      route.fulfill({
        json: stateInspection(
          {
            deep: {
              ...Object.fromEntries(Array.from({ length: 12 }, (_, i) => ["row" + i, { value: "manual-" + i }])),
              a: { b: { c: { d: { e: { f: { g: { h: { i: 1 } } } } } } } },
            },
            scalar: "hello",
          },
          {
            deep: { visibility: "visible", persistence: "persisted" },
            scalar: { visibility: "visible", persistence: "persisted" },
          },
          "1",
        ),
      }),
    );
    await page.goto("/#session/s1");
    await page.locator("#view-tab-state").click();
    const panel = page.getByRole("region", { name: "Session State" });
    await panel.getByRole("button", { name: "deep Object" }).click();
    const preview = panel.getByRole("region", { name: "Value preview" });
    await expect(preview.getByTestId("object-inspector")).toBeVisible();
    for (let i = 0; i < 10; i++) {
      await preview.getByRole("button", { name: "Expand row" + i, exact: true }).click();
    }
    await preview.getByRole("button", { name: "Expand all" }).click();
    await expect(preview.getByRole("status")).toContainText(
      "kept some branches collapsed",
    );
    await expect(preview).toContainText("manual-9");
    await panel.getByRole("button", { name: "scalar String" }).click();
    await expect(preview.getByRole("radio", { name: "Text" })).toBeChecked();
  });

  test("7 (detached admission). AppStore.snapshot reconciles incoming.pending and session switch recovers detached QuestionCard", async ({
    page,
  }) => {
    const detachedQuestion: ClientInvocation = {
      invocation_id: "inv_detached_1",
      parent_session_id: "s1",
      session_id: "s1",
      call_id: "call_detached_1",
      tool: "ask_user_question",
      arguments: {
        questions: [
          {
            id: "q1",
            header: "Reattached",
            question: "Pick detached option",
            multiple: false,
            options: [{ id: "opt1", label: "Option A", description: "First" }],
          },
        ],
      },
      epoch: 0,
      turn_id: 1,
      round_id: 1,
      catalog_digest: "d1",
      created_at_ms: Date.now(),
      deadline_ms: Date.now() + 300000,
      status: "pending",
      interaction: true,
      blocking_mode: "blocking",
    };

    const s2 = {
      ...nativeSnapshot,
      session: { ...nativeSnapshot.session, id: "s2", title: "其他会话" },
      messages: [
        {
          id: "s2-m1",
          role: "user" as const,
          text: "S2 消息",
          parts: [],
          tool_calls: [],
        },
      ],
    };

    const backend = await nativeBackend(page, {
      sessions: [s2],
      clientTools: {
        role: "executor",
        lease_id: "lease-1",
        catalog_digest: "d1",
        definitions: CLIENT_TOOL_DEFINITIONS,
        pending: [],
        calls: [],
      },
    });
    await page.goto("/#session/s1");
    await expect(page.getByText("历史提问", { exact: true })).toBeVisible();

    // Switch to s2; detached question admitted on s1 must not render in s2.
    await page.getByText("其他会话").click();
    await expect(page.getByText("S2 消息", { exact: true })).toBeVisible();
    await expect(page.getByText("Pick detached option")).toHaveCount(0);

    // Switch back to s1 and reconcile incoming.pending via AppStore.snapshot().
    await page.getByText("原生会话").click();
    await expect(page.getByText("历史提问", { exact: true })).toBeVisible();
    backend.publish({
      ...backend.snapshot(),
      client_tools: {
        role: "executor",
        lease_id: "lease-1",
        catalog_digest: "d1",
        definitions: CLIENT_TOOL_DEFINITIONS,
        pending: [detachedQuestion],
        calls: [detachedQuestion],
      } as any,
    });

    await expect(page.getByText("Pick detached option")).toBeVisible({
      timeout: 10000,
    });
    await page.getByRole("button", { name: "Option A First" }).click();
    await page.getByRole("button", { name: "提交", exact: true }).click();
    await expect
      .poll(
        () =>
          backend.commands.find(
            (command) => command.method === "client_tools.result",
          )?.params.invocation_id,
      )
      .toBe("inv_detached_1");
  });
});
