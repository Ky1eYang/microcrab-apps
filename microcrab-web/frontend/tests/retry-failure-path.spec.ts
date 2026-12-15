import { expect, test } from "@playwright/test";
import type { NativeOperation } from "../src/client/types";
import { nativeBackend, nativeSnapshot } from "./native-fixture";
import { connectHostUI } from "./host-fixture";
import { emptyPluginInventory } from "./empty-plugin-fixture";

test("admission rejection preserves its actual error and draft without fabricating a model failure", async ({
  page,
}) => {
  const reason = "Project Host unavailable (HTTP 502)";
  await emptyPluginInventory(page);
  const backend = await nativeBackend(page, {
    extraMethods: ["turn.retry"],
    submitError: { code: "host_unavailable", message: reason },
  });
  Object.assign(backend.snapshot(), {
    ...structuredClone(nativeSnapshot),
    messages: [],
    operations: [],
  });
  await page.goto("/#session/s1");
  await connectHostUI(page);
  const composer = page.getByTestId("composer").locator("textarea");
  await expect(composer).toBeEnabled();
  await composer.fill("Preserve this unadmitted draft");
  await page.getByTitle("发送 (Enter)", { exact: true }).click();
  await expect(
    page.getByText(`发送失败：${reason}`, { exact: true }),
  ).toBeVisible();
  await expect(
    page.locator('.toast-container[data-kind="error"]'),
  ).toContainText(`发送失败：${reason}`);
  await expect(composer).toHaveValue("Preserve this unadmitted draft");
  await expect(page.getByText("请求未能成功响应", { exact: true })).toHaveCount(
    0,
  );
  await expect(page.getByTestId("retry-model-request")).toHaveCount(0);
  await expect(page.locator(".message-turn-container.user-turn")).toHaveCount(
    0,
  );
  expect(backend.snapshot().messages).toHaveLength(0);
  expect(
    backend.commands.filter((command) => command.method === "turn.queue"),
  ).toHaveLength(1);
});

test("a live terminal model failure binds retry after invalidation and bounded receipt refresh, then reload", async ({
  page,
}) => {
  await emptyPluginInventory(page);
  const backend = await nativeBackend(page, { extraMethods: ["turn.retry"] });
  Object.assign(backend.snapshot(), {
    ...structuredClone(nativeSnapshot),
    messages: [],
    operations: [],
  });
  await page.goto("/#session/s1");
  await connectHostUI(page);
  const composer = page.getByTestId("composer").locator("textarea");
  await expect(composer).toBeEnabled();
  await composer.fill("A new admitted model failure");
  await page.getByTitle("发送 (Enter)", { exact: true }).click();
  await expect(
    page.getByTitle("请求中断，等待实际终态", { exact: true }),
  ).toBeEnabled();
  const submit = backend.commands.find(
    (command) => command.method === "turn.queue",
  );
  expect(submit).toBeDefined();
  const id = submit.params.operation_id;
  const position = { epoch: 0, turn: 1, round: 1 };
  const observation = { operation_id: id, call_id: "model-call", ...position };
  backend.event("model_observation", { ...observation, phase: "started" });
  backend.event("model_observation", {
    ...observation,
    phase: "reasoning_delta",
    text: "Retained failed thinking",
  });
  backend.event("model_observation", {
    ...observation,
    phase: "text_delta",
    text: "Retained failed partial",
  });
  await expect(
    page.getByText("Retained failed partial", { exact: true }),
  ).toBeVisible();
  backend.event("model_observation", { ...observation, phase: "invalidated" });
  const failure: NativeOperation = {
    version: 1,
    id,
    session_id: "s1",
    owner: "u1",
    method: "turn.inbox",
    payload_hash: "fixture",
    status: "failed",
    revision: 1,
    created_at_ms: 100,
    updated_at_ms: 101,
    result: {
      error: {
        code: "provider_error",
        message: "Provider unavailable after retries",
      },
      position,
      after_message_id: `user-${id}`,
      retry_ready: true,
      partial_output: {
        call_id: "model-call",
        ...position,
        text: "Retained failed partial",
        reasoning: "Retained failed thinking",
      },
    },
  };
  const older = Array.from({ length: 31 }, (_, index) => ({
    ...failure,
    id: `metadata-${index}`,
    method: "session.rename",
    status: "completed" as const,
    created_at_ms: 31 - index,
    updated_at_ms: 31 - index,
    result: null,
  }));
  const snapshot = backend.snapshot();
  snapshot.session = {
    ...snapshot.session,
    revision: snapshot.session.revision + 1,
    status: "idle",
    retry_ready: true,
    retry_operation_id: id,
  };
  snapshot.messages[0].position = position;
  snapshot.operations = [failure, ...older];
  snapshot.executions_truncated = true;
  backend.event("turn", failure);
  backend.publish(snapshot);
  const check = async () => {
    await expect(
      page.getByText("Retained failed partial", { exact: true }),
    ).toBeVisible();
    await expect(page.getByTestId("incomplete-output")).toHaveCount(2);
    await expect(
      page.locator('[data-testid="chat-message"][data-stream="stopped"]'),
    ).toHaveCount(2);
    await expect(
      page.getByText("请求未能成功响应", { exact: true }),
    ).toHaveCount(1);
    const retry = page.getByTestId("retry-model-request");
    await expect(retry).toHaveAttribute("data-operation-id", id);
    await page
      .locator(".message-turn-container.assistant-turn")
      .filter({ has: retry })
      .hover();
    await expect(retry).toBeVisible();
    await expect(retry).toBeEnabled();
  };
  await check();
  backend.publish(snapshot);
  await check();
  await page.reload();
  await check();
  expect(
    backend.commands.filter((command) => command.method === "turn.queue"),
  ).toHaveLength(1);
});

test("cancelled pre-admission attempt shows Retry only for the exact backend witness", async ({
  page,
}) => {
  const backend = await nativeBackend(page, { extraMethods: ["turn.retry"] });
  const snapshot = backend.snapshot();
  const position = { epoch: 0, turn: 1, round: 1 };
  snapshot.messages = [
    {
      id: "cancelled-user",
      role: "user",
      text: "Interrupted request",
      parts: [],
      tool_calls: [],
      position,
    },
  ];
  snapshot.operations = [
    {
      version: 1,
      id: "cancelled-attempt",
      session_id: "s1",
      owner: "u1",
      method: "turn.submit",
      payload_hash: "fixture",
      status: "cancelled",
      revision: 1,
      created_at_ms: 10,
      updated_at_ms: 11,
      result: {
        error: {
          code: "cancelled",
          message: "Stopped by user",
          details: { cancel_reason: "user_requested" },
        },
        position,
        after_message_id: "cancelled-user",
        retry_ready: true,
      },
    },
  ];
  Object.assign(snapshot.session, {
    status: "idle",
    retry_ready: true,
    retry_operation_id: "cancelled-attempt",
  });
  await page.goto("/#session/s1");
  await expect(page.getByTestId("retry-model-request")).toHaveAttribute(
    "data-operation-id",
    "cancelled-attempt",
  );
  snapshot.session.retry_operation_id = "different-attempt";
  snapshot.session.revision++;
  backend.publish(snapshot);
  await expect(page.getByTestId("retry-model-request")).toHaveCount(0);
  snapshot.session.retry_ready = false;
  snapshot.session.retry_operation_id = "cancelled-attempt";
  snapshot.session.revision++;
  backend.publish(snapshot);
  await expect(page.getByTestId("retry-model-request")).toHaveCount(0);
  expect(
    backend.commands.filter((command) => command.method === "turn.retry"),
  ).toHaveLength(0);
});

test("stopped turn renders one localized notice once across receipts, preserves partial output, and keeps distinct details", async ({
  page,
}) => {
  await page.addInitScript(() => {
    if (!localStorage.getItem("microcrab.ui.locale")) {
      localStorage.setItem("microcrab.ui.locale", "zh-CN");
    }
  });
  const backend = await nativeBackend(page, { extraMethods: ["turn.retry"] });
  const snapshot = backend.snapshot();
  const position = { epoch: 0, turn: 1, round: 1 };
  snapshot.messages = [
    {
      id: "stopped-user",
      role: "user",
      text: "请整理输出",
      parts: [],
      tool_calls: [],
      position,
    },
    {
      id: "stopped-assistant-partial",
      role: "assistant",
      text: "这是中断前已经生成的部分正文。",
      parts: [{ type: "text", text: "这是中断前已经生成的部分正文。" }],
      tool_calls: [],
      position,
    },
  ];
  snapshot.operations = [
    {
      version: 1,
      id: "stopped-canonical",
      session_id: "s1",
      owner: "u1",
      method: "turn.submit",
      payload_hash: "fixture",
      status: "cancelled",
      revision: 1,
      created_at_ms: 10,
      updated_at_ms: 11,
      result: {
        error: {
          code: "cancelled",
          message: "Stopped by user",
          details: { cancel_reason: "user_requested" },
        },
        partial_output: {
          call_id: "partial-call",
          epoch: 0,
          turn: 1,
          round: 1,
          reasoning: "这是中断前的推理过程。",
          text: "这是中断前未落盘的补充片段。",
          truncated: false,
        },
        position,
        after_message_id: "stopped-assistant-partial",
        retry_ready: true,
      },
    },
    {
      version: 1,
      id: "stopped-custom-detail",
      session_id: "s1",
      owner: "u1",
      method: "turn.submit",
      payload_hash: "fixture",
      status: "cancelled",
      revision: 2,
      created_at_ms: 12,
      updated_at_ms: 13,
      result: {
        error: {
          code: "cancelled",
          message: "Budget guard tripped before stop",
          details: { cancel_reason: "user_requested" },
        },
        position: { epoch: 0, turn: 2, round: 1 },
        after_message_id: "stopped-assistant-partial",
        retry_ready: false,
      },
    },
  ];
  Object.assign(snapshot.session, {
    status: "idle",
    retry_ready: true,
    retry_operation_id: "stopped-canonical",
  });

  await page.goto("/#session/s1");

  const assertZhStopView = async () => {
    const notices = page.getByTestId("operation-failure");
    await expect(notices).toHaveCount(2);
    const canonicalText = await notices.first().innerText();
    expect(canonicalText.match(/操作已停止/g)).toHaveLength(1);
    expect(canonicalText.match(/已由用户停止/g)).toHaveLength(1);
    expect(canonicalText).not.toContain("Stopped by user");
    // Ensure synthetic failure block does not leak duplicate Markdown fallback text.
    const canonicalMessage = notices.first().locator("..");
    const fullCardText = await canonicalMessage.innerText();
    expect(fullCardText.match(/已由用户停止/g)).toHaveLength(1);

    // Distinct custom details still render alongside the localized reason.
    const customText = await notices.nth(1).innerText();
    expect(customText).toContain("已由用户停止");
    expect(customText).toContain("Budget guard tripped before stop");

    // Partial assistant response and reasoning stay visible.
    await expect(page.getByText("这是中断前已经生成的部分正文。")).toBeVisible();
    const think = page.getByTestId("think-block");
    await expect(think).toBeVisible();
    if ((await think.getAttribute("data-expanded")) !== "true") {
      await think.locator(".think-toggle-btn").click();
    }
    await expect(think).toHaveAttribute("data-expanded", "true");
    await expect(think.locator(".think-content")).toContainText("这是中断前的推理过程。");
  };

  await assertZhStopView();
  backend.publish(snapshot);
  await assertZhStopView();
  await page.reload();
  await assertZhStopView();

  await page.evaluate(() => localStorage.setItem("microcrab.ui.locale", "en"));
  await page.reload();
  const firstNoticeEn = await page.getByTestId("operation-failure").first().innerText();
  expect(firstNoticeEn.match(/Operation stopped/g)).toHaveLength(1);
  expect(firstNoticeEn.match(/Stopped by user/g)).toHaveLength(1);
});

test("provider_status 4XX/5XX errors expand sanitized text details across live, restored, and status-only paths", async ({
  page,
}) => {
  await emptyPluginInventory(page);
  await page.addInitScript(() => {
    localStorage.setItem("microcrab.ui.locale", "en");
  });
  const backend = await nativeBackend(page, { extraMethods: ["turn.retry"] });
  const initialSnapshot = backend.snapshot();
  initialSnapshot.messages = [];
  initialSnapshot.operations = [];
  await page.goto("/#session/s1");
  await connectHostUI(page);

  const composer = page.getByTestId("composer").locator("textarea");
  await expect(composer).toBeEnabled();
  await composer.fill("Trigger 429 error");
  await page.getByTitle("Send (Enter)", { exact: true }).click();
  await expect(
    page.getByTitle("Interrupt requested; awaiting the actual final state", {
      exact: true,
    }),
  ).toBeEnabled();
  const submit = backend.commands.find((c) => c.method === "turn.queue");
  expect(submit).toBeDefined();
  const snapshot = backend.snapshot();
  const position = { epoch: 0, turn: 1, round: 1 };
  const liveOp: NativeOperation = {
    version: 1,
    id: "inbox-failure-429",
    session_id: "s1",
    owner: "u1",
    method: "turn.inbox",
    payload_hash: "fixture",
    status: "failed",
    revision: 1,
    created_at_ms: 100,
    updated_at_ms: 101,
    result: {
      error: {
        code: "provider_status",
        message: "provider HTTP status 429",
        details: {
          provider_status: 429,
          provider_code: "rate_limit_exceeded",
          provider_type: "tokens",
          reason: "Quota limit <img src=x onerror=alert(1)> reached",
        },
      },
      position,
      after_message_id: `user-${submit!.params.operation_id}`,
      retry_ready: true,
    },
  };
  snapshot.messages[0].position = position;
  snapshot.operations = [liveOp];
  snapshot.session = {
    ...snapshot.session,
    revision: snapshot.session.revision + 1,
    status: "idle",
    retry_ready: true,
    retry_operation_id: liveOp.id,
  };
  backend.event("turn", liveOp);
  backend.publish(snapshot);

  const verifyExpandable = async () => {
    const notice = page.getByTestId("operation-failure");
    await expect(notice).toContainText(
      "Upstream model request failed: provider HTTP status 429",
    );
    const toggle = notice.getByTestId("failure-details-toggle");
    const details = notice.getByTestId("failure-details");
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(details).toBeHidden();
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-expanded", "true");
    await expect(details).toBeVisible();
    await expect(details).toContainText("Provider status: 429");
    await expect(details).toContainText("Provider code: rate_limit_exceeded");
    await expect(details).toContainText("Provider type: tokens");
    await expect(details).toContainText("<img src=x onerror=alert(1)>");
    await expect(details.locator("img, script")).toHaveCount(0);
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await expect(details).toBeHidden();
  };

  await verifyExpandable();
  await page.reload();
  await verifyExpandable();

  // Status-only fallback has no redundant details expander.
  snapshot.operations = [
    {
      ...liveOp,
      id: "status-only-502",
      result: {
        error: {
          code: "provider_status",
          message: "provider HTTP status 502",
          details: { provider_status: 502 },
        },
        position: { epoch: 0, turn: 2, round: 1 },
        after_message_id: `user-${submit!.params.operation_id}`,
        retry_ready: false,
      },
    },
  ];
  snapshot.session.revision++;
  backend.publish(snapshot);
  const statusOnly = page
    .getByTestId("operation-failure")
    .filter({ hasText: "provider HTTP status 502" });
  await expect(statusOnly).toBeVisible();
  await expect(statusOnly.getByTestId("failure-details-toggle")).toHaveCount(0);
  await page.reload();
  await expect(statusOnly).toBeVisible();
  await expect(statusOnly.getByTestId("failure-details-toggle")).toHaveCount(0);
});
