import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { stateInspection } from "./state-inspection-fixture";
import { test, expect } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

test("emitted MCP settings configure and revoke an exact disabled service", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  let externalCalls = 0;
  await page.route("https://production-mcp.example.test/**", (route) => {
    externalCalls++;
    return route.abort();
  });
  await page.goto("/#/session/s1/plugins");
  const manager = page.getByTestId("client-plugins-manager");
  await manager.locator('[data-plugin-nav-id="microcrab.mcp-bridge"]').click();
  const surface = manager
    .getByTestId("plugin-setting-surface")
    .frameLocator("iframe");
  await expect(surface.getByTestId("mcp-settings")).toBeVisible();
  await surface.getByTestId("add-server").click();
  await surface.getByTestId("server-id").fill("production-fixture");
  await surface
    .getByTestId("server-endpoint")
    .fill("https://production-mcp.example.test/mcp");
  await surface.getByTestId("server-enabled").uncheck();
  await surface.getByTestId("save-config").click();
  const row = surface.getByTestId("server-row");
  await expect(row).toHaveText(/production-fixture/);
  expect(externalCalls).toBe(0);
  await row.getByTestId("remove-server").click();
  await surface.getByTestId("delete-confirm").click();
  await expect(row).toHaveCount(0);
  expect(externalCalls).toBe(0);
});

test("emitted Variables Injector Worker renders full-page UI across themes and mobile widths", async ({
  page,
}) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
    route.fulfill({
      json: stateInspection(
        {
          configuration: {
            workspace: "controlled-browser-fixture",
            enabled: true,
          },
          private_setting: { original: "invisible fixture value" },
          live_setting: [1, 2, 3],
        },
        {
          configuration: { visibility: "visible", persistence: "persisted" },
          private_setting: {
            visibility: "invisible",
            persistence: "persisted",
          },
          live_setting: { visibility: "invisible", persistence: "ephemeral" },
        },
      ),
    }),
  );

  await page.emulateMedia({ colorScheme: "light" });
  await page.goto("/#/session/s1/plugins/microcrab.variables-injector");
  const expanded = page.getByTestId("expanded-plugin-page");
  const state = expanded.frameLocator("iframe");
  await expect(
    state.getByText("controlled-browser-fixture", { exact: false }),
  ).toBeVisible({ timeout: 20000 });
  await expect(
    state.getByText("invisible fixture value", { exact: false }),
  ).toHaveCount(0);
  await expect(
    state.locator('[data-key="configuration"] .op-edit'),
  ).toBeEnabled();
  await expect(state.locator(".var-card")).toHaveCount(1);
  for (const theme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: theme });
    await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 1000 });
      await expect(expanded).toBeVisible();
      if (width === 390) {
        await expect
          .poll(async () => (await expanded.boundingBox())?.width ?? 0)
          .toBeGreaterThan(300);
      }
      await expect
        .poll(() =>
          page.evaluate(
            () =>
              document.documentElement.scrollWidth <=
              document.documentElement.clientWidth,
          ),
        )
        .toBe(true);
      if (theme === "light")
        await page.screenshot({
          path: test
            .info()
            .outputPath(
              `client-plugin-governed-variables-injector-${width}.png`,
            ),
          fullPage: true,
        });
    }
  }
});
