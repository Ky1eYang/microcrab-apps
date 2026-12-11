import { expect, test } from "@playwright/test";
import { connectHostUI } from "./host-fixture";
import { nativeBackend, nativeSnapshot } from "./native-fixture";

const PNG_1X1 = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
  "base64",
);

async function attachSampleImage(page: import("@playwright/test").Page) {
  const composer = page.getByTestId("composer").locator("textarea");
  await expect(composer).toBeEnabled();
  await composer.evaluate((element, bytes) => {
    const data = new DataTransfer();
    data.items.add(
      new File([new Uint8Array(bytes)], "clip.png", { type: "image/png" }),
    );
    element.dispatchEvent(
      new ClipboardEvent("paste", {
        clipboardData: data,
        bubbles: true,
        cancelable: true,
      }),
    );
  }, Array.from(PNG_1X1));
  await expect(page.getByTestId("composer-images")).toBeVisible();
}

test("messageImageUrl accepts shifted part indices while enforcing session, message, and numeric suffix", async ({
  page,
}) => {
  await nativeBackend(page);
  await page.goto("/#session/s1");
  const checks = await page.evaluate(async () => {
    const mod = await import("/src/client/images.ts");
    const base = location.origin;
    return {
      shiftedOk: mod.messageImageUrl(
        { type: "url", url: "/api/v1/sessions/s1/images/m1/1" },
        "s1",
        "m1",
        0,
        base,
      ),
      wrongSession: mod.messageImageUrl(
        { type: "url", url: "/api/v1/sessions/s2/images/m1/0" },
        "s1",
        "m1",
        0,
        base,
      ),
      wrongMessage: mod.messageImageUrl(
        { type: "url", url: "/api/v1/sessions/s1/images/m2/0" },
        "s1",
        "m1",
        0,
        base,
      ),
      smallerIndex: mod.messageImageUrl(
        { type: "url", url: "/api/v1/sessions/s1/images/m1/0" },
        "s1",
        "m1",
        1,
        base,
      ),
      nonNumeric: mod.messageImageUrl(
        { type: "url", url: "/api/v1/sessions/s1/images/m1/bad" },
        "s1",
        "m1",
        0,
        base,
      ),
    };
  });
  expect(checks.shiftedOk).toMatch(/\/api\/v1\/sessions\/s1\/images\/m1\/1$/);
  expect(checks.wrongSession).toBeUndefined();
  expect(checks.wrongMessage).toBeUndefined();
  expect(checks.smallerIndex).toBeUndefined();
  expect(checks.nonNumeric).toBeUndefined();
});

test("image thumbnail survives initial 404 after composer clears, retries on re-subscription, and revokes blob on HTTP 200", async ({
  page,
}) => {
  let imageMode: "404" | "200" = "404";
  const imageRequests: { url: string; status: number }[] = [];

  const backend = await nativeBackend(page, { images: true });

  await page.route("**/api/v1/sessions/*/attachments", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        attachment_id: "att-1",
        media_type: "image/png",
        bytes: PNG_1X1.byteLength,
        width: 1,
        height: 1,
      }),
    });
  });

  await page.route("**/api/v1/sessions/*/images/*/*", async (route) => {
    const url = route.request().url();
    if (imageMode === "404") {
      imageRequests.push({ url, status: 404 });
      await route.fulfill({
        status: 404,
        contentType: "application/json",
        body: JSON.stringify({
          error: { code: "not_found", message: "Session unavailable" },
        }),
      });
      return;
    }
    imageRequests.push({ url, status: 200 });
    await route.fulfill({
      status: 200,
      contentType: "image/png",
      body: PNG_1X1,
    });
  });

  await page.addInitScript(() => {
    (window as any).__revokedUrls = [];
    const orig = URL.revokeObjectURL.bind(URL);
    URL.revokeObjectURL = (url: string) => {
      (window as any).__revokedUrls.push(url);
      orig(url);
    };
  });

  Object.assign(backend.snapshot(), {
    ...structuredClone(nativeSnapshot),
    messages: [],
    operations: [],
  });

  await page.goto("/#session/s1");
  await connectHostUI(page);

  await attachSampleImage(page);
  await page.getByTitle("发送 (Enter)", { exact: true }).click();
  await expect(page.getByTestId("composer-images")).toHaveCount(0);

  const queueCmd = backend.commands.find((c) => c.method === "turn.queue");
  expect(queueCmd).toBeTruthy();
  const opId = String((queueCmd!.params as { operation_id?: string }).operation_id);

  // Publish canonical user message (text removed/shifted so image URL ends in /1 at part 0)
  const snap = backend.snapshot();
  snap.session.revision++;
  snap.messages.push({
    id: "m-live-1",
    role: "user",
    submission_operation_id: opId,
    text: "",
    parts: [
      {
        type: "image",
        media_type: "image/png",
        source: {
          type: "url",
          url: "/api/v1/sessions/s1/images/m-live-1/1",
        },
      },
    ],
    tool_calls: [],
  });
  backend.publish(snap);

  await expect.poll(() => imageRequests.length).toBe(1);
  expect(imageRequests[0].status).toBe(404);

  const img = page.getByTestId("conversation-images").locator("img").first();
  await expect(img).toBeVisible();
  const fallbackSrc = await img.getAttribute("src");
  expect(fallbackSrc).toMatch(/^blob:/);
  await expect(page.getByTestId("image-unavailable")).toHaveCount(0);

  // Switch image server to 200 and re-subscribe session socket without reload
  imageMode = "200";
  await backend.sessionSockets.at(-1)!.close();
  await expect.poll(() => imageRequests.length).toBeGreaterThanOrEqual(2);
  await expect(img).toHaveAttribute(
    "src",
    new RegExp("/api/v1/sessions/s1/images/m-live-1/1$"),
  );
  await expect
    .poll(() => page.evaluate(() => (window as any).__revokedUrls as string[]))
    .toContain(fallbackSrc);
});

test("rejected send retains usable composer draft while fresh reload loads canonical image directly", async ({
  page,
}) => {
  const backend = await nativeBackend(page, {
    images: true,
    submitError: { code: "host_unavailable", message: "Host rejected input" },
  });

  await page.route("**/api/v1/sessions/*/attachments", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        attachment_id: "att-2",
        media_type: "image/png",
        bytes: PNG_1X1.byteLength,
        width: 1,
        height: 1,
      }),
    });
  });

  await page.route("**/api/v1/sessions/*/images/*/*", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "image/png",
      body: PNG_1X1,
    });
  });

  Object.assign(backend.snapshot(), {
    ...structuredClone(nativeSnapshot),
    messages: [
      {
        id: "m-hist-1",
        role: "user",
        text: "历史带图",
        parts: [
          {
            type: "image",
            media_type: "image/png",
            source: {
              type: "url",
              url: "/api/v1/sessions/s1/images/m-hist-1/0",
            },
          },
        ],
        tool_calls: [],
      },
    ],
    operations: [],
  });

  await page.goto("/#session/s1");
  await connectHostUI(page);

  // Fresh tab historical canonical image loads normally without local fallback
  const histImg = page.getByTestId("conversation-images").locator("img").first();
  await expect(histImg).toHaveAttribute(
    "src",
    new RegExp("/api/v1/sessions/s1/images/m-hist-1/0$"),
  );

  // Rejected send preserves draft image in composer and removes optimistic message
  await attachSampleImage(page);
  await page.getByTitle("发送 (Enter)", { exact: true }).click();
  await expect(page.locator('.toast-container[data-kind="error"]')).toContainText(
    "Host rejected input",
  );
  await expect(page.getByTestId("composer-images")).toBeVisible();
  await expect(page.getByTestId("conversation-images")).toHaveCount(1);
});
