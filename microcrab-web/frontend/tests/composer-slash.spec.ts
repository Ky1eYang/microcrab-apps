import { expect, test } from "@playwright/test";
import { parseComposerSlashBatch } from "../src/state/composer-draft";
import { applyEvent, createTranscript } from "../src/client/projector";
import { validateExecutionHistory } from "../src/client/execution-history";
import type {
  NativeEvent,
  NativeOperation,
  SlashCatalogEntry,
} from "../src/client/types";

const SAMPLE_CATALOG: SlashCatalogEntry[] = [
  {
    name: "compact",
    canonical_name: "compact",
    owner: "server",
    description: "Compact session",
    usage: "/compact [instruction]",
    allow_while_busy: false,
  },
  {
    name: "status",
    canonical_name: "status",
    owner: "agent",
    agent_id: "universal",
    description: "Inspect agent runtime status",
    usage: "/status",
    allow_while_busy: true,
  },
  {
    name: "goal",
    canonical_name: "goal",
    owner: "agent",
    agent_id: "universal",
    description: "Set or clear goal completion judge",
    usage: "/goal <criteria|clear>",
    args: [{ name: "criteria", description: "Goal criteria", required: true }],
    allow_while_busy: false,
  },
];

test("parseComposerSlashBatch handles multi-slash, chips, paths, and guest-only composite guard", () => {
  // Standalone /compact preserves compaction instruction.
  expect(
    parseComposerSlashBatch("/compact preserve errors", false, [], SAMPLE_CATALOG),
  ).toEqual({
    kind: "server_compact",
    instruction: "preserve errors",
  });

  // Multi-slash + trailing body text composes into ordered agent invocations + user input.
  expect(
    parseComposerSlashBatch(
      "/status\n/goal implement oauth\nPlease inspect auth.ts and begin.",
      false,
      [],
      SAMPLE_CATALOG,
    ),
  ).toEqual({
    kind: "agent_batch",
    commands: [
      { command: "status", raw_args: "" },
      { command: "goal", raw_args: "implement oauth" },
    ],
    trailingText: "Please inspect auth.ts and begin.",
    allowWhileBusy: false,
  });

  // Selected chips compose cleanly before leading slash text + image attachments.
  expect(
    parseComposerSlashBatch(
      "/goal build ui\nCheck layout",
      true,
      [{ command: "status", raw_args: "" }],
      SAMPLE_CATALOG,
    ),
  ).toEqual({
    kind: "agent_batch",
    commands: [
      { command: "status", raw_args: "" },
      { command: "goal", raw_args: "build ui" },
    ],
    trailingText: "Check layout",
    allowWhileBusy: false,
  });

  // Busy-capable single/multi read-only command without user input stays allowWhileBusy.
  expect(
    parseComposerSlashBatch("/status", false, [], SAMPLE_CATALOG),
  ).toEqual({
    kind: "agent_batch",
    commands: [{ command: "status", raw_args: "" }],
    trailingText: "",
    allowWhileBusy: true,
  });

  // Unix filesystem paths and mid-body slashes are never misparsed as slash commands.
  expect(
    parseComposerSlashBatch("/etc/hosts\nPlease read /api/v1/ws", false, [], SAMPLE_CATALOG),
  ).toEqual({ kind: "none" });
  expect(
    parseComposerSlashBatch("Check /status without leading slash", false, [], SAMPLE_CATALOG),
  ).toEqual({ kind: "none" });

  // Multi-slash or slash + user_input combining /compact, /undo, /redo, /rollback, or unknown fails explicitly.
  for (const bad of ["compact", "undo", "redo", "rollback", "unknown"]) {
    expect(
      parseComposerSlashBatch(`/status\n/${bad}`, false, [], SAMPLE_CATALOG),
    ).toEqual({
      kind: "unsupported_batch",
      name: bad,
    });
  }
  expect(
    parseComposerSlashBatch("/compact\nwith trailing text", false, [], SAMPLE_CATALOG),
  ).toEqual({
    kind: "unsupported_batch",
    name: "compact",
  });
});

test("projector places completed ephemeral session.slash control output without touching canonical messages", () => {
  const transcript = createTranscript();
  const receipt: NativeOperation = {
    version: 1,
    id: "op-slash-1",
    session_id: "sess-1",
    owner: "owner",
    method: "session.slash",
    payload_hash: "h1",
    status: "completed",
    result: {
      slash: {
        epoch_id: 1,
        turn_id: 2,
        command: "status",
        raw_args: "",
        output: "Mode: plan | Goal: ship v0.7",
        visibility: "ephemeral",
        rejected: false,
        llm_calls: 0,
        tokens_used: 0,
      },
    },
    revision: 1,
    created_at_ms: 100,
    updated_at_ms: 101,
  };
  const event: NativeEvent = {
    v: 1,
    type: "event",
    subscription_id: "sub-1",
    generation: "g1",
    sequence: 1,
    session_id: "sess-1",
    event: "turn",
    data: receipt,
  };
  applyEvent(transcript, event);
  const notice = transcript.blocks.find(
    (b) => b.messageId === "slash-notice-op-slash-1",
  );
  expect(notice).toBeTruthy();
  expect(notice?.payload.text).toBe("Mode: plan | Goal: ship v0.7");
  expect(notice?.stream).toBe("complete");
});

test("validateExecutionHistory accepts agent_lifecycle subjects with empty tool and rejects malformed subjects", () => {
  const digest = "a".repeat(64);
  const validRows = [
    {
      execution_id: 1,
      session_id: "sess-1",
      call_id: `agent-init:1:${digest}`,
      tool: "",
      agent: "coding",
      mode: "build",
      status: "succeeded",
      capabilities: { input: false },
      subject: { kind: "agent_init", component: digest, generation: 1, attempt: 1 },
    },
    {
      execution_id: 2,
      session_id: "sess-1",
      call_id: `agent-lifecycle:1:${digest}`,
      tool: "",
      agent: "coding",
      mode: "build",
      status: "succeeded",
      capabilities: { input: false },
      subject: { kind: "agent_lifecycle", component: digest, event: "before_turn_complete" },
    },
  ];
  expect(() => validateExecutionHistory(validRows, "sess-1")).not.toThrow();

  expect(() =>
    validateExecutionHistory(
      [
        {
          ...validRows[1],
          subject: { kind: "agent_lifecycle", component: digest, event: "" },
        },
      ],
      "sess-1",
    ),
  ).toThrow(/subject\.event/);

  expect(() =>
    validateExecutionHistory(
      [
        {
          ...validRows[1],
          subject: { kind: "tool" },
        },
      ],
      "sess-1",
    ),
  ).toThrow(/tool: expected nonempty string/);

  expect(() =>
    validateExecutionHistory(
      [
        {
          ...validRows[1],
          subject: { kind: "unexpected_kind" },
        },
      ],
      "sess-1",
    ),
  ).toThrow(/unknown invocation subject/);
});

test("control_model events drive waiting, thinking, deciding, and auto-clear on settlement", () => {
  const transcript = createTranscript();
  const base = {
    v: 1 as const,
    type: "event" as const,
    subscription_id: "sub-1",
    generation: "g1",
    session_id: "sess-1",
  };

  // Accepted session.slash marks slashPending and foreground turn lifecycle active.
  applyEvent(transcript, {
    ...base,
    sequence: 1,
    event: "turn",
    data: {
      version: 1,
      id: "op-slash-2",
      session_id: "sess-1",
      owner: "owner",
      method: "session.slash",
      payload_hash: "h2",
      status: "accepted",
      result: null,
      revision: 0,
      created_at_ms: 100,
      updated_at_ms: 100,
    },
  });
  expect(transcript.slashPending).toBe(true);
  expect(transcript.turnLifecycle?.activeOperationIds).toContain("op-slash-2");

  // control_model started -> waiting
  applyEvent(transcript, {
    ...base,
    sequence: 2,
    event: "control_model",
    data: {
      phase: "started",
      call_id: "dec-call-1",
      kind: "decision",
      backend: "generated",
      model: "grok-4.7",
      operation_id: "op-slash-2",
    },
  });
  expect(transcript.controlModelActivity?.phase).toBe("waiting");
  expect(transcript.controlModelActivity?.model).toBe("grok-4.7");
  expect(transcript.controlModelActivity?.thinking).toBe("");

  // reasoning_delta -> thinking with streamed text
  applyEvent(transcript, {
    ...base,
    sequence: 3,
    event: "control_model",
    data: {
      phase: "reasoning_delta",
      call_id: "dec-call-1",
      operation_id: "op-slash-2",
      text: "Evaluating user intent... ",
    },
  });
  applyEvent(transcript, {
    ...base,
    sequence: 4,
    event: "control_model",
    data: {
      phase: "reasoning_delta",
      call_id: "dec-call-1",
      operation_id: "op-slash-2",
      text: "preparing JSON.",
    },
  });
  expect(transcript.controlModelActivity?.phase).toBe("thinking");
  expect(transcript.controlModelActivity?.thinking).toBe(
    "Evaluating user intent... preparing JSON.",
  );

  // deciding -> retains thinking while signaling transition
  applyEvent(transcript, {
    ...base,
    sequence: 5,
    event: "control_model",
    data: {
      phase: "deciding",
      call_id: "dec-call-1",
      operation_id: "op-slash-2",
    },
  });
  expect(transcript.controlModelActivity?.phase).toBe("deciding");
  expect(transcript.controlModelActivity?.thinking).toBe(
    "Evaluating user intent... preparing JSON.",
  );

  // settled -> auto-clears ephemeral preview without touching canonical blocks
  applyEvent(transcript, {
    ...base,
    sequence: 6,
    event: "control_model",
    data: {
      phase: "settled",
      call_id: "dec-call-1",
      operation_id: "op-slash-2",
    },
  });
  expect(transcript.controlModelActivity).toBeNull();
  expect(transcript.blocks).toHaveLength(0);
});

test("overlapping session.slash ops track pendingSlashOps accurately and preserve delta kind", () => {
  const transcript = createTranscript();
  const base = {
    v: 1 as const,
    type: "event" as const,
    subscription_id: "sub-1",
    generation: "g1",
    session_id: "sess-1",
  };

  applyEvent(transcript, {
    ...base,
    sequence: 1,
    event: "turn",
    data: {
      version: 1,
      id: "op-slash-a",
      session_id: "sess-1",
      owner: "owner",
      method: "session.slash",
      payload_hash: "ha",
      status: "running",
      result: null,
      revision: 0,
      created_at_ms: 100,
      updated_at_ms: 100,
    },
  });
  applyEvent(transcript, {
    ...base,
    sequence: 2,
    event: "turn",
    data: {
      version: 1,
      id: "op-slash-b",
      session_id: "sess-1",
      owner: "owner",
      method: "session.slash",
      payload_hash: "hb",
      status: "running",
      result: null,
      revision: 0,
      created_at_ms: 101,
      updated_at_ms: 101,
    },
  });
  expect(transcript.slashPending).toBe(true);
  expect(transcript.pendingSlashOps).toEqual(["op-slash-a", "op-slash-b"]);

  // reasoning_delta arriving before started retains generate kind and leaves unknown backend unset.
  applyEvent(transcript, {
    ...base,
    sequence: 3,
    event: "control_model",
    data: {
      phase: "reasoning_delta",
      call_id: "gen-call-1",
      kind: "generate",
      operation_id: "op-slash-a",
      text: "Drafting...",
    },
  });
  expect(transcript.controlModelActivity?.kind).toBe("generate");
  expect(transcript.controlModelActivity?.backend).toBeUndefined();

  // Completing op-slash-b must not clear op-slash-a's pending state or controlModelActivity.
  applyEvent(transcript, {
    ...base,
    sequence: 4,
    event: "turn",
    data: {
      version: 1,
      id: "op-slash-b",
      session_id: "sess-1",
      owner: "owner",
      method: "session.slash",
      payload_hash: "hb",
      status: "completed",
      result: null,
      revision: 1,
      created_at_ms: 101,
      updated_at_ms: 102,
    },
  });
  expect(transcript.slashPending).toBe(true);
  expect(transcript.pendingSlashOps).toEqual(["op-slash-a"]);
  expect(transcript.controlModelActivity?.callId).toBe("gen-call-1");

  // Completing op-slash-a clears both slashPending and its matching controlModelActivity.
  applyEvent(transcript, {
    ...base,
    sequence: 5,
    event: "turn",
    data: {
      version: 1,
      id: "op-slash-a",
      session_id: "sess-1",
      owner: "owner",
      method: "session.slash",
      payload_hash: "ha",
      status: "completed",
      result: null,
      revision: 2,
      created_at_ms: 100,
      updated_at_ms: 103,
    },
  });
  expect(transcript.slashPending).toBe(false);
  expect(transcript.pendingSlashOps).toEqual([]);
  expect(transcript.controlModelActivity).toBeNull();
});
