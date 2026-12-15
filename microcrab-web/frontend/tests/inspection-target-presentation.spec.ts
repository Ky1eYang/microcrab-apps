import { selectSidebarPlugin } from "./plugin-sidebar-selection";
import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { stateInspection } from "./state-inspection-fixture";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";

for (const width of [1440, 390]) {
  for (const theme of ["light", "dark"]) {
    test(`Variable editor remains unobscured with readable ${theme} values at ${width}`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 1000 });
      await nativeBackend(page);
      await maintainedPluginBundle(page);
      await page.addInitScript(
        (theme) => localStorage.setItem("microcrab.ui.theme", theme),
        theme,
      );
      const values = {
        session: { epoch: 3, turn: 12, round: 2 },
        mode: "execute",
        enabled: true,
        optional: null,
        model: "structured-state-example",
        limits: { max_processes: 16, output_bytes: 262144 },
        ...Object.fromEntries(
          Array.from({ length: 32 }, (_, index) => [
            `setting_${index + 1}`,
            {
              label: `Session setting ${index + 1}`,
              value: index,
              enabled: index % 2 === 0,
            },
          ]),
        ),
      };
      await page.route("**/api/v1/sessions/s1/state/inspection", (route) =>
        route.fulfill({
          json: stateInspection(
            values,
            Object.fromEntries(
              Object.keys(values).map((key) => [
                key,
                {
                  owner: "client",
                  visibility: "visible",
                  persistence: "persisted",
                },
              ]),
            ),
          ),
        }),
      );
      await page.goto("/#/session/s1");
      await page.locator(".header-right-toggle-btn").click();
      const rail = page.getByRole("complementary", { name: "Plugins" });
      await selectSidebarPlugin(
        rail.getByTestId("client-plugin-sidebar"),
        "Variables Injector",
      );
      const sidebar = rail.getByTestId("plugin-webview").contentFrame();
      await expect(
        sidebar.locator('[data-key="mode"] .val-preview'),
      ).toHaveText("execute");
      await expect(
        page
          .getByTestId("session-plugin-tab")
          .filter({ hasText: "Variables Injector" }),
      ).toHaveCount(0);
      await rail.getByTestId("plugin-expand").click();
      const injector = page
        .getByTestId("expanded-plugin-page")
        .getByTestId("plugin-webview")
        .contentFrame();
      await expect(injector.locator("html")).toHaveAttribute(
        "data-theme",
        theme,
      );
      const preview = injector.locator('[data-key="session"] .val-preview');
      await expect(preview).toContainText('"turn": 12');
      const colors = await preview.evaluate((node) => {
        const style = getComputedStyle(node);
        return {
          foreground: style.color,
          backgrounds: [
            style.getPropertyValue("--microcrab-surface"),
            style.getPropertyValue("--microcrab-bg"),
          ],
        };
      });
      const rgb = (color: string) =>
        color.startsWith("#")
          ? color
              .trim()
              .slice(1)
              .match(/../g)!
              .map((value) => parseInt(value, 16))
          : color
              .match(/[\d.]+/g)!
              .map(Number)
              .slice(0, 3);
      const luminance = (color: string) =>
        rgb(color)
          .map((value) => {
            const c = value / 255;
            return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
          })
          .reduce(
            (sum, value, index) =>
              sum + value * [0.2126, 0.7152, 0.0722][index],
            0,
          );
      for (const background of colors.backgrounds) {
        const a = luminance(colors.foreground),
          b = luminance(background.trim());
        expect(
          (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05),
        ).toBeGreaterThanOrEqual(4.5);
      }
      const last = injector.locator('[data-key="setting_32"] .val-preview');
      await last.scrollIntoViewIfNeeded();
      await expect(last).toBeInViewport();
      await expect(injector.getByRole("searchbox")).toBeInViewport();
      expect(
        await injector
          .locator("html")
          .evaluate((node) => node.scrollWidth <= node.clientWidth),
      ).toBe(true);
      await injector.locator("#btn-new").click();
      await expect(injector.locator("#modal-val")).toBeInViewport();
      await expect(injector.locator("#modal-save")).toBeInViewport();
      await injector.locator("#modal-cancel").click();
      await expect(last).toBeInViewport();
    });
  }
}
