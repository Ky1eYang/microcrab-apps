import type { Page } from "@playwright/test";

/** Keep admission and receipt tests independent of locally staged plugin startup. */
export function emptyPluginInventory(page: Page) {
  return page.route("**/plugins/current.json", (route) =>
    route.fulfill({ json: { version: 1, plugins: [] } }),
  );
}
