import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

for (const width of [1440, 390]) {
  test(`removed bundled Injector stays removed until explicit import at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await nativeBackend(page);
    const index = await maintainedPluginBundle(page);
    const record = index.plugins.find(
      (entry) => entry.id === "microcrab.variables-injector",
    )!;
    let reads = 0;
    await page.route("**/api/v1/sessions/s1/state/inspection", (route) => {
      reads++;
      return route.fulfill({ status: 403 });
    });
    await page.goto("/#/session/s1/plugins");
    const manager = page.getByTestId("client-plugins-manager");
    const injector = manager.locator(
      'article[data-plugin-id="microcrab.variables-injector"]',
    );
    await manager
      .locator('[data-plugin-nav-id="microcrab.variables-injector"]')
      .click();
    await expect(injector).toBeVisible();
    const bytes = await page.evaluate(
      async (file) =>
        Array.from(
          new Uint8Array(await (await fetch(`/plugins/${file}`)).arrayBuffer()),
        ),
      record.file,
    );
    await injector.getByRole("button", { name: "移除", exact: true }).click();
    await expect(injector).toHaveCount(0);
    await expect(manager).toHaveAttribute("aria-busy", "false");
    await page.reload();
    await expect(manager).toBeVisible();
    await expect(manager.getByTestId("plugins-restore-bundled")).toHaveCount(0);
    await expect(
      manager.locator('[data-plugin-nav-id="microcrab.variables-injector"]'),
    ).toHaveCount(0);
    await expect(manager).toHaveAttribute("aria-busy", "false");
    const upload = manager.getByTestId("plugin-upload");
    await expect(upload).toBeEnabled();
    await upload.setInputFiles({
      name: "variables-injector.wasm",
      mimeType: "application/wasm",
      buffer: Buffer.from(bytes),
    });
    await expect(manager).toHaveAttribute("aria-busy", "false");
    await manager
      .locator('[data-plugin-nav-id="microcrab.variables-injector"]')
      .click();
    await expect(injector).toHaveAttribute("data-status", "disabled");
    await injector.getByLabel("在当前会话启用").click();
    await expect(injector.getByLabel("在当前会话启用")).toBeChecked();
    await expect(injector).toHaveAttribute("data-status", "ready");
    await expect(
      injector.getByRole("button", { name: "展开", exact: true }),
    ).toHaveCount(0);
    await injector.getByLabel("在当前会话启用").click();
    await expect(injector.getByLabel("在当前会话启用")).not.toBeChecked();
    await expect(manager).toHaveAttribute("aria-busy", "false");
    await page.reload();
    await manager
      .locator('[data-plugin-nav-id="microcrab.variables-injector"]')
      .click();
    await expect(injector).toHaveAttribute("data-status", "disabled");
    await expect(injector.getByLabel("在当前会话启用")).not.toBeChecked();
    expect(reads).toBe(0);
    expect(
      await page.evaluate(
        () =>
          document.documentElement.scrollWidth <=
          document.documentElement.clientWidth,
      ),
    ).toBe(true);
  });
}
