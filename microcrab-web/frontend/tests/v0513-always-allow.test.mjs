import test from "node:test";
import assert from "node:assert/strict";
import {
  canAlwaysAllowPermission,
  setSimpleToolRule,
} from "../src/client/permissions.ts";
import { PermissionController } from "../src/state/store/permissions.ts";

if (typeof globalThis.window === "undefined") {
  globalThis.window = globalThis;
}

const allSupported = () => true;

function baseRequest(overrides = {}) {
  const now = Date.now();
  return {
    request_id: "req-1",
    parent_session_id: "parent-1",
    session_id: "parent-1",
    owning_session_id: "parent-1",
    call_id: "call-1",
    agent: "coding",
    mode: "build",
    tool: "shell",
    subject: { kind: "tool" },
    arguments: { command: "echo ok" },
    revision: 3,
    created_at_ms: now - 1000,
    expires_at_ms: now + 60_000,
    ...overrides,
  };
}

function createHarness({
  supports = allSupported,
  observer = false,
  handler,
} = {}) {
  const state = {
    sessionId: "parent-1",
    connection: "ws",
    permissionDecisions: [],
    permissionProposals: [],
    transcript: { pendingPermission: null },
  };
  const calls = [];
  const toasts = [];
  const controller = new PermissionController({
    getState: () => state,
    update: (partial) => Object.assign(state, partial),
    getLifecycle: () => 1,
    getClientTools: () => ({
      canInteract: !observer,
      sessionId: "parent-1",
      binding: { lease_id: "lease-1" },
    }),
    getSessionSocket: () => null,
    getApi: () => ({
      async request(method, params, sessionId) {
        calls.push({ method, params, sessionId });
        return await handler(method, params, sessionId);
      },
    }),
    supports,
    resetRoundLimits: () => {},
    toast: (text, kind) => toasts.push({ text, kind }),
  });
  return { state, calls, toasts, controller };
}

test("setSimpleToolRule deduplicates simple rule and appends allow at end", () => {
  const config = {
    overrides: [
      {
        agent: "coding",
        mode: "build",
        tool: { kind: "exact", value: "shell" },
        action: "deny",
      },
      {
        agent: "coding",
        mode: "build",
        tool: { kind: "exact", value: "read" },
        action: "allow",
      },
      {
        agent: "coding",
        mode: "build",
        tool: { kind: "exact", value: "shell" },
        args: [{ key: "command", kind: "prefix", value: "rm" }],
        action: "deny",
      },
    ],
    review: null,
    review_model: null,
    initialization: "allow",
  };

  const next = setSimpleToolRule(config, "coding", "build", "shell", "allow");
  assert.deepEqual(next.overrides, [
    config.overrides[1],
    config.overrides[2],
    {
      agent: "coding",
      mode: "build",
      tool: { kind: "exact", value: "shell" },
      action: "allow",
    },
  ]);
});

test("canAlwaysAllowPermission enforces conditional, init, forced-ask, and capability guards", () => {
  assert.equal(canAlwaysAllowPermission(baseRequest(), allSupported), true);
  assert.equal(
    canAlwaysAllowPermission(
      baseRequest({
        confirmation: {
          claim: "coding.plan.other-session",
          reason: "Confirm cross-session PLAN edit",
        },
      }),
      allSupported,
    ),
    false,
  );
  assert.equal(
    canAlwaysAllowPermission(
      baseRequest({
        subject: {
          kind: "agent_init",
          component: "coding",
          generation: 1,
          attempt: 1,
        },
      }),
      allSupported,
    ),
    false,
  );
  assert.equal(
    canAlwaysAllowPermission(baseRequest({ tool: "escalate" }), allSupported),
    false,
  );
  assert.equal(
    canAlwaysAllowPermission(baseRequest({ tool: "delegate" }), allSupported),
    false,
  );
  assert.equal(
    canAlwaysAllowPermission(
      baseRequest({
        tool: "send_message",
        arguments: { target: "peer", intent: "send", body: "hi" },
      }),
      allSupported,
    ),
    false,
  );
  assert.equal(
    canAlwaysAllowPermission(
      baseRequest({
        tool: "send_message",
        arguments: { target: "peer", intent: "read" },
      }),
      allSupported,
    ),
    true,
  );
  assert.equal(
    canAlwaysAllowPermission(
      baseRequest(),
      (method) => method !== "permission.set",
    ),
    false,
  );
  assert.equal(
    canAlwaysAllowPermission(
      baseRequest({ session_id: "child-1", owning_session_id: "child-1" }),
      (method) => method !== "session.child.permission.set",
    ),
    false,
  );
});

test("PermissionController.alwaysAllow updates parent policy without calling permission.reply and clears lock on settle", async () => {
  const { state, calls, controller } = createHarness({
    handler: async (method, params) => {
      if (method === "permission.get") {
        return {
          revision: 7,
          config: {
            overrides: [
              {
                agent: "coding",
                mode: "build",
                tool: { kind: "exact", value: "shell" },
                action: "deny",
              },
            ],
            review: null,
            review_model: null,
            initialization: "allow",
          },
        };
      }
      if (method === "permission.set") {
        assert.equal(params.expected_revision, 7);
        assert.deepEqual(params.overrides, [
          {
            agent: "coding",
            mode: "build",
            tool: { kind: "exact", value: "shell" },
            action: "allow",
          },
        ]);
        return { revision: 8, config: { overrides: params.overrides, review: null } };
      }
      throw new Error(`unexpected RPC method: ${method}`);
    },
  });

  await controller.refresh({
    parent_session_id: "parent-1",
    server_now_ms: Date.now(),
    requests: [baseRequest()],
  });
  assert.equal(state.transcript.pendingPermission.requests[0].canAlwaysAllow, true);

  await controller.alwaysAllow("req-1");
  assert.deepEqual(
    calls.map((entry) => entry.method),
    ["permission.get", "permission.set"],
  );
  assert.equal(state.transcript.pendingPermission.requests[0].submitting, true);
  assert.equal(state.transcript.pendingPermission.requests[0].disabled, true);

  controller.onPermissionSettled({
    request_id: "req-1",
    parent_session_id: "parent-1",
    decision: "allow",
    source: "user",
  });
  assert.equal(state.transcript.pendingPermission, null);
});

test("PermissionController.alwaysAllow recovers cleanly on permission.set failure", async () => {
  const { state, controller } = createHarness({
    handler: async (method) => {
      if (method === "permission.get") {
        return {
          revision: 4,
          config: { overrides: [], review: null, review_model: null, initialization: "allow" },
        };
      }
      if (method === "permission.set") {
        throw new Error("stale revision");
      }
      throw new Error(`unexpected RPC method: ${method}`);
    },
  });

  await controller.refresh({
    parent_session_id: "parent-1",
    server_now_ms: Date.now(),
    requests: [baseRequest()],
  });

  await assert.rejects(() => controller.alwaysAllow("req-1"), /stale revision/);
  assert.equal(state.transcript.pendingPermission.requests[0].submitting, false);
  assert.equal(state.transcript.pendingPermission.requests[0].disabled, false);
});

test("PermissionController.alwaysAllow routes child-owned requests through child policy and rejects read-only child", async () => {
  let editable = true;
  const { calls, controller } = createHarness({
    handler: async (method, params) => {
      if (method === "session.child.permission.get") {
        assert.equal(params.child_id, "child-1");
        return {
          revision: 11,
          editable,
          controlling_session_id: "parent-1",
          parent_session_id: "parent-1",
          child_id: "child-1",
          agent: "coding",
          status: "running",
          effective_permissions: { overrides: [], active_delegated_grants: [] },
          user_overrides: [],
          delegated_grants: [],
          recorded_decisions: [],
        };
      }
      if (method === "session.child.permission.set") {
        assert.equal(params.child_id, "child-1");
        assert.equal(params.expected_revision, 11);
        assert.deepEqual(params.revoke_grant_ids, []);
        assert.deepEqual(params.overrides, [
          {
            agent: "coding",
            mode: "build",
            tool: { kind: "exact", value: "shell" },
            action: "allow",
          },
        ]);
        return { revision: 12, editable: true };
      }
      throw new Error(`unexpected RPC method: ${method}`);
    },
  });

  await controller.refresh({
    parent_session_id: "parent-1",
    server_now_ms: Date.now(),
    requests: [baseRequest({ session_id: "child-1", owning_session_id: "child-1" })],
  });

  await controller.alwaysAllow("req-1");
  assert.deepEqual(
    calls.map((entry) => entry.method),
    ["session.child.permission.get", "session.child.permission.set"],
  );

  editable = false;
  await controller.refresh({
    parent_session_id: "parent-1",
    server_now_ms: Date.now(),
    requests: [baseRequest({ request_id: "req-2", session_id: "child-1", owning_session_id: "child-1" })],
  });
  await assert.rejects(() => controller.alwaysAllow("req-2"));
  assert.deepEqual(
    calls.map((entry) => entry.method),
    [
      "session.child.permission.get",
      "session.child.permission.set",
      "session.child.permission.get",
    ],
  );
});
