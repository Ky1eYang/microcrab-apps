import { selectSidebarPlugin } from "./plugin-sidebar-selection";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { stateInspection } from "./state-inspection-fixture";
import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

for (const width of [1015, 1100, 900, 390]) {
  test(`plugin rail remains readable and locally closable at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await nativeBackend(page);
    await maintainedPluginBundle(page);
    await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
      route.fulfill({
        json: stateInspection(
          {
            session: { epoch: 3, turn: 4, round: 2 },
            mode: "execute",
            workspace: "controlled-workspace",
          },
          {
            mode: {
              owner: "client",
              visibility: "visible",
              persistence: "persisted",
            },
          },
        ),
      }),
    );

    await page.goto("/#/session/s1");
    await page.locator(".header-right-toggle-btn").click();
    const rail = page.getByRole("complementary", { name: "Plugins" });
    await expect(rail).toBeVisible();
    const sidebar = rail.getByTestId("client-plugin-sidebar");
    await selectSidebarPlugin(sidebar, "Variables Injector");
    const frame = sidebar.getByTestId("plugin-webview").contentFrame();
    await expect(frame.locator('[data-key="mode"] .val-preview')).toHaveText(
      "execute",
    );
    await expect
      .poll(async () => (await rail.boundingBox())?.width ?? 0)
      .toBeGreaterThanOrEqual(280);
    if (width >= 1000) {
      await expect(page.locator(".shell")).toHaveAttribute(
        "data-left-collapsed",
        "true",
      );
      const splitter = rail.getByRole("separator");
      const before = (await rail.boundingBox())!.width;
      await splitter.focus();
      await splitter.press("ArrowRight");
      await expect
        .poll(async () => (await rail.boundingBox())!.width)
        .toBeLessThan(before);
      const start = (await splitter.boundingBox())!;
      const resizeBefore = (await rail.boundingBox())!.width;
      await page.mouse.move(start.x + 3, start.y + 120);
      await page.mouse.down();
      await page.mouse.move(start.x + 20, start.y + 120);
      await page.mouse.up();
      await expect
        .poll(async () => (await rail.boundingBox())!.width)
        .toBeLessThan(resizeBefore);
    } else {
      await expect(rail).toHaveAttribute("data-overlay", "true");
      await expect(page.getByTestId("right-rail-backdrop")).toBeVisible();
    }
    await page.screenshot({
      path: test
        .info()
        .outputPath(
          `variables-injector-governed-readable-sidebar-${width}.png`,
        ),
      fullPage: true,
    });
    await rail.getByTestId("right-rail-close").click();
    await expect(rail).toHaveCount(0);
    await expect(page.locator(".header-right-toggle-btn")).toBeFocused();
    await expect
      .poll(() =>
        page.evaluate(
          () =>
            document.documentElement.scrollWidth <=
            document.documentElement.clientWidth,
        ),
      )
      .toBe(true);
  });
}

for (const entry of ["sidebar", "direct"] as const) {
  test(`expanded Variables Injector via ${entry} loads visible client variables and excludes framework State`, async ({
    page,
  }) => {
    await nativeBackend(page);
    await maintainedPluginBundle(page);
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let reads = 0;
    await page.route(
      "**/api/v1/sessions/s1/state/inspection",
      async (route) => {
        reads++;
        await gate;
        await route.fulfill({
          json: stateInspection(
            {
              session: { epoch: 7, turn: 12, round: 3 },
              mode: "execute",
              limits: { max_processes: 16 },
              workspace: "framework-state-fixture",
              project: { alias: "custom-variable-fixture" },
            },
            {
              project: {
                owner: "client",
                visibility: "visible",
                persistence: "persisted",
              },
            },
          ),
        });
      },
    );

    if (entry === "sidebar") {
      await page.goto("/#/session/s1");
      await page.locator(".header-right-toggle-btn").click();
      const sidebar = page.getByTestId("client-plugin-sidebar");
      await selectSidebarPlugin(sidebar, "Variables Injector");
      await sidebar.getByTestId("plugin-expand").click();
    } else {
      await page.goto("/#/session/s1/plugins/microcrab.variables-injector");
      await expect(page.getByTestId("client-plugin-sidebar")).toHaveCount(0);
    }
    const expanded = page
      .getByTestId("expanded-plugin-page")
      .getByTestId("plugin-webview")
      .contentFrame();
    await expect.poll(() => reads).toBeGreaterThan(0);
    await expect(
      expanded.getByText("正在读取变量…", { exact: true }),
    ).toBeVisible();
    await expect(expanded.locator(".var-card")).toHaveCount(0);
    release();
    await expect(
      expanded.getByText("custom-variable-fixture", { exact: false }),
    ).toBeVisible();
    for (const key of ["session", "limits", "mode", "workspace"])
      await expect(expanded.locator('[data-key="' + key + '"]')).toHaveCount(0);
    await expect(
      expanded.getByText("framework-state-fixture", { exact: false }),
    ).toHaveCount(0);
    await expect(
      expanded.getByText("正在读取变量…", { exact: true }),
    ).toHaveCount(0);
    const search = expanded.getByRole("searchbox");
    await search.fill("unmatched-query");
    await expect(expanded.locator(".var-card")).toHaveCount(0);
    await expect(expanded.locator("#btn-new")).toBeVisible();
    await expanded.locator("#btn-clear-search").click();
    await expect(search).toHaveValue("");
    await expect(
      expanded.getByText("custom-variable-fixture", { exact: false }),
    ).toBeVisible();
    await page.screenshot({
      path: test.info().outputPath(`variables-injector-expanded-${entry}.png`),
      fullPage: true,
    });
  });
}
