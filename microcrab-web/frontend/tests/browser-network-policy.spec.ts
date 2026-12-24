import { test, expect } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

test("retired browser origin editor is absent from settings and legacy preference bytes stay inert", async ({
  page,
}) => {
  await nativeBackend(page, { owner: "network-settings-owner" });
  await page.addInitScript(() => {
    localStorage.setItem(
      `microcrab.browser-host-network.v1:${JSON.stringify([`${location.origin}/`, "network-settings-owner"])}`,
      "[]",
    );
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Test User", exact: true }).click();
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await expect(page.locator("#browser-host-origins")).toHaveCount(0);
  const stored = await page.evaluate(() =>
    localStorage.getItem(
      `microcrab.browser-host-network.v1:${JSON.stringify([`${location.origin}/`, "network-settings-owner"])}`,
    ),
  );
  expect(stored).toBe("[]");
  await page.getByTestId("settings-open-sandbox-storage").click();
  const sandbox = page.getByTestId("browser-sandbox-settings");
  await expect(sandbox).toBeVisible();
  await expect(sandbox.getByRole("button", { name: "导出工作区 ZIP" })).toBeVisible();
  await sandbox.getByRole("button", { name: "清空工作区" }).click();
  await expect(sandbox.getByRole("alertdialog")).toBeVisible();
  await sandbox.getByRole("button", { name: "取消" }).click();
  await expect(sandbox.getByRole("alertdialog")).toHaveCount(0);
});

test("storage tab exposes overview, workspace file management (read-only preview), python env and cache tabs", async ({
  page,
}) => {
  await nativeBackend(page, { owner: "storage-tabs-owner" });
  await page.goto("/");
  await page.getByRole("button", { name: "Test User", exact: true }).click();
  await page.getByRole("button", { name: "设置", exact: true }).click();
  await page.getByRole("button", { name: "数据与存储", exact: true }).click();

  await expect(page.getByTestId("storage-subtabs")).toBeVisible();
  await expect(page.getByTestId("browser-sandbox-settings")).toBeVisible();

  await page.getByTestId("storage-subtab-workspace").click();
  const ws = page.getByTestId("browser-sandbox-workspace");
  await expect(ws).toBeVisible();
  await ws.getByTestId("sandbox-workspace-file-input").setInputFiles({
    name: "hello.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("hello sandbox\n", "utf8"),
  });
  const list = ws.getByTestId("sandbox-workspace-list");
  await expect(list).toContainText("hello.txt");

  await list.getByRole("button", { name: "查看" }).click();
  const preview = ws.getByTestId("sandbox-workspace-preview");
  await expect(preview).toBeVisible();
  await expect(preview).toContainText("hello sandbox");
  await expect(preview.locator("textarea, input, [contenteditable]")).toHaveCount(0);

  const [dl] = await Promise.all([
    page.waitForEvent("download"),
    preview.getByRole("button", { name: "下载" }).click(),
  ]);
  expect(dl.suggestedFilename()).toBe("hello.txt");

  await list.getByRole("button", { name: "删除" }).click();
  await ws.getByRole("alertdialog").getByRole("button", { name: "确认清理" }).click();
  await expect(ws.getByTestId("sandbox-workspace-preview")).toHaveCount(0);
  await expect(ws).toContainText("当前工作区为空");

  await page.getByTestId("storage-subtab-python").click();
  await expect(page.getByTestId("browser-sandbox-python")).toBeVisible();
  await expect(page.getByTestId("browser-sandbox-python")).toContainText("尚未安装额外持久化 Python 依赖包");

  await page.getByTestId("storage-subtab-cache").click();
  await expect(page.getByTestId("settings-clear-ssh-cache")).toBeVisible();
  await expect(page.getByTestId("settings-clear-localstorage")).toBeVisible();
  const coreBtn = page.getByTestId("settings-goto-overview-microcrab.browser-host.shared.v1");
  await expect(coreBtn).toBeVisible();
  await expect(page.getByTestId("settings-clear-idb-microcrab.browser-host.shared.v1")).toHaveCount(0);
});
