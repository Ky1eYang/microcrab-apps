import { expect, type Page } from "@playwright/test";

export async function clickRailBackdrop(page: Page) {
  const backdrop = page.getByTestId("rail-drawer-backdrop");
  await expect(backdrop).toBeVisible();
  const drawer = await page.getByTestId("session-rail").boundingBox();
  const bounds = await backdrop.boundingBox();
  if (!drawer || !bounds) throw Error("Missing drawer or backdrop bounds");
  // The root's stable scrollbar gutter is outside the clickable area.
  const start = drawer.x + drawer.width - bounds.x;
  expect(start).toBeLessThan(bounds.width);
  await backdrop.click({
    position: { x: (start + bounds.width) / 2, y: bounds.height / 2 },
  });
}
