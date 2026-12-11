import { expect, test } from "@playwright/test";
import { nativeBackend } from "./native-fixture";
import { connectHostUI } from "./host-fixture";
import { CLIENT_TOOL_DEFINITIONS } from "../src/client/client-tools";
import type { ClientBinding } from "../src/client/client-tool-controller";
import type { NativeChildDetail, PermissionRequest } from "../src/client/types";

function executor(): ClientBinding {
  return {
    role: "executor",
    lease_id: "lease_v0412",
    catalog_digest: "digest_v0412",
    definitions: CLIENT_TOOL_DEFINITIONS,
    calls: [],
    pending: [],
  };
}

function makeRequest(id: string, sessionId: string, tool = "shell"): PermissionRequest {
  const now = Date.now();
  return {
    request_id: id,
    parent_session_id: "s1",
    session_id: sessionId,
    call_id: `call-${id}`,
    agent: "coding",
    mode: "build",
    tool,
    arguments: { command: `echo ${id}` },
    revision: 1,
    created_at_ms: now - 3_600_000, // simulates +1h local clock skew ahead of server
    expires_at_ms: now - 3_300_000,
  };
}

for (const viewport of [
  { width: 1440, height: 900 },
  { width: 390, height: 844 },
] as const) {
  test(`unified permission accordion, Deny with reason, draft preservation, and badge at ${viewport.width}px`, async ({
    page,
  }) => {
    await page.setViewportSize(viewport);
    const req1 = makeRequest("req-parent", "s1", "shell");
    const req2 = makeRequest("req-child-a", "child-a", "write");
    const backend = await nativeBackend(page, {
      clientTools: executor(),
      permissionRequests: [req1, req2],
    });
    await page.goto("/#session/s1");
    await expect(page.getByText("历史回答", { exact: true })).toBeVisible();

    const panel = page.getByTestId("permission-review-panel");
    await expect(panel).toBeVisible();
    await expect(page.getByTestId("permission-review-count")).toContainText("2");

    // Clock skew ahead of server never disables live requests!
    const activeCard = panel.getByTestId("permission-request").first();
    await expect(activeCard.getByRole("button", { name: "允许本次", exact: true })).toBeEnabled();
    await expect(activeCard.getByRole("button", { name: "拒绝", exact: true })).toBeEnabled();

    // Open Deny with reason box and type a draft
    await activeCard.getByTestId("permission-deny-with-reason-btn").click();
    const reasonInput = activeCard.locator("textarea");
    await reasonInput.fill("Run cargo check before editing files");
    await reasonInput.focus();

    // Incoming O(1) permission arrival preserves draft & focus!
    backend.event("permission.requested", {
      request: makeRequest("req-child-b", "child-b", "edit"),
    });
    await expect(page.getByTestId("permission-review-count")).toContainText("3");
    await expect(reasonInput).toHaveValue("Run cargo check before editing files");

    // Persistent badge appears when outside Chat tab and focuses panel on click
    await page.getByRole("tab", { name: "状态" }).click();
    const badge = page.getByTestId("pending-permissions-badge");
    await expect(badge).toBeVisible();
    await expect(badge).toContainText("3");
    await badge.click();
    await expect(panel).toBeVisible();

    // Submit Deny with reason and verify user_reason reaches permission.reply
    await activeCard.getByTestId("permission-submit-deny-reason").click();
    await expect
      .poll(() =>
        backend.commands.find(
          (c) => c.method === "permission.reply" && c.params.request_id === "req-parent",
        ),
      )
      .toBeTruthy();
    const denyCmd = backend.commands.find(
      (c) => c.method === "permission.reply" && c.params.request_id === "req-parent",
    );
    expect(denyCmd.params).toEqual({
      request_id: "req-parent",
      lease_id: "lease_v0412",
      decision: "deny",
      user_reason: "Run cargo check before editing files",
    });

    // Direct Deny on next focused item works immediately via keyboard without text
    const nextCard = panel.getByTestId("permission-request").first();
    const directDenyBtn = nextCard.getByRole("button", { name: "拒绝", exact: true });
    await directDenyBtn.focus();
    await page.keyboard.press("Enter");
    await expect
      .poll(() =>
        backend.commands.find(
          (c) => c.method === "permission.reply" && c.params.request_id === "req-child-a",
        ),
      )
      .toBeTruthy();
    const directCmd = backend.commands.find(
      (c) => c.method === "permission.reply" && c.params.request_id === "req-child-a",
    );
    expect(directCmd.params).toEqual({
      request_id: "req-child-a",
      lease_id: "lease_v0412",
      decision: "deny",
    });

    // No horizontal overflow on 390px or 1440px
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth > document.documentElement.clientWidth,
    );
    expect(overflow).toBe(false);
  });
}

test("Header lists finished Return children and SubAgentDetail manages live & read-only permissions", async ({
  page,
}) => {
  const finishedReturn: NativeChildDetail & { __permission?: unknown } = {
    parent_session_id: "s1",
    id: "child-return-done",
    name: "coding-return",
    status: "completed",
    interaction: "return",
    editable: false,
    availability: "persisted",
    messages: [],
    next_cursor: null,
    messages_truncated: false,
    receipt: { result: "done" },
    usage: null,
    executions: [],
    history: null,
    __permission: {
      revision: 1,
      editable: false,
      controlling_session_id: "s1",
      parent_session_id: "s1",
      child_id: "child-return-done",
      agent: "coding",
      mode: "build",
      interaction: "return",
      status: "completed",
      effective_permissions: { inherited: {}, overrides: [], active_delegated_grants: [] },
      inherited_rules: {},
      user_overrides: [],
      delegated_grants: [],
      recorded_decisions: [
        {
          request_id: "dec-1",
          parent_session_id: "s1",
          session_id: "child-return-done",
          tool: "shell",
          decision: "deny",
          reason: "user_once",
          user_reason: "Use tests instead of rm",
        },
      ],
    },
  };

  const liveChild: NativeChildDetail & { __permission?: unknown } = {
    parent_session_id: "s1",
    id: "child-live-dlg",
    name: "coding-live",
    status: "running",
    interaction: "persistent",
    editable: true,
    availability: "persisted",
    messages: [],
    next_cursor: null,
    messages_truncated: false,
    receipt: null,
    usage: null,
    executions: [],
    history: null,
    __permission: {
      revision: 3,
      editable: true,
      controlling_session_id: "s1",
      parent_session_id: "s1",
      child_id: "child-live-dlg",
      agent: "coding",
      mode: "build",
      interaction: "persistent",
      status: "running",
      effective_permissions: { inherited: {}, overrides: [], active_delegated_grants: [] },
      inherited_rules: {},
      user_overrides: [],
      delegated_grants: [
        {
          grant_id: "grant-live-1",
          delegate_call_id: "call-1",
          child_session_id: "child-live-dlg",
          target_agent: "coding",
          target_mode: "build",
          parent_controller_id: 1,
          parent_revision: 3,
          rules: [{ tool: { kind: "exact", value: "shell" }, action: "allow" }],
          revoked: false,
        },
      ],
      recorded_decisions: [],
    },
  };

  await nativeBackend(page, { children: [finishedReturn, liveChild] });
  await page.goto("/#session/s1");
  await connectHostUI(page);

  await page.getByTestId("header-subagents").click();
  // Finished Return child MUST remain visible in header list!
  await expect(page.locator(".subagent-menu-item", { hasText: "coding-return" })).toBeVisible();
  await page.locator(".subagent-menu-item", { hasText: "coding-return" }).click();

  await page.getByRole("tab", { name: "权限" }).click();
  const permPanel = page.getByTestId("child-permission-panel");
  await expect(permPanel.getByTestId("child-permission-editability")).toHaveAttribute(
    "data-editable",
    "false",
  );
  await expect(permPanel.getByTestId("decision-user-reason")).toContainText(
    "Use tests instead of rm",
  );
  await expect(permPanel.getByTestId("child-permission-save-btn")).toHaveCount(0);

  // Switch to live editable child, revoke delegated grant, add override, and save
  await page.getByRole("button", { name: "New chat" }).or(page.locator(".child-breadcrumbs button").first()).click();
  await page.getByTestId("header-subagents").click();
  await page.locator(".subagent-menu-item", { hasText: "coding-live" }).click();
  await page.getByRole("tab", { name: "权限" }).click();
  await expect(permPanel.getByTestId("child-permission-editability")).toHaveAttribute(
    "data-editable",
    "true",
  );
  await permPanel.getByTestId("revoke-grant-grant-live-1").click();
  await permPanel.getByTestId("child-override-tool-input").fill("shell");
  await permPanel.getByTestId("child-override-add-btn").click();
  await permPanel.getByTestId("child-permission-save-btn").click();
  await expect(permPanel.getByTestId("child-permission-saved")).toContainText("4");
});
