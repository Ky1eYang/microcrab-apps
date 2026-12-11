import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

test("Home shows the recent Session section even when both scopes are empty", async ({ page }) => {
  await nativeBackend(page);
  await page.route("**/api/v1/sessions", (route) =>
    route.fulfill({ json: { unavailable: [], complete: true, items: [] } }),
  );
  await page.goto("/");
  const section = page.getByTestId("recent-sessions");
  await expect(section.getByTestId("recent-sessions-empty")).toBeVisible();
  await section.getByTestId("recent-scope-all").click();
  await expect(section).toHaveAttribute("data-scope", "all");
  await expect(section.getByTestId("recent-sessions-empty")).toBeVisible();
  await expect(section.getByTestId("recent-view-all")).toHaveCount(0);
});
