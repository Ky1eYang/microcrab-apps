import { selectSidebarPlugin } from "./plugin-sidebar-selection";
import { expect, test, type Page } from "@playwright/test";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { packagedPlugin } from "./packaged-plugin";
import { nativeBackend } from "./native-fixture";
import { stateInspection } from "./state-inspection-fixture";

const injectorId = "microcrab.variables-injector";

async function openSidebar(page: Page) {
  await page.goto("/#/session/s1");
  const sidebar = page.getByTestId("client-plugin-sidebar");
  if (!(await sidebar.isVisible()))
    await page.locator(".header-right-toggle-btn").click();
  await selectSidebarPlugin(sidebar, "Variables Injector");
  const webview = sidebar.getByTestId("plugin-webview");
  await expect(webview).toHaveAttribute("data-status", "ready");
  return webview;
}

async function setup(page: Page) {
  await nativeBackend(page, { selectProject: false });
  let reads = 0;
  await page.route("**/api/v1/sessions/s1/state/inspection", (route) => {
    reads++;
    return route.fulfill({
      json: stateInspection(
        { owned: { before: true } },
        { owned: { visibility: "visible", persistence: "persisted" } },
      ),
    });
  });
  await page.addInitScript(() => {
    if (window === window.top)
      localStorage.setItem("microcrab.ui.theme", "dark");
  });
  return () => reads;
}

test("assembled Variables Injector follows the packaged host theme and retains its editor on a live switch", async ({
  page,
}, info) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await setup(page);
  const { index, plugin } = await packagedPlugin(page, injectorId);
  expect(plugin.default_enabled).toBe(true);
  expect(index.plugins.map((entry) => entry.id)).not.toContain(
    "microcrab.state-viewer",
  );
  const webview = await openSidebar(page);
  const frame = webview.contentFrame();
  await expect(frame.locator("html")).toHaveAttribute("data-theme", "dark");
  const hostBackground = await page
    .locator("html")
    .evaluate((root) => getComputedStyle(root).getPropertyValue("--bg").trim());
  await expect(frame.locator("body")).toHaveCSS(
    "background-color",
    "rgb(9, 9, 11)",
  );
  expect(hostBackground).toBe("#09090b");
  await expect(frame.locator(".var-card")).toContainText("owned");
  await page.screenshot({
    path: info.outputPath("packaged-variables-injector-dark.png"),
    fullPage: true,
  });
  await frame.locator(".op-edit").click();
  await frame.locator("#modal-val").fill('{"unsaved":true}');
  const documentSource = await webview.getAttribute("srcdoc");
  await page.evaluate(() => (document.documentElement.dataset.theme = "light"));
  await expect(frame.locator("html")).toHaveAttribute("data-theme", "light");
  await expect(frame.locator("body")).toHaveCSS(
    "background-color",
    "rgb(246, 244, 238)",
  );
  await expect(frame.locator("#modal-val")).toHaveValue('{"unsaved":true}');
  expect(await webview.getAttribute("srcdoc")).toBe(documentSource);
  await page.screenshot({
    path: info.outputPath("packaged-variables-injector-light.png"),
    fullPage: true,
  });
  expect(errors).toEqual([]);
});

test("assembled exact predecessor upgrades without resetting choices and manager never inspects State", async ({
  page,
}) => {
  const reads = await setup(page);
  const {
    index,
    plugin: current,
    directory,
  } = await packagedPlugin(page, "microcrab.mcp-bridge");
  // Use a real, verified predecessor from the assembled index. Only the
  // current artifact is copied to Vite public during ordinary test setup.
  const previous = current.supersedes?.[0];
  if (!previous) throw new Error("MCP Bridge has no packaged predecessor");
  expect(previous).toMatch(/^[a-f0-9]{64}$/);
  const file = [current.id, previous, "plugin.wasm"].join("/");
  const packaged = resolve(directory, file);
  const previousBytes = readFileSync(
    existsSync(packaged)
      ? packaged
      : resolve(import.meta.dirname, "../../../../public/plugins", file),
  );
  expect(createHash("sha256").update(previousBytes).digest("hex")).toBe(
    previous,
  );
  await page.route("**/plugins/" + file, (route) =>
    route.fulfill({ body: previousBytes, contentType: "application/wasm" }),
  );
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({
      json: {
        ...index,
        plugins: index.plugins.map((plugin) =>
          plugin.id === current.id
            ? {
                ...plugin,
                sha256: previous,
                supersedes: [],
                file: `${plugin.id}/${previous}/plugin.wasm`,
              }
            : plugin,
        ),
      },
    }),
  );
  await page.goto("/#/session/s1/plugins");
  const manager = page.getByTestId("client-plugins-manager");
  await manager.locator(`[data-plugin-nav-id="${current.id}"]`).click();
  const bridge = manager.locator(`article[data-plugin-id="${current.id}"]`);
  await expect(bridge).toHaveAttribute("data-status", "ready");
  await expect(bridge.locator(".client-plugin-hash-value")).toHaveText(
    previous.slice(0, 16) + "…",
  );
  await bridge.getByLabel("优先级", { exact: true }).fill("7");
  await expect(manager).toHaveAttribute("aria-busy", "false");
  // Pin this Session's explicit choice before changing the default for new choices.
  await bridge.getByLabel("在当前会话启用", { exact: true }).click();
  await expect(
    bridge.getByLabel("在当前会话启用", { exact: true }),
  ).not.toBeChecked();
  await expect(manager).toHaveAttribute("aria-busy", "false");
  await bridge.getByLabel("在当前会话启用", { exact: true }).click();
  await expect(
    bridge.getByLabel("在当前会话启用", { exact: true }),
  ).toBeChecked();
  await expect(manager).toHaveAttribute("aria-busy", "false");
  await bridge.getByLabel("新会话默认启用", { exact: true }).click();
  await expect(
    bridge.getByLabel("新会话默认启用", { exact: true }),
  ).not.toBeChecked();
  await expect(manager).toHaveAttribute("aria-busy", "false");
  await expect(
    bridge.getByLabel("在当前会话启用", { exact: true }),
  ).toBeChecked();
  await page.unroute("**/plugins/current.json");
  await page.reload();
  await manager.locator(`[data-plugin-nav-id="${current.id}"]`).click();
  await expect(bridge).toHaveAttribute("data-status", "ready");
  await expect(bridge.locator(".client-plugin-hash-value")).toHaveText(
    current.sha256.slice(0, 16) + "…",
  );
  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (value: string) => {
          (window as any).copiedChecksum = value;
        },
      },
    });
  });
  await bridge.locator(".client-plugin-sha256").getByRole("button").click();
  await expect
    .poll(() => page.evaluate(() => (window as any).copiedChecksum))
    .toBe(current.sha256);
  await expect(bridge.getByLabel("优先级", { exact: true })).toHaveValue("7");
  await expect(
    bridge.getByLabel("新会话默认启用", { exact: true }),
  ).not.toBeChecked();
  await expect(
    bridge.getByLabel("在当前会话启用", { exact: true }),
  ).toBeChecked();
  await expect(
    bridge
      .getByTestId("plugin-webview")
      .contentFrame()
      .getByTestId("mcp-settings"),
  ).toBeVisible();
  await expect(manager.getByTestId("plugins-restore-bundled")).toHaveCount(0);
  await expect(
    bridge.getByRole("button", { name: "展开", exact: true }),
  ).toHaveCount(0);
  expect(reads()).toBe(0);
  await expect(bridge.locator(".client-plugin-import-list")).toContainText(
    "resources",
  );
  await expect(bridge.locator(".client-plugin-import-list")).toContainText(
    "net",
  );
});
