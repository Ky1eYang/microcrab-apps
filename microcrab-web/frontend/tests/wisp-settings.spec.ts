import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";

test("connection tests negotiate the draft and cancel when it changes", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("microcrab.ui.locale", "en"));
  await nativeBackend(page);
  let stalled = false;
  let cancelled = false;
  const info: Buffer[] = [];
  await page.routeWebSocket(/\/probe\/(v1|v2|stall)$/, (socket) => {
    const path = new URL(socket.url()).pathname;
    const ready = Buffer.from([3, 0, 0, 0, 0, 32, 0, 0, 0]);
    if (path.endsWith("/v1")) socket.send(ready);
    if (path.endsWith("/v2")) {
      socket.send(Buffer.from([5, 0, 0, 0, 0, 2, 0]));
      socket.onMessage((frame) => {
        info.push(Buffer.from(frame));
        socket.send(ready);
      });
    }
    if (path.endsWith("/stall")) {
      stalled = true;
      socket.onClose(() => { cancelled = true; });
    }
  });
  await page.goto("/#session/s1");
  await page.locator(".user-card-btn").first().click();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("button", { name: "Backend", exact: true }).click();
  const form = dialog.getByRole("form", { name: "Plugin network" });
  const address = form.getByLabel("Wisp server URL");
  const button = form.getByRole("button", { name: "Test connection" });
  const status = form.getByRole("status", { name: "Test connection" });
  await form.getByRole("radio", { name: "Wisp v1" }).click();
  await address.fill("http://proxy.example/probe/v1");
  await button.click();
  await expect(status).toHaveText("Wisp handshake completed.");
  await form.getByRole("radio", { name: "Wisp v2" }).click();
  await button.click();
  await expect(status).toContainText("did not complete");
  await address.fill("https://proxy.example/probe/v2");
  await button.click();
  await expect(status).toHaveText("Wisp handshake completed.");
  expect(info).toEqual([Buffer.from([5, 0, 0, 0, 0, 2, 0])]);
  await address.fill("http://proxy.example/probe/stall");
  await button.click();
  await expect.poll(() => stalled).toBe(true);
  await form.getByRole("radio", { name: "Browser" }).click();
  await expect.poll(() => cancelled).toBe(true);
  await expect(status).toHaveCount(0);
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Using browser Fetch");
  expect(await page.evaluate(() => localStorage.getItem("microcrab.browser.pluginWisp"))).toBeNull();
});

test("Wisp settings validate, persist across reload, and clear without a Server write", async ({
  page,
}) => {
  await page.addInitScript(() =>
    localStorage.setItem("microcrab.ui.locale", "en"),
  );
  await nativeBackend(page);
  const proxyWrites: string[] = [];
  page.on("request", (request) => {
    if (
      request.url().includes("/api/") &&
      request.postData()?.includes("proxy.example")
    ) {
      proxyWrites.push(request.method());
    }
  });

  async function openProxySettings() {
    await page.locator(".user-card-btn").first().click();
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Settings" });
    await dialog.getByRole("button", { name: "Backend", exact: true }).click();
    return dialog.getByRole("form", { name: "Plugin network" });
  }

  await page.goto("/#session/s1");
  let form = await openProxySettings();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Using browser Fetch");
  await expect(form.getByRole("radio", { name: "Browser" })).toBeChecked();
  await expect(form.getByLabel("Wisp server URL")).toHaveCount(0);
  await form.getByRole("radio", { name: "Wisp v2" }).click();
  const address = form.getByLabel("Wisp server URL");
  await address.fill("https://proxy.example/wisp/?invalid=1");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(address).toHaveAttribute("aria-invalid", "true");

  await address.fill("https://proxy.example/wisp/");
  const versions = form.getByRole("radiogroup", { name: "Plugin network transport" });
  const v2 = versions.getByRole("radio", { name: "Wisp v2" });
  const v1 = versions.getByRole("radio", { name: "Wisp v1" });
  await expect(v2).toBeChecked();
  await expect(v2).toHaveAttribute("tabindex", "0");
  await expect(v1).toHaveAttribute("tabindex", "-1");
  await v2.press("ArrowLeft");
  await expect(v1).toBeFocused();
  await expect(v1).toBeChecked();
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Wisp v1 configured");

  await page.reload();
  form = await openProxySettings();
  await expect(form.getByLabel("Wisp server URL")).toHaveValue(
    "wss://proxy.example/wisp/",
  );
  await expect(form.getByRole("radio", { name: "Wisp v1" })).toBeChecked();
  await form.getByRole("radio", { name: "Browser" }).click();
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Using browser Fetch");
  expect(
    await page.evaluate(() =>
      localStorage.getItem("microcrab.browser.pluginWisp"),
    ),
  ).toBeNull();
  expect(proxyWrites).toEqual([]);
});

test("Wisp v2 session credentials scope by endpoint, enforce 255 UTF-8 bytes, and clear cleanly", async ({
  page,
}) => {
  await page.addInitScript(() =>
    localStorage.setItem("microcrab.ui.locale", "en"),
  );
  await nativeBackend(page);
  const proxyWrites: string[] = [];
  page.on("request", (request) => {
    const post = request.postData() ?? "";
    if (
      request.url().includes("/api/") &&
      (post.includes("proxy") || post.includes("alice") || post.includes("secret-pass"))
    ) {
      proxyWrites.push(request.method());
    }
  });

  async function openProxySettings() {
    await page.locator(".user-card-btn").first().click();
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Settings" });
    await dialog.getByRole("button", { name: "Backend", exact: true }).click();
    return dialog.getByRole("form", { name: "Plugin network" });
  }

  await page.goto("/#session/s1");
  let form = await openProxySettings();
  await expect(form.getByRole("radio", { name: "Browser" })).toBeChecked();
  await expect(form.getByLabel("Wisp server URL")).toHaveCount(0);
  await form.getByRole("radio", { name: "Wisp v2" }).click();
  const address = form.getByLabel("Wisp server URL");
  const username = form.getByLabel("Username (optional)");
  const password = form.getByLabel("Password");

  await address.fill("wss://proxy-a.example/wisp/");
  await username.fill("alice");
  await password.fill("secret-pass");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText(
    "Wisp v2 configured (session credentials active)",
  );

  const storageAfterSave = await page.evaluate(() => ({
    local: localStorage.getItem("microcrab.browser.pluginWisp"),
    session: sessionStorage.getItem("microcrab.browser.pluginWispAuth"),
  }));
  expect(storageAfterSave.local).toBe(
    JSON.stringify({ endpoint: "wss://proxy-a.example/wisp/", version: "2" }),
  );
  expect(storageAfterSave.session).toBe(
    JSON.stringify({
      endpoint: "wss://proxy-a.example/wisp/",
      username: "alice",
      password: "secret-pass",
    }),
  );

  await page.reload();
  form = await openProxySettings();
  await expect(form.getByLabel("Username (optional)")).toHaveValue("alice");
  await expect(form.getByLabel("Password")).toHaveValue("secret-pass");

  // Changing the endpoint clears preloaded credentials from another proxy.
  await form.getByLabel("Wisp server URL").fill("wss://proxy-b.example/wisp/");
  await expect(form.getByLabel("Username (optional)")).toHaveValue("");
  await expect(form.getByLabel("Password")).toHaveValue("");

  // Password without username fails validation.
  await form.getByLabel("Password").fill("only-password");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("alert")).toBeVisible();

  // 256 UTF-8 bytes fails, while 255 UTF-8 bytes succeeds.
  await form.getByLabel("Username (optional)").fill("ä".repeat(128));
  await form.getByLabel("Password").fill("secret-b");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("alert")).toBeVisible();

  const maxUser = `${"é".repeat(127)}a`;
  await form.getByLabel("Username (optional)").fill(maxUser);
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText(
    "Wisp v2 configured (session credentials active)",
  );

  // A failed credential removal must leave the active transport and credentials together.
  await form.getByRole("radio", { name: "Browser" }).click();
  await page.evaluate(() => {
    const removeItem = Storage.prototype.removeItem;
    Storage.prototype.removeItem = function (key) {
      if (this === sessionStorage && key === "microcrab.browser.pluginWispAuth") {
        Storage.prototype.removeItem = removeItem;
        throw new Error("Session storage unavailable");
      }
      removeItem.call(this, key);
    };
  });
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("alert")).toBeVisible();
  await expect(form.getByRole("status", { name: "Active transport" })).toContainText("session credentials active");
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem("microcrab.browser.pluginWisp")!))).toEqual({
    endpoint: "wss://proxy-b.example/wisp/", version: "2",
  });
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Using browser Fetch");
  expect(await page.evaluate(() => sessionStorage.getItem("microcrab.browser.pluginWispAuth"))).toBeNull();

  // Switching to v1 clears session credentials.
  await form.getByRole("radio", { name: "Wisp v2" }).click();
  await form.getByLabel("Wisp server URL").fill("wss://proxy-a.example/wisp/");
  await form.getByLabel("Username (optional)").fill("alice");
  await form.getByLabel("Password").fill("secret-pass");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await form
    .getByRole("radiogroup", { name: "Plugin network transport" })
    .getByRole("radio", { name: "Wisp v1" })
    .click();
  await expect(form.getByLabel("Username (optional)")).toHaveCount(0);
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Wisp v1 configured");
  expect(
    await page.evaluate(() =>
      sessionStorage.getItem("microcrab.browser.pluginWispAuth"),
    ),
  ).toBeNull();

  await form.getByRole("radio", { name: "Browser" }).click();
  await form.getByRole("button", { name: "Save", exact: true }).click();
  await expect(form.getByRole("status", { name: "Active transport" })).toHaveText("Using browser Fetch");
  expect(proxyWrites).toEqual([]);
});
