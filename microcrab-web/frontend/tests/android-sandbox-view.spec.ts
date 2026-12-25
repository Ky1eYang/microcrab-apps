import { expect, test } from "@playwright/test";
import { inCurrentWorkspace, recentSessions } from "../src/features/home/RecentSessions/recent";
import type { SessionView } from "../src/client/types";
import { nativeBackend, nativeSnapshot } from "./native-fixture";

const ANDROID_NOTICE_EN =
  "This session runs on an Android device sandbox. History is readable here; run tools from the owning Android device.";

function androidSnapshot(id = "android-1") {
  const view = structuredClone(nativeSnapshot);
  view.session = {
    ...view.session,
    id,
    title: "Android device session",
    project_id: null,
    host_flavor: "android_sandbox",
    updated_at_ms: 1_750_000_000_000,
    created_at_ms: 1_750_000_000_000,
  };
  view.messages = [
    {
      id: "android-u1",
      role: "user",
      text: "Check files on phone",
      parts: [],
      tool_calls: [],
    },
    {
      id: "android-a1",
      role: "assistant",
      text: "History from Android device sandbox.",
      parts: [],
      tool_calls: [],
    },
  ];
  return view;
}

function browserSnapshot(id = "browser-1") {
  const view = structuredClone(nativeSnapshot);
  view.session = {
    ...view.session,
    id,
    title: "Browser sandbox session",
    project_id: null,
    host_flavor: "browser_sandbox",
    updated_at_ms: 1_750_000_000_100,
    created_at_ms: 1_750_000_000_100,
  };
  return view;
}

test("android_sandbox session renders read-only on Web without binding or attach", async ({
  page,
}) => {
  await page.addInitScript(() =>
    localStorage.setItem("microcrab.ui.locale", "en"),
  );
  const backend = await nativeBackend(page, {
    selectProject: false,
    sessions: [androidSnapshot(), browserSnapshot()],
  });
  await page.goto("/#session/android-1");

  await expect(
    page.getByText("History from Android device sandbox.", { exact: true }),
  ).toBeVisible();

  const notice = page.locator(".composer-host-notice");
  await expect(notice).toBeVisible();
  await expect(notice).toHaveAttribute("data-host-state", "mobile_host_remote");
  await expect(notice).toContainText(ANDROID_NOTICE_EN);
  await expect(notice.locator("button")).toHaveCount(0);
  await expect(page.getByTestId("browser-host-takeover-notice")).toHaveCount(0);

  const methods = backend.commands.map((command) => command.method);
  expect(methods).not.toContain("conversation.binding");
  expect(methods).not.toContain("conversation.attach");
});

test("android_sandbox session is excluded from browser_sandbox filter and shown under All", async ({
  page,
}) => {
  const now = 1_750_000_000_000;
  const android: SessionView = {
    id: "android-1",
    title: "Android device session",
    projectID: null,
    hostFlavor: "android_sandbox",
    status: "idle",
    revision: 1,
    archived: false,
    time: { created: now, updated: now },
  };
  const browser: SessionView = {
    id: "browser-1",
    title: "Browser sandbox session",
    projectID: null,
    hostFlavor: "browser_sandbox",
    status: "idle",
    revision: 1,
    archived: false,
    time: { created: now, updated: now + 100 },
  };
  expect(inCurrentWorkspace(android, { kind: "browser_sandbox" })).toBe(false);
  expect(inCurrentWorkspace(browser, { kind: "browser_sandbox" })).toBe(true);
  expect(
    recentSessions([android, browser], "current", {
      kind: "browser_sandbox",
    }).map((session) => session.id),
  ).toEqual(["browser-1"]);
  expect(
    recentSessions([android, browser], "all", {
      kind: "browser_sandbox",
    }).map((session) => session.id),
  ).toEqual(["browser-1", "android-1"]);

  await page.addInitScript(() =>
    localStorage.setItem("microcrab.ui.locale", "en"),
  );
  await nativeBackend(page, {
    selectProject: false,
    sessions: [androidSnapshot(), browserSnapshot()],
  });
  await page.goto("/");

  await expect(page.locator('[data-session-id="browser-1"]')).toBeVisible();
  await expect(page.locator('[data-session-id="android-1"]')).toHaveCount(0);

  await page.getByTestId("recent-scope-all").click();
  await expect(page.locator('[data-session-id="browser-1"]')).toBeVisible();
  await expect(page.locator('[data-session-id="android-1"]')).toBeVisible();
});
