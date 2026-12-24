import { expect, test } from "@playwright/test";
import {
  LIMIT_FIELDS,
  normalizeSettingsSnapshot,
  validateSettingsOverrides,
  validateSettingsSnapshot,
} from "../src/client/settings";
import { applySnapshot, createTranscript } from "../src/client/projector";
import { nativeBackend, nativeSnapshot } from "./native-fixture";
import type { NativeMessage } from "../src/client/types";

const retiredLimits = {
  max_tool_calls_per_round: 16,
  max_context_bytes: 64 * 1024 * 1024,
  max_tool_output_bytes: 64 * 1024,
  max_tool_image_bytes: 512 * 1024,
};

function settings(legacy = false, outputBufferBytes?: number) {
  const limits = Object.fromEntries(
    LIMIT_FIELDS.map((field) => [field, 1048576]),
  );
  const effective = {
    limits: {
      ...limits,
      ...(legacy ? retiredLimits : {}),
      output_buffer_bytes: outputBufferBytes ?? 1048576,
    },
  };
  return {
    revision: 1,
    overrides: {
      limits: {
        ...(legacy ? retiredLimits : {}),
        ...(outputBufferBytes === undefined
          ? {}
          : { output_buffer_bytes: outputBufferBytes }),
      },
    },
    effective,
    desired_effective: structuredClone(effective),
    constraints: { limits: { ...limits, ...(legacy ? retiredLimits : {}) } },
    sources: legacy
      ? Object.fromEntries(
          Object.keys(retiredLimits).map((key) => [`limits.${key}`, "admin"]),
        )
      : {},
    applied_revision: 1,
    application: "defaults_saved",
    reason: null,
  };
}
function toolMessages(sessionId = "s1"): NativeMessage[] {
  return [
    {
      id: "tool-call-message",
      role: "assistant",
      text: null,
      parts: [],
      tool_calls: [
        {
          id: "image-call",
          name: "read_image",
          arguments: { path: "image.png" },
        },
      ],
    },
    {
      id: "tool-result-message",
      role: "tool",
      call_id: "image-call",
      tool_name: "read_image",
      text: '{"caption":"Tool image output"}',
      parts: [
        { type: "text", text: "Tool image output" },
        {
          type: "image",
          media_type: "image/png",
          source: {
            type: "url",
            url: `/api/v1/sessions/${sessionId}/images/tool-result-message/1`,
          },
        },
      ],
      tool_calls: [],
    },
  ];
}

test("a superseded session settings replay preserves the newer applied revision", () => {
  const replay = {
    ...settings(),
    revision: 3,
    applied_revision: 3,
    application: "superseded",
  };
  expect(normalizeSettingsSnapshot(replay)).toEqual(replay);
  expect(() => validateSettingsSnapshot({ ...replay, application: "stale" }))
    .toThrow("settings.application: unknown application status");
});

test("owner settings responses drop only known retired limits from a fresh copy", () => {
  const current = settings(false, 256 * 1024);
  const legacy = settings(true, 256 * 1024);
  const before = JSON.stringify(legacy);
  expect(() => validateSettingsSnapshot(current)).not.toThrow();
  expect(normalizeSettingsSnapshot(current)).toEqual(current);
  expect(normalizeSettingsSnapshot(legacy)).toEqual(current);
  expect(JSON.stringify(legacy)).toBe(before);
  for (const field of Object.keys(retiredLimits))
    expect(() => validateSettingsOverrides({ limits: { [field]: 1 } })).toThrow(
      `settings.limits.${field}: unknown field`,
    );

  const typo = { max_tool_image_byte: 1 };
  for (const section of [
    "overrides",
    "effective",
    "desired_effective",
    "constraints",
  ] as const) {
    const invalid = settings(true);
    Object.assign(invalid[section].limits, typo);
    expect(() => normalizeSettingsSnapshot(invalid)).toThrow(
      /max_tool_image_byte/,
    );
  }
  expect(() =>
    normalizeSettingsSnapshot({
      ...legacy,
      sources: { ...legacy.sources, "limits.max_tool_image_byte": "admin" },
    }),
  ).toThrow(/max_tool_image_byte/);
});

test("tool images survive native call-result merging with exact original canonical part index", () => {
  const transcript = applySnapshot(
    { ...nativeSnapshot, messages: toolMessages() },
    createTranscript(),
    "http://localhost/",
  );
  expect(transcript.blocks).toHaveLength(1);
  expect(transcript.blocks[0]!.tool?.input).toEqual({ path: "image.png" });
  expect(transcript.blocks[0]!.payload.text).toBe(
    '{"caption":"Tool image output"}',
  );
  expect(transcript.blocks[0]!.payload.attachments).toMatchObject([
    {
      partId: "image-1",
      url: "http://localhost/api/v1/sessions/s1/images/tool-result-message/1",
      sourceOmitted: false,
    },
  ]);
  const child = applySnapshot(
    {
      ...nativeSnapshot,
      session: { ...nativeSnapshot.session, id: "child" },
      messages: toolMessages("child"),
    },
    createTranscript(),
    "http://localhost/",
  );
  expect(child.blocks[0]!.payload.attachments![0]!.url).toBe(
    "http://localhost/api/v1/sessions/child/images/tool-result-message/1",
  );
});

test("expanded tool output retains raw text and canonical image rail, empty old tools remain unchanged", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  backend.snapshot().messages = [
    ...toolMessages(),
    {
      id: "empty-call",
      role: "assistant",
      text: null,
      parts: [],
      tool_calls: [{ id: "empty", name: "empty_tool", arguments: {} }],
    },
    {
      id: "empty-result",
      role: "tool",
      call_id: "empty",
      tool_name: "empty_tool",
      text: "",
      parts: [],
      tool_calls: [],
    },
  ];
  const imageRequests: string[] = [];
  await page.route(
    "**/api/v1/sessions/s1/images/tool-result-message/1",
    (route) => {
      imageRequests.push(route.request().url());
      return route.fulfill({
        contentType: "image/png",
        body: Buffer.from(
          "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j2ioAAAAASUVORK5CYII=",
          "base64",
        ),
      });
    },
  );
  await page.goto("/#session/s1");
  const group = page.locator(".tool-accordion-group-header");
  await group.first().click();
  await page.getByTestId("tool-row").filter({ hasText: "read_image" }).click();
  await expect(page.getByTestId("tool-payload-output").first()).toContainText(
    /"caption":\s*"Tool image output"/,
  );
  await expect(page.getByTestId("image-preview-trigger")).toHaveCount(1);
  await expect.poll(() => imageRequests.length).toBe(1);
  expect(imageRequests[0]).toContain(
    "/sessions/s1/images/tool-result-message/1",
  );
  await page.getByTestId("tool-row").filter({ hasText: "empty_tool" }).click();
  await expect(page.getByTestId("image-preview-trigger")).toHaveCount(0);
  await page.getByTestId("tool-row").filter({ hasText: "read_image" }).click();
  await expect(page.getByTestId("image-preview-trigger")).toHaveCount(1);
  expect(await page.locator("body").innerText()).not.toContain("data:image");
});

test("child tool images retain the existing exact child resource path under read-only inspection", async ({
  page,
}) => {
  await nativeBackend(page, {
    children: [
      {
        id: "child-image",
        parent_session_id: "s1",
        name: "image child",
        status: "completed",
        availability: "persisted",
        messages: toolMessages("child-image"),
        next_cursor: null,
        messages_truncated: false,
        receipt: null,
        usage: null,
        executions: [],
        history: null,
      },
    ],
  });
  const requests: string[] = [];
  await page.route(
    "**/api/v1/sessions/child-image/images/tool-result-message/1",
    (route) => {
      requests.push(route.request().url());
      return route.fulfill({
        contentType: "image/png",
        body: Buffer.from(
          "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j2ioAAAAASUVORK5CYII=",
          "base64",
        ),
      });
    },
  );
  await page.goto("/#session/s1");
  await page.getByTestId("header-subagents").click();
  await page
    .locator(".subagent-menu-item")
    .getByRole("button", { name: "详情", exact: true })
    .click();
  const child = page.getByTestId("child-content-view");
  await child.locator(".tool-accordion-group-header").click();
  await child.getByTestId("tool-row").click();
  await expect(child.getByTestId("image-preview-trigger")).toHaveCount(1);
  await expect.poll(() => requests.length).toBe(1);
  expect(requests[0]).toContain(
    "/sessions/child-image/images/tool-result-message/1",
  );
  await expect(child.getByTestId("child-input")).toBeDisabled();
  await expect(child.getByTestId("undo-user-block")).toHaveCount(0);
});

for (const legacy of [false, true]) {
  test(`${legacy ? "legacy" : "current"} settings hide retired limit controls and save the output buffer`, async ({
    page,
  }) => {
    await nativeBackend(page);
    let snapshot = settings(legacy);
    const puts: Array<{
      overrides: { limits: { output_buffer_bytes: number } };
    }> = [];
    await page.route("**/api/v1/settings", (route) => {
      if (route.request().method() === "PUT") {
        const request = route.request().postDataJSON();
        puts.push(request);
        snapshot = settings(
          legacy,
          request.overrides.limits.output_buffer_bytes,
        );
      }
      return route.fulfill({ json: snapshot });
    });
    await page.goto("/#session/s1");
    await page.locator('.shell [data-testid="nav-dashboard"]').first().click();
    await page.getByTestId("dashboard-nav-settings").click();
    await page.getByTestId("console-settings-tab-defaults").click();
    const input = page.getByTestId("limit-output_buffer_bytes");
    await expect(input).toHaveAttribute("placeholder", "1048576");
    await expect(input).toHaveAttribute("max", "1048576");
    for (const field of Object.keys(retiredLimits))
      await expect(page.getByTestId(`limit-${field}`)).toHaveCount(0);
    await input.fill("262144");
    await page.getByTestId("settings-save").click();
    await expect.poll(() => puts.length).toBe(1);
    expect(puts[0].overrides.limits).toEqual({ output_buffer_bytes: 262144 });
    await expect(input).toHaveValue("262144");
  });
}
