import { expect, test, type Page } from "@playwright/test";
import { connectHostUI } from "./host-fixture";
import { nativeBackend } from "./native-fixture";

async function mountComposer(page: Page) {
  const backend = await nativeBackend(page);
  await page.route("**/plugins/current.json", (route) =>
    route.fulfill({ json: { version: 1, plugins: [] } }),
  );
  await page.goto("/#session/s1");
  await connectHostUI(page);
  const composer = page.getByTestId("composer").locator("textarea");
  const cdp = await page.context().newCDPSession(page);
  return {
    composer,
    preedit: (text: string) =>
      cdp.send("Input.imeSetComposition", {
        text,
        selectionStart: text.length,
        selectionEnd: text.length,
      }),
    insert: (text: string) => cdp.send("Input.insertText", { text }),
    sentText: () =>
      backend.commands
        .filter((command) => command.method === "turn.queue")
        .map((command) => command.params.input.parts[0].text),
  };
}

test("Chromium IME commits full-width text once and preserves later identical input", async ({
  page,
  browserName,
}) => {
  test.skip(browserName !== "chromium", "IME commands use Chromium CDP");
  const { composer, preedit, insert, sentText } = await mountComposer(page);
  await composer.fill("before replace after");
  await composer.evaluate((node) =>
    (node as HTMLTextAreaElement).setSelectionRange(7, 14),
  );
  await preedit("Ａ");
  await expect(composer).toHaveValue("before Ａ after");
  await insert("Ａ");
  await expect(composer).toHaveValue("before Ａ after");

  await insert("Ａ");
  await expect(composer).toHaveValue("before ＡＡ after");
  await preedit("Ａ");
  await insert("Ａ");
  await expect(composer).toHaveValue("before ＡＡＡ after");
  await composer.press("Shift+Enter");
  await expect(composer).toHaveValue("before ＡＡＡ\n after");
  await composer.press("Enter");
  await expect.poll(sentText).toEqual(["before ＡＡＡ\n after"]);
});

test("IME candidate updates replace the preedit and Enter leaves confirmation to the IME", async ({
  page,
  browserName,
}) => {
  test.skip(browserName !== "chromium", "IME commands use Chromium CDP");
  const { composer, preedit, insert, sentText } = await mountComposer(page);
  await composer.fill("draft");
  await preedit("a");
  await expect(composer).toHaveValue("drafta");
  await preedit("Ａ");
  await expect(composer).toHaveValue("draftＡ");
  // Some IME key events arrive without Chromium's native composing flags.
  const reachedIme = await composer.evaluate((node) =>
    node.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        bubbles: true,
        cancelable: true,
      }),
    ),
  );
  expect(reachedIme).toBe(true);
  await insert("Ａ");
  await expect(composer).toHaveValue("draftＡ");
  expect(sentText()).toEqual([]);
  await preedit("Ｚ");
  await expect(composer).toHaveValue("draftＡＺ");
  await preedit("");
  await expect(composer).toHaveValue("draftＡ");
  await composer.press("Enter");
  await expect.poll(sentText).toEqual(["draftＡ"]);
});
