import { createBlock } from "./create-block";
import { composeDisplayGraph, observeDisplayGraph } from "./display-graph";
import { CommandError } from "./errors";
import type { NativeDisplayBlockPage, NativeDisplayBlockSlice, NativeDisplayMessageEvidence, NativeMessage, Transcript } from "./types";

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

export async function readDisplayWindow(
  lineage: string,
  current: () => boolean,
  fetchPage: (cursor: NativeDisplayBlockPage["next_cursor"]) => Promise<NativeDisplayBlockPage>,
  apply: (blocks: NativeDisplayBlockSlice[], coverage: "available" | "unavailable", evidence: NativeDisplayBlockPage["messages"]) => void,
): Promise<void> {
  let cursor: NativeDisplayBlockPage["next_cursor"] = null;
  let partial: { blockId: string; total: number; consumed: number; parts: string[]; stamp: NativeDisplayBlockSlice["stamp"] } | undefined;
  let delay = 24;
  let coverage: "available" | "unavailable" = "available";
  while (current()) {
    let reply: NativeDisplayBlockPage;
    try {
      reply = await fetchPage(cursor);
    } catch (error) {
      if (!(error instanceof CommandError) || !["busy", "capacity"].includes(error.code)) throw error;
      await new Promise((resolve) => setTimeout(resolve, delay));
      delay = Math.min(500, delay * 2);
      continue;
    }
    if (!current() || reply.history_lineage !== lineage) return;
    if (reply.coverage === "preparing") {
      await new Promise((resolve) => setTimeout(resolve, delay));
      delay = Math.min(500, delay * 2);
      continue;
    }
    if (reply.coverage === "unavailable") coverage = "unavailable";
    const complete: NativeDisplayBlockSlice[] = [];
    for (const slice of reply.blocks) {
      const size = encoder.encode(slice.text).byteLength;
      if (!Number.isSafeInteger(slice.offset) || !Number.isSafeInteger(slice.total_bytes) ||
        !Number.isSafeInteger(slice.revision) || slice.offset < 0 ||
        slice.offset + size > slice.total_bytes ||
        (partial ? partial.blockId !== slice.block.block_id || partial.total > slice.total_bytes : slice.offset !== 0)) {
        throw new Error("Invalid Session display block boundary");
      }
      if (partial && partial.consumed !== slice.offset)
        throw new Error("Session display block has a content gap");
      const consumed = slice.offset + size;
      if (consumed === slice.total_bytes) {
        partial?.parts.push(slice.text);
        complete.push({ ...slice, offset: 0, text: partial ? partial.parts.join("") : slice.text,
          stamp: partial?.stamp ?? slice.stamp });
        partial = undefined;
      } else {
        partial ??= { blockId: slice.block.block_id, total: slice.total_bytes, consumed: 0, parts: [], stamp: slice.stamp };
        partial.total = slice.total_bytes;
        partial.consumed = consumed;
        partial.parts.push(slice.text);
      }
    }
    if (complete.length || !reply.next_cursor || reply.messages) apply(complete, coverage, reply.messages);
    const next = reply.next_cursor;
    if (!next) {
      if (partial) throw new Error("Incomplete Session display block");
      return;
    }
    if (cursor?.block_id === next.block_id && cursor.offset >= next.offset)
      throw new Error("Session display continuation did not advance");
    cursor = next;
    // The user requested this window. Yield before fetching more of its bodies.
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

export function mergeDisplayMessage(message: NativeMessage, evidence?: NativeDisplayMessageEvidence): NativeMessage {
  if (!evidence || (message.canonical_source_id && message.canonical_source_id !== evidence.canonical_source_id)) return message;
  const { calls, ...fields } = evidence;
  return { ...fields, ...message,
    tool_calls: calls ? message.tool_calls.map((call, slot) => {
      const exact = calls.find((item) => item.slot === slot && item.call_id === call.id);
      if (!exact || (call.execution_id && call.execution_id !== exact.execution_id)) return call;
      return { ...call, execution_id: exact.execution_id,
        execution_status: call.execution_status ?? exact.execution_status ?? undefined };
    }) : message.tool_calls,
  };
}

export function retainSettledReasoning(transcript: Transcript): void {
  if (!transcript.settledReasoning?.size) return;
  const inserted = new Set<string>();
  const blocks = [...transcript.settledReasoning.values()];
  const groups = new Map<string, NativeDisplayBlockSlice[]>();
  for (const slice of blocks.sort((a, b) => a.block.sequence - b.block.sequence)) {
    if (!slice.message_id) continue;
    const group = groups.get(slice.message_id) ?? [];
    group.push(slice);
    groups.set(slice.message_id, group);
  }
  const existing = new Set(transcript.blocks.filter((block) => block.displayGraphId && block.payload.text).map((block) => block.id));
  transcript.blocks = transcript.blocks.filter((block) => !transcript.settledReasoning!.has(block.id) || block.displayGraphId).flatMap((row) => {
    const selected = groups.get(row.messageId);
    const sessionId = row.sessionId;
    if (!sessionId || !selected || inserted.has(row.messageId)) return [row];
    inserted.add(row.messageId);
    return [...selected.filter((slice) => !existing.has(slice.block.block_id)).map((slice) => {
      const reason = createBlock(sessionId, row.messageId, slice.block.block_id, "reasoning");
      reason.id = slice.block.block_id;
      reason.position = row.position;
      reason.canonicalSourceId = row.canonicalSourceId;
      reason.payload.text = slice.text;
      reason.validated = true;
      return reason;
    }), row];
  });
}

/** Merge certified prefixes by byte offset, preserving any later live suffix. */
export function applyDisplayWindow(transcript: Transcript, sessionId: string, blocks: NativeDisplayBlockSlice[]): void {
  let repaired: NativeDisplayBlockSlice | undefined;
  for (const slice of blocks) {
    const identity = slice.block;
    if (slice.message_id) {
      transcript.settledReasoningSession = sessionId;
      const rows = transcript.settledReasoning ??= new Map();
      if ((rows.get(identity.block_id)?.revision ?? -1) <= slice.revision)
        rows.set(identity.block_id, slice);
      continue;
    }
    const stamp = slice.stamp;
    observeDisplayGraph(transcript, sessionId, {
      phase: "preview_repair",
      call_id: stamp?.call_id ?? identity.attempt_id,
      operation_id: stamp?.operation_id,
      epoch: stamp?.epoch ?? 0,
      turn: stamp?.turn ?? null,
      round: stamp?.round ?? null,
      name: stamp?.tool_name,
      id: stamp?.tool_id,
      display_block: identity,
    }, slice.revision, identity.attempt_id, false);
    const node = transcript.displayGraph?.nodes[identity.block_id];
    if (!node || node.identity.content_ref !== identity.content_ref) continue;
    const prefix = encoder.encode(slice.text);
    const suffix: Record<number, string> = {};
    for (const [offset, body] of Object.entries(node.chunks)) {
      const start = Number(offset);
      if (start >= prefix.length) suffix[start] = body;
      else {
        const bytes = encoder.encode(body);
        if (start + bytes.length > prefix.length)
          suffix[prefix.length] = decoder.decode(bytes.subarray(prefix.length - start));
      }
    }
    node.chunks = { 0: slice.text, ...suffix };
    node.contentObserved = true;
    node.invalid = false;
    if (!repaired || repaired.revision < slice.revision ||
      (repaired.revision === slice.revision && repaired.block.sequence < slice.block.sequence)) repaired = slice;
  }
  if (repaired) {
    observeDisplayGraph(transcript, sessionId, {
      phase: "preview_repair", call_id: repaired.block.attempt_id, epoch: 0, turn: null, round: null,
      display_head: { selected_block_id: repaired.block.block_id },
    }, repaired.revision, repaired.block.attempt_id, false);
    composeDisplayGraph(transcript);
  }
  retainSettledReasoning(transcript);
}
