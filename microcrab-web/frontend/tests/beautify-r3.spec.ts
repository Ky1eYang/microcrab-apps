// Glyphs use aria-hidden icons, and focused transcript content clears the composer.
import { test, expect, type Page } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { connectHostUI } from "./host-fixture";
import { richMessages, RICH_TITLE } from "./beautify-data";

test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

async function session(page: Page) {
  const backend = await nativeBackend(page);
  backend.snapshot().messages = structuredClone(richMessages);
  backend.snapshot().session.title = RICH_TITLE;
  await page.goto("/#session/s1");
  await expect(page.getByText("路由现状")).toBeVisible();
}

for (const width of [1440, 390]) {
  test(`typing and resizing the focused composer preserves the history scroll position at ${width}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 700 });
    const backend = await nativeBackend(page);
    backend.snapshot().messages = [
      {
        id: "long-answer",
        role: "assistant",
        text: Array.from(
          { length: 90 },
          (_, index) => `History paragraph ${index}.\n\n`,
        ).join(""),
        parts: [],
        tool_calls: [],
      },
    ];
    await page.goto("/#session/s1");
    await connectHostUI(page);
    const input = page.getByRole("textbox", { name: "消息", exact: true });
    await expect(input).toBeEnabled();
    await input.evaluate((el) =>
      (el as HTMLTextAreaElement).focus({ preventScroll: true }),
    );
    const transcript = page.locator("#conversation-transcript");
    await expect
      .poll(() =>
        transcript.evaluate(
          (el) => el.scrollHeight - el.clientHeight - el.scrollTop,
        ),
      )
      .toBeLessThanOrEqual(1);
    // A direct scrollTop write can be undone by a pending layout before the
    // scroll event. A wheel gesture pauses following as the user scrolls up.
    await transcript.hover();
    const bottom = await transcript.evaluate((el) => el.scrollTop);
    const before = Math.round(bottom / 2);
    expect(before).toBeGreaterThan(100);
    await page.mouse.wheel(0, before - bottom);
    await expect(transcript).toHaveAttribute("data-following", "false");
    await expect(input).toBeFocused();
    await expect(
      page.getByRole("button", { name: "滚动回最新消息", exact: true }),
    ).toHaveClass(/is-visible/);
    await expect
      .poll(() =>
        transcript.evaluate(
          (el, baseline) => Math.abs(el.scrollTop - baseline),
          before,
        ),
      )
      .toBeLessThanOrEqual(1);
    for (const character of ["a", "b", "c", "d", "e"]) {
      await input.press(character);
      await expect
        .poll(() =>
          transcript.evaluate(
            (el, baseline) => Math.abs(el.scrollTop - baseline),
            before,
          ),
        )
        .toBeLessThanOrEqual(1);
    }
    const height = await input.evaluate(
      (el) => el.getBoundingClientRect().height,
    );
    await input.fill(
      Array.from({ length: 7 }, (_, index) => `Draft line ${index}`).join("\n"),
    );
    await expect
      .poll(() => input.evaluate((el) => el.getBoundingClientRect().height))
      .toBeGreaterThan(height);
    await expect
      .poll(() =>
        transcript.evaluate(
          (el, baseline) => Math.abs(el.scrollTop - baseline),
          before,
        ),
      )
      .toBeLessThanOrEqual(1);
    await input.fill("short");
    await expect
      .poll(() =>
        transcript.evaluate(
          (el, baseline) => Math.abs(el.scrollTop - baseline),
          before,
        ),
      )
      .toBeLessThanOrEqual(1);
  });
}

const conversationGeometry = (page: Page) =>
  page.evaluate(() => {
    const wrap = document.querySelector(".transcript-wrap")!.getBoundingClientRect();
    const list = document.querySelector(".transcript")!.getBoundingClientRect();
    const footer = document
      .querySelector(".conversation-input-outer-wrap")!
      .getBoundingClientRect();
    return {
      wrapHeight: wrap.height,
      transcriptHeight: list.height,
      transcriptBottom: list.bottom,
      visibleHeight: footer.top - list.top,
      footerHeight: footer.height,
      footerTop: footer.top,
      footerBottom: footer.bottom,
    };
  });

test("a focused code-card copy button scrolls clear of the composer at 1440", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 700 });
  await session(page);
  const state = await conversationGeometry(page);
  expect(Math.abs(state.transcriptHeight - state.wrapHeight)).toBeLessThanOrEqual(1);
  expect(state.footerBottom).toBeLessThanOrEqual(state.transcriptBottom + 1);
  const copy = page.locator(".assistant-turn .code-block-copy-btn").last();
  // Start with the card under the composer, then reach the button with Tab.
  const covered = async () => {
    const [button, wrap] = await Promise.all([
      copy.boundingBox(),
      page.locator(".conversation-input-outer-wrap").boundingBox(),
    ]);
    return button && wrap ? button.y + button.height - wrap.y : NaN;
  };
  await page.locator(".transcript").evaluate((el) => (el.scrollTop = 0));
  await expect.poll(covered).toBeGreaterThan(0);
  await copy.evaluate((el) =>
    (el as HTMLElement).focus({ preventScroll: true }),
  );
  await page.keyboard.press("Shift+Tab");
  await page.locator(".transcript").evaluate((el) => (el.scrollTop = 0));
  await page.keyboard.press("Tab");
  await expect(copy).toBeFocused();
  await expect.poll(covered).toBeLessThanOrEqual(1);
});

test("the transcript viewport yields space when the composer grows", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await session(page);
  await connectHostUI(page);
  await expect(page.getByLabel("消息", { exact: true })).toBeEnabled();
  const before = await conversationGeometry(page);
  await page
    .locator(".home-composer-textarea")
    .fill(Array.from({ length: 6 }, (_, i) => `line ${i}`).join("\n"));
  await expect
    .poll(async () => (await conversationGeometry(page)).footerHeight)
    .toBeGreaterThan(before.footerHeight);
  const after = await conversationGeometry(page);
  expect(Math.abs(after.transcriptHeight - after.wrapHeight)).toBeLessThanOrEqual(1);
  expect(after.visibleHeight).toBeLessThan(before.visibleHeight);
  expect(after.footerBottom).toBeLessThanOrEqual(after.transcriptBottom + 1);
});

test("sticky composer leaves the scrollbar gutter clear, stays outside aria-live, and isolates inner wheel", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 700 });
  const backend = await nativeBackend(page);
  backend.snapshot().messages = [
    {
      id: "long-answer",
      role: "assistant",
      text: Array.from(
        { length: 80 },
        (_, index) => `Paragraph ${index}.`,
      ).join("\n\n"),
      parts: [],
      tool_calls: [],
    },
  ];
  await page.goto("/#session/s1");
  await connectHostUI(page);
  const transcript = page.locator("#conversation-transcript");
  const inner = transcript.locator(".transcript-inner");
  const footer = page.locator(".conversation-input-outer-wrap");
  await expect(transcript).not.toHaveAttribute("aria-live", "polite");
  await expect(inner).toHaveAttribute("aria-live", "polite");
  await expect(transcript).toHaveAttribute("data-following", "true");

  const layout = await page.evaluate(() => {
    const wrap = document.querySelector(".transcript-wrap")!;
    const scroller = document.querySelector("#conversation-transcript")!;
    const sticky = document.querySelector(".conversation-input-outer-wrap")!;
    return {
      wrapHeight: wrap.clientHeight,
      scrollerHeight: scroller.clientHeight,
      scrollerClientWidth: scroller.clientWidth,
      stickyWidth: sticky.getBoundingClientRect().width,
    };
  });
  expect(layout.scrollerHeight).toBe(layout.wrapHeight);
  expect(layout.stickyWidth).toBeLessThanOrEqual(layout.scrollerClientWidth + 1);

  const input = page.getByRole("textbox", { name: "消息", exact: true });
  await input.fill(
    Array.from({ length: 24 }, (_, index) => `Draft line ${index}`).join("\n"),
  );
  await expect
    .poll(() =>
      input.evaluate((el) => el.scrollHeight > el.clientHeight),
    )
    .toBe(true);
  await expect(transcript).toHaveAttribute("data-following", "true");
  const [lastParagraph, footerBox, inputBox] = await Promise.all([
    page.getByText("Paragraph 79.", { exact: true }).boundingBox(),
    footer.boundingBox(),
    input.boundingBox(),
  ]);
  expect(lastParagraph!.y + lastParagraph!.height).toBeLessThanOrEqual(
    footerBox!.y,
  );
  await page.mouse.move(
    inputBox!.x + inputBox!.width / 2,
    inputBox!.y + inputBox!.height / 2,
  );
  await page.mouse.wheel(0, -120);
  await expect(transcript).toHaveAttribute("data-following", "true");
});

test("former text glyphs are aria-hidden icons and names keep their text", async ({
  page,
}) => {
  await session(page);
  // Model pill chevron.
  const pill = page.locator(".model-pill-chevron");
  await expect(pill).toHaveJSProperty("tagName", "svg");
  await expect(pill).toHaveAttribute("aria-hidden", "true");
  // No leftover glyphs anywhere in the rendered chrome.
  const glyphs = await page.evaluate(() =>
    [...document.querySelectorAll("button, [role=button], span")]
      .filter((el) => !el.closest(".markdown-body, .payload"))
      .map((el) => el.textContent ?? "")
      .filter((text) => /[⌵⌃⌄↗]/.test(text)),
  );
  expect(glyphs).toEqual([]);
  // Home: workspace badge chevron and the menu check.
  await page.goto("/");
  const badge = page.getByTitle("选择项目工作区");
  await expect(badge.locator("svg.glyph-icon[data-dir=down]")).toHaveCount(1);
  await badge.click();
  const active = page.locator(".workspace-menu-item[data-active=true]");
  await expect(active).toHaveAccessibleName(/Assigned\s+离线/);
  await expect(active).toHaveAttribute("title", "/assigned");
  // Single-line picker retains the path as a tooltip and uses hidden chrome icons.
  await expect(active.locator(".ws-project-folder-icon")).toHaveAttribute(
    "aria-hidden",
    "true",
  );
  await expect(active.locator(".ws-item-check svg")).toHaveAttribute(
    "aria-hidden",
    "true",
  );
  await expect(active.locator("svg.glyph-icon")).toHaveCount(1);
  await expect(active.locator(".picker-project-status svg")).toHaveCount(1);
});

test("conversation transcript scrollbar stays unclipped and visibly renders while scrolling across viewport scales", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  backend.snapshot().messages = [
    {
      id: "scroll-user",
      role: "user",
      text: "Long conversation",
      parts: [],
      tool_calls: [],
    },
    {
      id: "scroll-assistant",
      role: "assistant",
      text: Array.from(
        { length: 120 },
        (_, index) => `Paragraph ${index}. Long enough to overflow every tested viewport scale.`,
      ).join("\n\n"),
      parts: [],
      tool_calls: [],
    },
  ];
  await page.goto("/#session/s1");
  await connectHostUI(page);
  const transcript = page.locator("#conversation-transcript");
  await expect(transcript).toBeVisible();

  const cases = [
    { width: 390, height: 844, theme: "dark" },
    { width: 768, height: 900, theme: "light" },
    { width: 900, height: 800, theme: "dark" },
    { width: 1280, height: 720, theme: "dark" },
    { width: 1280, height: 720, theme: "light" },
    { width: 1536, height: 864, theme: "dark" },
    { width: 1920, height: 1080, theme: "light" },
  ] as const;

  for (const { width, height, theme } of cases) {
    await page.setViewportSize({ width, height });
    await page.evaluate((nextTheme) => {
      document.documentElement.setAttribute("data-theme", nextTheme);
      const scroller = document.getElementById("conversation-transcript");
      if (scroller) scroller.scrollTop = 0;
    }, theme);

    const bounds = await page.evaluate(() => {
      const docEl = document.documentElement;
      const scroller = document.getElementById("conversation-transcript")!;
      const rect = scroller.getBoundingClientRect();
      return {
        scrollWidth: docEl.scrollWidth,
        offsetWidth: docEl.offsetWidth,
        clientWidth: docEl.clientWidth,
        scrollerRight: rect.right,
        scrollerTop: rect.top,
        scrollerHeight: rect.height,
        scrollerLeft: rect.left,
        scrollerWidth: rect.width,
        scrollHeight: scroller.scrollHeight,
        clientHeight: scroller.clientHeight,
      };
    });
    expect(bounds.scrollWidth, `${width}x${height} ${theme} scrollWidth`).toBeLessThanOrEqual(
      bounds.offsetWidth,
    );
    expect(bounds.offsetWidth, `${width}x${height} ${theme} offsetWidth`).toBe(
      bounds.clientWidth,
    );
    expect(
      Math.round(bounds.scrollerRight),
      `${width}x${height} ${theme} scrollerRight`,
    ).toBeLessThanOrEqual(bounds.offsetWidth);
    expect(bounds.scrollHeight).toBeGreaterThan(bounds.clientHeight);

    await page.mouse.move(
      bounds.scrollerLeft + bounds.scrollerWidth / 2,
      bounds.scrollerTop + Math.min(bounds.scrollerHeight / 2, 240),
    );
    await page.mouse.wheel(0, 260);
    await expect
      .poll(() => transcript.evaluate((el) => el.scrollTop))
      .toBeGreaterThan(0);

    const png = await page.screenshot();
    const base64 = png.toString("base64");
    const thumbRows = await page.evaluate(
      async ({ data, right, top, height: h }) => {
        const img = new Image();
        img.src = `data:image/png;base64,${data}`;
        await img.decode();
        const canvas = document.createElement("canvas");
        canvas.width = img.naturalWidth;
        canvas.height = img.naturalHeight;
        const ctx = canvas.getContext("2d")!;
        ctx.drawImage(img, 0, 0);
        const bgPx = ctx.getImageData(
          Math.floor(right - 1),
          Math.floor(top + 5),
          1,
          1,
        ).data;
        const stripX = Math.max(0, Math.floor(right - 12));
        const stripW = Math.max(1, Math.min(12, canvas.width - stripX));
        const startY = Math.max(0, Math.floor(top + 4));
        const endY = Math.min(canvas.height - 4, Math.floor(top + h - 4));
        let rows = 0;
        for (let y = startY; y < endY; y++) {
          const row = ctx.getImageData(stripX, y, stripW, 1).data;
          for (let x = 0; x < stripW; x++) {
            const diff =
              Math.abs(row[x * 4] - bgPx[0]) +
              Math.abs(row[x * 4 + 1] - bgPx[1]) +
              Math.abs(row[x * 4 + 2] - bgPx[2]);
            if (diff >= 18) {
              rows++;
              break;
            }
          }
        }
        return rows;
      },
      {
        data: base64,
        right: bounds.scrollerRight,
        top: bounds.scrollerTop,
        height: bounds.scrollerHeight,
      },
    );
    expect(
      thumbRows,
      `${width}x${height} ${theme} visible scrollbar thumb rows`,
    ).toBeGreaterThanOrEqual(12);
  }
});
