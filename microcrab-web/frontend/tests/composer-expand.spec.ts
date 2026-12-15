import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

test("in-session expansion changes the input height and preserves the draft", async ({ page }) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  const input = page.locator(".home-composer-textarea");
  const button = page.locator(".composer-expand-btn");
  await input.fill("Retain this draft");
  await expect(button).toHaveAttribute("aria-pressed", "false");
  const height = () => input.evaluate((element) => element.getBoundingClientRect().height);
  const before = await height();
  await button.click();
  await expect(button).toHaveAttribute("aria-pressed", "true");
  await expect.poll(height).toBeGreaterThan(before);
  await expect(input).toHaveValue("Retain this draft");
  await button.click();
  await expect(button).toHaveAttribute("aria-pressed", "false");
  await expect.poll(height).toBe(before);
  await page.goto("/");
  await expect(input).toBeVisible();
  await expect(button).toHaveCount(0);
});
