import { expect, test, type Page } from "@playwright/test";
import { maintainedPluginBundle } from "./plugin-bundle-fixture";
import { nativeBackend, nativeSnapshot } from "./native-fixture";
import { connectHostUI } from "./host-fixture";

const managerTab = (page: Page) => page.getByRole("tab", { name: "插件管理", exact: true });
const chatTab = (page: Page) => page.getByRole("tab", { name: "对话", exact: true });
const promptTab = (page: Page) => page.getByRole("tab", { name: "提示词", exact: true });
const fixtureTab = (page: Page) => page.getByRole("tab", { name: "Component fixture", exact: true });
const managerPanel = (page: Page) => page.getByTestId("client-plugins-manager");
const plugin = (page: Page, id: string) => managerPanel(page).locator(`article[data-plugin-id="microcrab.${id}"]`);
const choose = (page: Page, id: string) => managerPanel(page).locator(`[data-plugin-nav-id="microcrab.${id}"]`).click();
const enabled = (page: Page, id: string) => plugin(page, id).getByLabel("在当前会话启用", { exact: true });
const tabSelected = (page: Page) => expect(managerTab(page)).toHaveAttribute("aria-selected", "true");
const managerOverflow = (page: Page) => managerPanel(page).evaluate((element) => [
  getComputedStyle(element).overflowY,
  ...Array.from(element.querySelectorAll(".client-plugins-nav-list, .client-plugins-detail"), (pane) => getComputedStyle(pane).overflowY),
]);
const secondSession = () => ({
  ...structuredClone(nativeSnapshot),
  session: { ...nativeSnapshot.session, id: "s2", title: "第二会话", updated_at_ms: 1 },
  messages: [],
});

for (const width of [1440, 390]) {
  test(`Conversation management keeps the transcript and draft mounted at ${width}px`, async ({ page }) => {
    page.setDefaultTimeout(7000);
    await page.setViewportSize({ width, height: 800 });
    const backend = await nativeBackend(page);
    await maintainedPluginBundle(page);
    await page.goto("/#/session/s1");
    await connectHostUI(page);
    const composer = page.getByTestId("composer").locator("textarea");
    await expect(composer).toBeEnabled();
    await composer.fill("draft survives plugin navigation");
    await composer.evaluate((element) => element.setAttribute("data-retained", "original"));
    backend.finish(Array.from({ length: 80 }, (_, index) => `Reading paragraph ${index}: preserved transcript position.`).join("\n\n"));
    const transcript = page.locator("#conversation-transcript");
    await expect.poll(() => transcript.evaluate((element) => element.scrollHeight)).toBeGreaterThan(1200);
    await transcript.hover();
    const beforeReading = await transcript.evaluate((element) => element.scrollTop);
    await page.mouse.wheel(0, -600);
    await expect(transcript).toHaveAttribute("data-following", "false");
    await expect.poll(() => transcript.evaluate((element) => element.scrollTop)).toBeCloseTo(beforeReading - 600, 0);
    // A slot may grow above the reader. Preserve the same on-screen text,
    // including its offset, even when the absolute scroll position must change.
    const reading = () => transcript.evaluate((host) => {
      const top = host.getBoundingClientRect().top;
      const line = [...host.querySelectorAll("p")].find((node) =>
        node.textContent?.startsWith("Reading paragraph ") && node.getBoundingClientRect().top >= top,
      );
      if (!line) throw new Error("missing visible reading anchor");
      const offset = line.getBoundingClientRect().top - top;
      return { text: line.textContent, offset, layout: host.scrollTop + offset, scroll: host.scrollTop };
    });
    const before = await reading();
    const subscriptions = backend.sessionSockets.length;

    if (width === 1440) {
      await expect(page.locator(".header-right-toggle-btn")).toBeVisible();
      await page.locator(".header-right-toggle-btn").click();
      await expect(page.getByTestId("client-plugin-sidebar")).toBeVisible();
      await expect(page.getByTestId("plugins-manage")).toHaveCount(0);
      await page.locator(".header-right-toggle-btn").click();
    }
    await managerTab(page).press("Enter");
    const manager = managerPanel(page);
    await expect(manager).toBeVisible();
    await expect(managerTab(page)).toBeFocused();
    await tabSelected(page);
    await expect(page.getByRole("tabpanel", { name: "插件管理", exact: true })).toContainText("插件");
    await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
    await expect(page.getByTestId("plugin-workspace-dialog")).toHaveCount(0);
    await expect(composer).toBeHidden();
    await expect(composer).toHaveAttribute("data-retained", "original");
    await expect(manager.getByRole("button", { name: "返回", exact: true })).toHaveCount(0);
    await expect(manager.getByTestId("plugins-restore-bundled")).toHaveCount(0);

    await manager.getByRole("searchbox").fill("no-such-plugin-123");
    await expect(manager.getByTestId("plugin-nav-item")).toHaveCount(1);
    await expect(manager.getByText("当前所选插件不符合筛选条件，仍保留在下方以保护设置草稿。")).toBeVisible();
    await expect(manager.getByTestId("plugin-entry")).toHaveCount(1);
    await manager.getByRole("button", { name: "清除插件搜索" }).click();
    await choose(page, "variables-injector");
    await expect(plugin(page, "variables-injector")).toBeVisible();
    await expect(plugin(page, "variables-injector").getByTestId("plugin-setting-page-card")).toHaveCount(0);
    await choose(page, "mcp-bridge");
    const settings = plugin(page, "mcp-bridge").getByTestId("plugin-setting-surface");
    await expect(settings.getByTestId("plugin-webview").contentFrame().getByTestId("mcp-settings")).toBeVisible();
    await choose(page, "fixture");
    await plugin(page, "fixture").getByRole("button", { name: "立即启用插件" }).click();
    await expect(enabled(page, "fixture")).toBeChecked();
    await expect(fixtureTab(page)).toBeAttached();
    const tabIds = await page.locator(".header-subnav-tabs [role=tab]").evaluateAll((tabs) => tabs.map((tab) => tab.id));
    expect(tabIds.slice(3, 6)).toEqual(["view-tab-prompt", "view-tab-plugin-management", "view-tab-plugin-microcrab.fixture"]);
    expect(await managerOverflow(page)).toEqual(width === 1440
      ? ["hidden", "auto", "auto"]
      : ["auto", "visible", "visible"]);
    if (width === 390) {
      const detail = manager.getByTestId("client-plugins-detail");
      await detail.hover();
      await page.mouse.wheel(0, 600);
      await expect.poll(() => manager.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
      expect(await detail.evaluate((element) => element.scrollTop)).toBe(0);
    }
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);

    await chatTab(page).press("Enter");
    await expect(chatTab(page)).toBeFocused();
    await expect(chatTab(page)).toHaveAttribute("aria-selected", "true");
    await expect(composer).toBeVisible();
    await expect(transcript).toHaveAttribute("data-following", "false");
    await expect.poll(async () => (await reading()).text).toBe(before.text);
    const after = await reading();
    expect(Math.abs(after.offset - before.offset)).toBeLessThanOrEqual(1);
    if (before.layout === after.layout) expect(after.scroll).toBeCloseTo(before.scroll, 0);
    await expect(composer).toHaveAttribute("data-retained", "original");
    await expect(composer).toHaveValue("draft survives plugin navigation");
    expect(backend.sessionSockets).toHaveLength(subscriptions);
  });
}

test("desktop Conversation management scrolls the plugin list and MCP Bridge settings independently", async ({ page }) => {
  // The compact viewport overflows both panes with the real bundled plugins.
  await page.setViewportSize({ width: 1440, height: 350 });
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1/plugins");
  await tabSelected(page);

  const manager = managerPanel(page);
  const rail = manager.getByTestId("client-plugins-rail");
  const list = rail.locator(".client-plugins-nav-list");
  const detail = manager.getByTestId("client-plugins-detail");
  const footer = rail.locator(".client-plugins-rail-footer");
  const mcp = list.locator('[data-plugin-nav-id="microcrab.mcp-bridge"]');
  await mcp.press("Enter");
  await expect(mcp).toBeFocused();
  await expect(mcp).toHaveAttribute("aria-pressed", "true");
  const webview = detail.getByTestId("plugin-webview");
  const settings = webview.contentFrame();
  await expect(settings.getByTestId("mcp-settings")).toBeVisible();
  await expect(webview).toHaveAttribute("data-fit-content", "true");
  for (const pane of [list, detail]) {
    await expect.poll(() => pane.evaluate((element) => element.scrollHeight - element.clientHeight)).toBeGreaterThan(0);
  }
  const fixedLayout = () => manager.evaluate((element) => {
    const shell = element.closest(".conversation-viewport")!;
    const header = element.querySelector(".client-plugins-rail-header")!;
    const footer = element.querySelector(".client-plugins-rail-footer")!;
    return {
      bounds: [element, shell, header, footer].map((node) => {
        const { top, bottom } = node.getBoundingClientRect();
        return [top, bottom];
      }),
      scroll: [element.scrollTop, shell.scrollTop, document.scrollingElement!.scrollTop],
    };
  });
  await expect(rail.getByRole("searchbox")).toBeInViewport();
  await expect(footer).toBeInViewport();
  const initialLayout = await fixedLayout();
  expect(initialLayout.scroll).toEqual([0, 0, 0]);

  const scrollTop = (pane: typeof list) => pane.evaluate((element) => element.scrollTop);
  const detailBefore = await scrollTop(detail);
  await list.hover();
  await page.mouse.wheel(0, 250);
  const listEnd = await list.evaluate((element) => element.scrollHeight - element.clientHeight);
  await expect.poll(() => scrollTop(list)).toBe(Math.min(250, listEnd));
  expect(await scrollTop(detail)).toBe(detailBefore);
  expect(await fixedLayout()).toEqual(initialLayout);

  const listAfter = await scrollTop(list);
  const addServer = settings.getByTestId("add-server");
  await addServer.hover();
  const framePosition = await scrollTop(detail);
  expect(framePosition).toBeGreaterThan(detailBefore);
  await page.mouse.wheel(0, -250);
  await expect.poll(() => scrollTop(detail)).toBeLessThan(framePosition);
  expect(await scrollTop(list)).toBe(listAfter);
  expect(await fixedLayout()).toEqual(initialLayout);

  await addServer.press("Enter");
  await expect(settings.getByTestId("server-id")).toBeFocused();
  expect(await scrollTop(list)).toBe(listAfter);
  expect(await fixedLayout()).toEqual(initialLayout);
});

test("direct entry, reload and history restore the manager with no enabled sidebar plugins", async ({ page }) => {
  const backend = await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1/plugins");
  await tabSelected(page);
  await choose(page, "mcp-bridge");
  await enabled(page, "mcp-bridge").click();
  await expect(enabled(page, "mcp-bridge")).not.toBeChecked();
  await choose(page, "variables-injector");
  await enabled(page, "variables-injector").click();
  await expect(enabled(page, "variables-injector")).not.toBeChecked();
  await expect(page.locator(".header-right-toggle-btn")).toHaveCount(0);
  await page.reload();
  await tabSelected(page);
  await expect(managerPanel(page)).toBeVisible();
  await choose(page, "variables-injector");
  await expect(enabled(page, "variables-injector")).not.toBeChecked();
  const subscriptions = backend.sessionSockets.length;
  await promptTab(page).click();
  await expect(promptTab(page)).toHaveAttribute("aria-selected", "true");
  await expect(page).toHaveURL(/#\/?session\/s1$/);
  await page.goBack();
  await tabSelected(page);
  await page.goForward();
  await expect(promptTab(page)).toHaveAttribute("aria-selected", "true");
  expect(backend.sessionSockets).toHaveLength(subscriptions);
});

for (const intent of ["built-in tab", "plugin tab", "browser Back", "another Session"] as const) {
  test(`dirty settings can cancel or complete leaving through ${intent}`, async ({ page }) => {
    const backend = await nativeBackend(page, { sessions: [secondSession()] });
    await maintainedPluginBundle(page);
    await page.goto("/#/session/s1");
    await managerTab(page).click();
    await choose(page, "fixture");
    await enabled(page, "fixture").click();
    await expect(enabled(page, "fixture")).toBeChecked();
    await expect(fixtureTab(page)).toBeVisible();
    const settings = plugin(page, "fixture").getByTestId("plugin-http-settings");
    const timeout = settings.getByRole("spinbutton");
    await timeout.fill("120");
    const second = page.getByTestId("session-item").filter({ hasText: "第二会话" });
    const depart = async () => {
      switch (intent) {
        case "built-in tab": return promptTab(page).click();
        case "plugin tab": return fixtureTab(page).click();
        case "browser Back": return page.goBack();
        case "another Session": return second.click();
      }
    };
    const originalSockets = backend.sessionSockets.length;
    const confirmation = settings.getByRole("alertdialog");
    await depart();
    await expect(confirmation).toBeVisible();
    await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
    await confirmation.getByRole("button", { name: "继续编辑" }).click();
    await tabSelected(page);
    await expect(timeout).toHaveValue("120");
    expect(backend.sessionSockets).toHaveLength(originalSockets);
    await depart();
    await confirmation.getByRole("button", { name: "放弃修改" }).click();
    await expect(managerPanel(page)).toHaveCount(0);
    if (intent === "another Session") {
      await expect(page).toHaveURL(/#\/?session\/s2$/);
      await expect(chatTab(page)).toHaveAttribute("aria-selected", "true");
      await expect(fixtureTab(page)).toHaveCount(0);
      await managerTab(page).click();
      await choose(page, "fixture");
      await expect(enabled(page, "fixture")).not.toBeChecked();
    } else {
      await expect(page).toHaveURL(/#\/?session\/s1$/);
      const selected = intent === "plugin tab" ? fixtureTab(page) : intent === "built-in tab" ? promptTab(page) : chatTab(page);
      await expect(selected).toHaveAttribute("aria-selected", "true");
      expect(backend.sessionSockets).toHaveLength(originalSockets);
      if (intent === "browser Back") {
        await page.goForward();
        await tabSelected(page);
        await choose(page, "fixture");
        await expect(timeout).toHaveValue("10");
      }
    }
  });
}

test("cross-Session manager deep links restore each Session's settings scope", async ({ page }) => {
  const backend = await nativeBackend(page, { sessions: [secondSession()] });
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1/plugins");
  await tabSelected(page);
  await choose(page, "fixture");
  await enabled(page, "fixture").click();
  await expect(enabled(page, "fixture")).toBeChecked();
  await page.goto("/#/session/s2/plugins");
  await expect.poll(() => backend.sessionSockets.map((socket) => socket.url())).toContainEqual(expect.stringContaining("/sessions/s2/ws"));
  await tabSelected(page);
  await choose(page, "fixture");
  await expect(enabled(page, "fixture")).not.toBeChecked();
  await page.goBack();
  await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
  await tabSelected(page);
  await choose(page, "fixture");
  await expect(enabled(page, "fixture")).toBeChecked();
});

test("cancelling multi-entry browser Back keeps the guarded entry and its history", async ({ page }) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/");
  await page.goto("/#/session/s1");
  await managerTab(page).click();
  await choose(page, "fixture");
  const settings = plugin(page, "fixture").getByTestId("plugin-http-settings");
  await settings.getByRole("spinbutton").fill("120");
  await page.evaluate(() => history.go(-2));
  await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
  await settings.getByRole("button", { name: "继续编辑" }).click();
  await tabSelected(page);
  await page.goBack();
  await settings.getByRole("button", { name: "放弃修改" }).click();
  await expect(chatTab(page)).toHaveAttribute("aria-selected", "true");
  await page.goForward();
  await tabSelected(page);
});

test("dirty settings survive filtering and guard plugin selection", async ({ page }) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1/plugins");
  await choose(page, "fixture");
  const settings = plugin(page, "fixture").getByTestId("plugin-http-settings");
  const timeout = settings.getByRole("spinbutton");
  await timeout.fill("120");
  const search = managerPanel(page).getByRole("searchbox");
  await search.fill("mcp-bridge");
  await expect(timeout).toHaveValue("120");
  await expect(plugin(page, "fixture")).toBeVisible();
  await choose(page, "mcp-bridge");
  const confirmation = settings.getByRole("alertdialog");
  await confirmation.getByRole("button", { name: "继续编辑" }).click();
  await expect(timeout).toHaveValue("120");
  await choose(page, "mcp-bridge");
  await confirmation.getByRole("button", { name: "放弃修改" }).click();
  await expect(plugin(page, "mcp-bridge")).toBeVisible();
});

test("pending settings receipt vetoes selection, tab navigation and Back", async ({ page }) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1");
  await managerTab(page).click();
  await choose(page, "fixture");
  const settings = plugin(page, "fixture").getByTestId("plugin-http-settings");
  const timeout = settings.getByRole("spinbutton");
  await timeout.fill("120");
  // Hold only the asynchronous acknowledgment for this actual preference write.
  await page.evaluate(() => {
    const put = IDBObjectStore.prototype.put;
    const complete = Object.getOwnPropertyDescriptor(IDBTransaction.prototype, "oncomplete")!;
    IDBObjectStore.prototype.put = function (value: unknown, key?: IDBValidKey) {
      const request = put.call(this, value, key);
      const preferences = value as { request_timeout_ms?: Record<string, number> };
      if (key === "preferences" && preferences.request_timeout_ms?.["microcrab.fixture"] === 120000) {
        IDBObjectStore.prototype.put = put;
        Object.defineProperty(this.transaction, "oncomplete", {
          set(callback: (event: Event) => void) {
            complete.set!.call(this, (event: Event) => {
              window.addEventListener("release-preference-receipt", () => callback.call(this, event), { once: true });
              document.documentElement.dataset.preferenceReceipt = "held";
            });
          },
        });
      }
      return request;
    };
  });
  await settings.getByRole("button", { name: "保存超时设置" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-preference-receipt", "held");
  try {
    await choose(page, "mcp-bridge");
    await expect(plugin(page, "fixture")).toBeVisible();
    await chatTab(page).click();
    await tabSelected(page);
    await page.goBack();
    await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
    await tabSelected(page);
    await expect(timeout).toBeDisabled();
    await expect(settings.getByRole("alertdialog")).toHaveCount(0);
  } finally {
    await page.evaluate(() => window.dispatchEvent(new Event("release-preference-receipt")));
  }
  await expect(settings.getByRole("status")).toBeVisible();
  await page.goBack();
  await expect(chatTab(page)).toHaveAttribute("aria-selected", "true");
});

test("expanded route return restores the manager tab", async ({ page }) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1/plugins");
  await tabSelected(page);
  await page.goto("/#/session/s1/plugins/microcrab.fixture");
  await page.getByTestId("expanded-plugin-page").getByRole("button", { name: "返回", exact: true }).click();
  await tabSelected(page);
  await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
});

test("standalone projectless Back and Forward preserve global settings", async ({ page }) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/");
  await expect(page.getByTestId("nav-dashboard").filter({ visible: true }).first()).toBeVisible();
  await page.goto("/#/plugins");
  const manager = managerPanel(page);
  await expect(manager).toBeVisible();
  await page.goBack();
  await expect(manager).toHaveCount(0);
  await page.goForward();
  await expect(manager).toBeVisible();
  await expect(manager.getByRole("searchbox")).toBeFocused();
  await choose(page, "mcp-bridge");
  await expect(enabled(page, "mcp-bridge")).toHaveCount(0);
  await expect(plugin(page, "mcp-bridge").getByTestId("plugin-webview").contentFrame().getByTestId("mcp-settings")).toBeVisible();
  await expect(page.locator(".header-right-toggle-btn")).toHaveCount(0);
});

test("Dashboard manages defaults and can open the attached Session manager", async ({ page }) => {
  await nativeBackend(page);
  await maintainedPluginBundle(page);
  await page.goto("/#/session/s1/plugins");
  await tabSelected(page);
  await choose(page, "fixture");
  await expect(enabled(page, "fixture")).not.toBeChecked();
  await page.goto("/#/dashboard/plugins");
  await expect(managerPanel(page)).toHaveAttribute("data-layout", "dashboard");
  await choose(page, "fixture");
  await expect(enabled(page, "fixture")).toHaveCount(0);
  const defaultEnabled = () => plugin(page, "fixture").getByLabel("新会话默认启用", { exact: true });
  await defaultEnabled().click();
  await expect(defaultEnabled()).toBeChecked();
  await page.getByTestId("console-session-plugins").click();
  await tabSelected(page);
  await expect(page).toHaveURL(/\/session\/s1\/plugins$/);
  await choose(page, "fixture");
  await expect(defaultEnabled()).toBeChecked();
  await expect(enabled(page, "fixture")).not.toBeChecked();
});
