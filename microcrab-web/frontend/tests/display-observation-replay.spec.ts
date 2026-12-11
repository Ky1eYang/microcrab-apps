import { applyDisplayWindow, readDisplayWindow } from "../src/client/display-window";
import { binding, chunk, terminal } from "./display-graph-inputs";
import { expect, test } from "@playwright/test";
import {
  applySnapshot,
  applyEvent,
  replayDisplayObservations,
} from "../src/client/projector";
import { childTranscript } from "../src/features/childTranscript";
import type {
  NativeChildDetail,
  NativeDisplayBlockSlice,
  NativeDisplayRecord,
  NativeSnapshot,
} from "../src/client/types";
import { nativeBackend, nativeSnapshot } from "./native-fixture";

const identity = {
  call_id: "durable-call",
  operation_id: "durable-operation",
  epoch: 0,
  turn: 1,
  round: 1,
};
const record = (
  sequence: number,
  phase: string,
  text = "",
): NativeDisplayRecord => ({
  sequence,
  attempt_id: "durable-attempt",
  event: { ...identity, phase, text },
});
function snapshot(lineage = "archive-A", id = "s1"): NativeSnapshot {
  const value = structuredClone(nativeSnapshot);
  value.session.id = id;
  value.messages[0].position = { epoch: 0, turn: 1, round: 0 };
  value.messages[1].position = { epoch: 0, turn: 1, round: 1 };
  value.history_view = {
    lineage,
    epoch: 0,
    start_cursor: 0,
    end_cursor: 2,
    message_count: 2,
    turns: [],
  };
  return value;
}

test("archive replay orders overlapping live/replayed UTF-8 chunks without duplicating canonical answer or request facts", () => {
  const source = snapshot();
  const before = JSON.stringify(source);
  const transcript = applySnapshot(source);
  const text = "思考完整正文".repeat(20000) + "COMPLETE_UTF8_TAIL";
  const records = [
    record(1, "started"),
    record(2, "reasoning_delta", text.slice(0, 50000)),
    record(3, "reasoning_delta", text.slice(50000)),
    record(4, "validated", "Not a replacement canonical answer"),
  ];
  applyEvent(transcript, {
    v: 1,
    type: "event",
    subscription_id: "s",
    generation: "g",
    sequence: 1,
    session_id: "s1",
    event: "model_observation",
    data: {
      ...records[2].event,
      live_revision: 3,
      attempt_id: "durable-attempt",
    },
  });
  replayDisplayObservations(transcript, "s1", records);
  replayDisplayObservations(transcript, "s1", records);
  expect(
    transcript.blocks
      .filter((block) => block.kind === "reasoning")
      .map((block) => ({ text: block.payload.text, stream: block.stream })),
  ).toEqual([{ text, stream: "complete" }]);
  expect(
    transcript.blocks
      .filter((block) => block.kind === "text")
      .map((block) => block.payload.text),
  ).toEqual(source.messages.map((message) => message.text));
  expect(JSON.stringify(source)).toBe(before);
  const refreshed = applySnapshot(source, transcript);
  expect(
    refreshed.blocks
      .filter((block) => block.kind === "reasoning")
      .map((block) => block.payload.text),
  ).toEqual([text]);
});

test("a validated suffix remains incomplete until missing UTF-8 prefix is replayed", () => {
  const transcript = applySnapshot(snapshot());
  const prefix = "前缀";
  const suffix = "正文";
  replayDisplayObservations(transcript, "s1", [
    {
      ...record(3, "reasoning_delta", suffix),
      event: {
        ...record(3, "reasoning_delta", suffix).event,
        stream_offset: 6,
      },
    },
    {
      ...record(4, "validated"),
      event: { ...record(4, "validated").event, reasoning_bytes: 12 },
    },
  ]);
  expect(
    transcript.blocks.find((block) => block.kind === "reasoning")?.stream,
  ).toBe("stopped");
  replayDisplayObservations(transcript, "s1", [
    {
      ...record(2, "reasoning_delta", prefix),
      event: {
        ...record(2, "reasoning_delta", prefix).event,
        stream_offset: 0,
      },
    },
  ]);
  const block = transcript.blocks.find((item) => item.kind === "reasoning")!;
  expect(block.stream).toBe("complete");
  expect(block.payload.text).toBe(prefix + suffix);
});

test("a committed answer restores every text byte after preview shedding", () => {
  const source = snapshot();
  const answer = source.messages[1];
  answer.canonical_source_id = "committed-answer";
  answer.text = "完整 UTF-8 answer";
  answer.parts = [{ type: "text", text: answer.text }];
  const transcript = applySnapshot(source);
  const bytes = new TextEncoder().encode(answer.text).byteLength;
  replayDisplayObservations(transcript, "s1", [
    chunk(1, "answer-prefix", null, "text", "完整"),
    terminal(2, 0, bytes),
    binding(3, ["answer-prefix"], answer),
  ]);
  expect(transcript.blocks.filter((row) => row.role === "assistant" && row.kind === "text")
    .map((row) => ({ text: row.payload.text, state: row.stream })))
    .toEqual([{ text: answer.text, state: "complete" }]);
});

test("same positions on a sibling or another Session never borrow archived reasoning", () => {
  const original = applySnapshot(snapshot());
  replayDisplayObservations(original, "s1", [
    record(1, "reasoning_delta", "PRIVATE_BRANCH_A"),
    record(2, "invalidated"),
  ]);
  expect(
    original.blocks.find((block) => block.kind === "reasoning")?.stream,
  ).toBe("stopped");
  const sibling = applySnapshot(snapshot("archive-sibling"), original);
  expect(sibling.blocks.some((block) => block.kind === "reasoning")).toBe(
    false,
  );
  const other = applySnapshot(snapshot("archive-B", "s2"), original);
  expect(other.blocks.some((block) => block.kind === "reasoning")).toBe(false);
});

test("authorized child records restore under child identity and retain parent request-audit scope", () => {
  const child: NativeChildDetail = {
    id: "child-1",
    name: "worker",
    status: "completed",
    availability: "persisted",
    parent_session_id: "s1",
    messages: snapshot().messages,
    history_view: snapshot("child-lineage").history_view,
    next_cursor: null,
    messages_truncated: false,
    receipt: null,
    usage: null,
    executions: [],
    history: null,
    display_blocks: [completeBlock(snapshot().messages[1].id, "CHILD_ONLY")],
  };
  const original = JSON.stringify(child.messages);
  const transcript = childTranscript(child);
  const thought = transcript.blocks.find(
    (block) => block.kind === "reasoning",
  )!;
  expect(thought.payload.text).toBe("CHILD_ONLY");
  expect(thought.sessionId).toBe("child-1");
  expect(thought.payload.auditScope).toEqual({
    parentId: "s1",
    childId: "child-1",
  });
  expect(JSON.stringify(child.messages)).toBe(original);
});

test("unavailable archive is visible while canonical answer remains readable", async ({
  page,
}) => {
  const backend = await nativeBackend(page);
  Object.assign(backend.snapshot(), snapshot(), {
    display: { high_water: 0, coverage: "unavailable" },
  });
  await page.goto("/#session/s1");
  await expect(page.getByTestId("conversation-display-coverage")).toContainText(
    "思考记录暂不可用",
  );
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
});

function completeBlock(messageId: string, text: string): NativeDisplayBlockSlice {
  const frame = chunk(1, "saved-reasoning", null, "reasoning", text);
  return { block: frame.event.display_block as NativeDisplayBlockSlice["block"],
    message_id: messageId, text, offset: 0, total_bytes: new TextEncoder().encode(text).length,
    revision: 1, stamp: null };
}

test("assembled previous-window evidence does not regress a newer displayed body", () => {
  const source = snapshot();
  const transcript = applySnapshot(source);
  const id = source.messages[1].id;
  applyDisplayWindow(transcript, "s1", [{ ...completeBlock(id, "new"), revision: 2 }]);
  applyDisplayWindow(transcript, "s1", [completeBlock(id, "old")]);
  expect(transcript.blocks.filter((b) => b.kind === "reasoning").map((b) => b.payload.text)).toEqual(["new"]);
  expect(applySnapshot(snapshot("sibling"), transcript).blocks.some((b) => b.kind === "reasoning")).toBe(false);
});

test("the display reader commits a UTF-8 body only after its exact continuation", async () => {
  const block = { ...completeBlock("m2", "思考"), total_bytes: 6 };
  const rendered: string[] = [];
  const seen: unknown[] = [];
  await readDisplayWindow("one", () => true, async (cursor) => {
    expect(rendered).toEqual([]);
    seen.push(cursor);
    return cursor ? { history_lineage: "one", coverage: "available", next_cursor: null, blocks: [{ ...block, offset: 3, text: "考" }] }
      : { history_lineage: "one", coverage: "available", next_cursor: { block_id: block.block.block_id, offset: 3 }, blocks: [{ ...block, text: "思" }] };
  }, (blocks) => rendered.push(...blocks.map((item) => item.text)));
  expect(seen).toEqual([null, { block_id: block.block.block_id, offset: 3 }]);
  expect(rendered).toEqual(["思考"]);
});

test("opening latest reads only its loaded block identities and reconnects without a history watermark", async ({ page }) => {
  const reads: unknown[] = [];
  const backend = await nativeBackend(page, { sessionCommand: (command) => {
    if (command.method !== "display.blocks") return;
    reads.push(command.params.message_ids);
    return { data: { history_lineage: "archive-A", coverage: "available", next_cursor: null,
      blocks: [completeBlock(snapshot().messages[1].id, "Assembled thought")] } };
  } });
  Object.assign(backend.snapshot(), snapshot(), { display: { high_water: 41038, coverage: "available" } });
  await page.goto("/#session/s1");
  await expect.poll(() => reads.length).toBe(1);
  expect(reads[0]).toEqual(snapshot().messages.map((message) => message.id));
  await expect(page.getByText("历史回答", { exact: true })).toBeVisible();
  expect(backend.commands.filter((command) => command.method === "session.blocks")).toHaveLength(0);
});
