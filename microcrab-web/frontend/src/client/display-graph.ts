import { isDirectUserSource } from "./input-source";
import { messageBlocks } from "./native-message-blocks";
import { createBlock } from "./create-block";
import { settledToolStatus } from "./tool-outcome";
import {
  responseCompletionTime,
  responseHistoryScope,
  responseIdentity,
} from "./response-completion";
import {
  callOccurrenceKey,
  mergeDisplayExecution,
  preferDisplayExecution,
  resultOccurrenceKey,
} from "./tool-execution-display";
import type { Block, NativeDisplayObservation, Transcript } from "./types";

/** Immutable display identity. Bodies grow through byte-addressed observations;
 * Context publication and provider completion never revoke this ownership. */
export interface DisplayBlockIdentity {
  block_id: string;
  parent_block_id: string | null;
  block_type: string;
  content_ref: string;
  sequence: number;
  attempt_id: string;
  stream_key: string;
  timestamp_ms?: number;
}
export interface DisplayGraphNode {
  identity: DisplayBlockIdentity;
  /** Replaced before observation mutation; includes content, metadata and terminal facts. */
  revision?: number;
  block: Block;
  chunks: Record<number, string>;
  toolCallId?: string;
  toolName?: string;
  contentObserved?: boolean;
  canonical?: {
    canonical_message_id: string;
    canonical_source_id: string;
    message: import("./types").NativeMessage;
  };
  canonicalResponseScope?: string;
  terminal?: "validated" | "invalidated";
  invalid?: boolean;
}
export interface DisplayGraphState {
  sessionId: string;
  nodes: Record<string, DisplayGraphNode>;
  bindings?: Record<
    string,
    {
      canonical_message_id: string;
      canonical_source_id: string;
      tool_call_ids: string[];
      producer_block_ids: string[];
      message: import("./types").NativeMessage;
      completion?: { time: number; scope: string };
    }
  >;
  remaps?: Record<
    string,
    {
      canonical_message_id: string;
      message: import("./types").NativeMessage;
      completion?: { time: number; scope: string };
    }
  >;
  terminalSequences?: Record<string, number>;
  terminalTotals?: Record<string, { reasoning?: number; text?: number }>;
  stopReasons?: Record<string, { reason?: string; detail?: string }>;
  terminals?: Record<string, "validated" | "invalidated">;
  selectedHead?: string | null;
  selectionKnown?: boolean;
  selectionSequence: number;
  incomplete: boolean;
  windowApplied?: boolean;
}
export interface DisplayGraphEnvelope {
  selected_head: string | null;
  selection_known?: boolean;
  revision: number;
  nodes: DisplayBlockIdentity[];
  complete: boolean;
}

interface Body {
  text: string;
  bytes: number;
  contiguous: boolean;
  present: boolean;
}
interface GraphWork {
  dirty: Set<string>;
  structural: boolean;
  blocks?: Block[];
  indexes: Map<string, number>;
  attempts: Map<string, Set<string>>;
  bindingAttempts: Map<string, string>;
  selected: Set<string>;
  connected?: boolean;
  status?: Transcript["sessionStatus"];
}
const work = new WeakMap<DisplayGraphState, GraphWork>();
const bodies = new WeakMap<DisplayGraphNode, Body>();
const canonicalRows = new WeakMap<
  import("./types").NativeMessage,
  Map<string, Block[]>
>();
function cachedMessageBlocks(
  sessionId: string,
  message: import("./types").NativeMessage,
  apiBase: string,
): Block[] {
  let scopes = canonicalRows.get(message);
  if (!scopes) canonicalRows.set(message, (scopes = new Map()));
  const key = JSON.stringify([sessionId, apiBase]);
  let rows = scopes.get(key);
  if (!rows)
    scopes.set(key, (rows = messageBlocks(sessionId, message, apiBase)));
  return rows.map((row) => ({
    ...row,
    payload: { ...row.payload },
    tool: row.tool ? { ...row.tool } : row.tool,
  }));
}
/** Deterministic work evidence, no bodies or runtime diagnostics. */
export const displayProjectionWork = {
  compositions: 0,
  full: 0,
  nodeBodies: 0,
  liveNodes: 0,
};
function dirtyGraph(graph: DisplayGraphState): GraphWork {
  let value = work.get(graph);
  if (!value) {
    value = {
      dirty: new Set(),
      structural: true,
      indexes: new Map(),
      attempts: new Map(),
      bindingAttempts: new Map(
        Object.entries(graph.bindings ?? {}).map(([attempt, binding]) => [
          binding.canonical_source_id,
          attempt,
        ]),
      ),
      selected: new Set(),
    };
    for (const node of Object.values(graph.nodes)) {
      const id = node.identity.attempt_id;
      let ids = value.attempts.get(id);
      if (!ids) value.attempts.set(id, (ids = new Set()));
      ids.add(node.identity.block_id);
    }
    work.set(graph, value);
  }
  return value;
}
function nodeBody(node: DisplayGraphNode): Body {
  const known = bodies.get(node);
  if (known) return known;
  displayProjectionWork.nodeBodies++;
  let expected = 0;
  let contiguous = true;
  const chunks = Object.entries(node.chunks).sort(
    ([a], [b]) => Number(a) - Number(b),
  );
  for (const [offset, text] of chunks) {
    if (Number(offset) !== expected) contiguous = false;
    expected = Number(offset) + new TextEncoder().encode(text).byteLength;
  }
  const result = {
    text: chunks.map(([, text]) => text).join(""),
    bytes: expected,
    contiguous: contiguous && !node.invalid,
    present: chunks.length > 0 || node.contentObserved === true,
  };
  bodies.set(node, result);
  return result;
}
export function hasDisplayAttempt(
  graph: DisplayGraphState | undefined,
  attempt: string,
): boolean {
  return !!graph && dirtyGraph(graph).attempts.has(attempt);
}
export function copyDisplayNodeBlock(
  node: DisplayGraphNode,
  block: Block,
): DisplayGraphNode {
  const replacement = { ...node, block };
  const cached = bodies.get(node);
  if (cached) bodies.set(replacement, cached);
  return replacement;
}
export function cloneDisplayGraph(graph: DisplayGraphState): DisplayGraphState {
  return {
    ...graph,
    nodes: { ...graph.nodes },
    bindings: { ...graph.bindings },
    remaps: { ...graph.remaps },
    terminalSequences: { ...graph.terminalSequences },
    terminalTotals: { ...graph.terminalTotals },
    stopReasons: { ...graph.stopReasons },
    terminals: { ...graph.terminals },
  };
}

function identity(value: unknown): DisplayBlockIdentity | null {
  if (!value || typeof value !== "object") return null;
  const node = value as DisplayBlockIdentity;
  return typeof node.block_id === "string" &&
    !!node.block_id &&
    (node.parent_block_id === null ||
      typeof node.parent_block_id === "string") &&
    node.parent_block_id !== node.block_id &&
    typeof node.block_type === "string" &&
    !!node.block_type &&
    typeof node.attempt_id === "string" &&
    !!node.attempt_id &&
    typeof node.stream_key === "string" &&
    !!node.stream_key &&
    node.content_ref === `display:${node.block_id}` &&
    Number.isSafeInteger(node.sequence) &&
    node.sequence > 0
    ? node
    : null;
}

/** Consume only producer-assigned identity. Legacy observations retain their
 * separate fallback; no canonical identity is inferred from request coordinates. */
export function observeDisplayGraph(
  transcript: Transcript,
  sessionId: string,
  event: NativeDisplayObservation,
  sequence: number,
  attemptId?: string,
  compose = true,
): boolean {
  const source = identity(event.display_block);
  const head = event.display_head as
    | {
        previous_block_id?: string | null;
        selected_block_id?: string | null;
      }
    | undefined;
  if (
    !source &&
    !head &&
    !transcript.displayGraph &&
    !["display_binding", "display_fork_remap"].includes(event.phase) &&
    !(
      attemptId &&
      (event.phase === "validated" || event.phase === "invalidated")
    )
  )
    return false;
  let graph = transcript.displayGraph;
  if (!graph || graph.sessionId !== sessionId) {
    graph = { sessionId, nodes: {}, selectionSequence: 0, incomplete: false };
    transcript.displayGraph = graph;
  }
  if (event.phase === "display_fork_remap") {
    if (
      event.target_session_id === sessionId &&
      Array.isArray(event.mappings)
    ) {
      for (const value of event.mappings) {
        if (!value || typeof value !== "object") continue;
        const mapping = value as {
          canonical_source_id?: string;
          canonical_message_id?: string;
          message?: import("./types").NativeMessage;
        };
        if (
          typeof mapping.canonical_source_id === "string" &&
          typeof mapping.canonical_message_id === "string" &&
          mapping.message?.id === mapping.canonical_message_id &&
          mapping.message.canonical_source_id === mapping.canonical_source_id
        ) {
          const prior = graph.remaps?.[mapping.canonical_source_id];
          const time =
            mapping.message.role === "assistant"
              ? responseCompletionTime(mapping.message.response_completed_at_ms)
              : undefined;
          const incoming =
            time === undefined
              ? undefined
              : { time, scope: responseHistoryScope(transcript.historyView) };
          (graph.remaps ??= {})[mapping.canonical_source_id] = {
            canonical_message_id: mapping.canonical_message_id,
            message: mapping.message,
            completion:
              prior?.canonical_message_id === mapping.canonical_message_id
                ? (prior.completion ?? incoming)
                : incoming,
          };
        }
      }
    }
    dirtyGraph(graph).structural = true;
    if (compose) composeDisplayGraph(transcript);
    return true;
  }
  if (event.phase === "display_binding") {
    // A canonical source belongs to one producer in this Session. Duplicate
    // bindings may add missing metadata but may not move it to another attempt.
    if (
      typeof event.producer_call_id === "string" &&
      !!event.producer_call_id &&
      event.producer_call_id === attemptId &&
      typeof event.canonical_message_id === "string" &&
      !!event.canonical_message_id &&
      typeof event.canonical_source_id === "string" &&
      !!event.canonical_source_id &&
      Array.isArray(event.tool_call_ids) &&
      event.tool_call_ids.every((id) => typeof id === "string") &&
      Array.isArray(event.producer_block_ids) &&
      event.producer_block_ids.every((id) => typeof id === "string") &&
      event.message &&
      typeof event.message === "object"
    ) {
      const message = event.message as import("./types").NativeMessage;
      if (
        message.role === "assistant" &&
        message.id === event.canonical_message_id &&
        message.canonical_source_id === event.canonical_source_id
      ) {
        const binding = {
          canonical_message_id: event.canonical_message_id,
          canonical_source_id: event.canonical_source_id,
          tool_call_ids: event.tool_call_ids as string[],
          producer_block_ids: event.producer_block_ids as string[],
          message,
        };
        const attempt = event.producer_call_id;
        const prior = graph.bindings?.[attempt];
        const owners = dirtyGraph(graph).bindingAttempts;
        const time = responseCompletionTime(event.response_completed_at_ms);
        const completion =
          time === undefined
            ? undefined
            : { time, scope: responseHistoryScope(transcript.historyView) };
        if (!prior && !owners.has(binding.canonical_source_id)) {
          owners.set(binding.canonical_source_id, attempt);
          (graph.bindings ??= {})[attempt] = { ...binding, completion };
        } else if (prior && completion && !prior.completion) {
          const { completion: _, ...previousBinding } = prior;
          if (JSON.stringify(previousBinding) === JSON.stringify(binding))
            graph.bindings![attempt] = { ...prior, completion };
        }
      }
    }
    dirtyGraph(graph).structural = true;
    if (compose) composeDisplayGraph(transcript);
    return true;
  }
  if (source) {
    if (attemptId !== undefined && source.attempt_id !== attemptId) return true;
    if (!graph.nodes[source.block_id]) {
      const withoutPlaceholders = transcript.blocks.filter(
        (block) =>
          !(
            block.temporary &&
            block.preview &&
            block.preview.operationId === event.operation_id &&
            block.preview.callId === event.call_id &&
            !block.payload.text &&
            !(block.payload.attachments?.length ?? 0) &&
            block.kind === "text"
          ),
      );
      if (withoutPlaceholders.length !== transcript.blocks.length) {
        transcript.blocks = withoutPlaceholders;
        dirtyGraph(graph).structural = true;
      }
    }
    let node = graph.nodes[source.block_id];
    const priorBody = node
      ? nodeBody(node)
      : { text: "", bytes: 0, contiguous: true, present: false };
    if (
      node &&
      [
        "parent_block_id",
        "block_type",
        "content_ref",
        "sequence",
        "timestamp_ms",
        "attempt_id",
        "stream_key",
      ].some(
        (key) =>
          node!.identity[key as keyof DisplayBlockIdentity] !==
          source[key as keyof DisplayBlockIdentity],
      )
    )
      return true;
    if (node) {
      node = graph.nodes[source.block_id] = {
        ...node,
        revision: (node.revision ?? 0) + 1,
        block: { ...node.block },
        chunks: { ...node.chunks },
      };
    } else dirtyGraph(graph).structural = true;
    const owner = dirtyGraph(graph);
    let ids = owner.attempts.get(source.attempt_id);
    if (!ids) owner.attempts.set(source.attempt_id, (ids = new Set()));
    ids.add(source.block_id);
    owner.dirty.add(source.block_id);
    if (event.phase === "display_canonical")
      dirtyGraph(graph).structural = true;
    if (!node) {
      const kind = source.block_type.startsWith("tool")
        ? "tool"
        : source.block_type;
      const block = createBlock(
        sessionId,
        source.block_id,
        source.block_id,
        kind,
      );
      block.id = source.block_id;
      block.displayGraphId = source.block_id;
      block.callId = typeof event.id === "string" ? event.id : event.call_id;
      block.operationId = event.operation_id;
      block.position = [event.epoch, event.turn, event.round].every(
        Number.isSafeInteger,
      )
        ? { epoch: event.epoch, turn: event.turn!, round: event.round! }
        : null;
      block.stream = "streaming";
      block.temporary = false;
      node = graph.nodes[source.block_id] = {
        identity: {
          block_id: source.block_id,
          parent_block_id: source.parent_block_id,
          block_type: source.block_type,
          content_ref: source.content_ref,
          sequence: source.sequence,
          attempt_id: source.attempt_id,
          stream_key: source.stream_key,
          timestamp_ms: source.timestamp_ms,
        },
        block,
        chunks: {},
      };
    }
    if (
      event.phase === "display_canonical" &&
      event.content &&
      typeof event.content === "object"
    ) {
      const content = event.content as NonNullable<
        DisplayGraphNode["canonical"]
      >;
      if (
        typeof content.canonical_message_id === "string" &&
        typeof content.canonical_source_id === "string" &&
        content.message &&
        content.message.id === content.canonical_message_id &&
        content.message.canonical_source_id === content.canonical_source_id
      ) {
        if (
          node.canonical &&
          JSON.stringify(node.canonical) !== JSON.stringify(content)
        )
          node.invalid = true;
        else if (!node.canonical) {
          node.canonical = content;
          node.canonicalResponseScope = responseHistoryScope(
            transcript.historyView,
          );
        }
      } else node.invalid = true;
    }
    node.terminal ??= graph.terminals?.[source.attempt_id];
    if (event.operation_id) node.block.operationId = event.operation_id;
    if ([event.epoch, event.turn, event.round].every(Number.isSafeInteger))
      node.block.position = {
        epoch: event.epoch,
        turn: event.turn!,
        round: event.round!,
      };
    const offset = (
      event.display_block as DisplayBlockIdentity & { content_offset?: number }
    ).content_offset;
    const text =
      event.phase === "tool_call_delta" ? event.arguments : event.text;
    if (typeof text === "string") {
      const encodedBytes = new TextEncoder().encode(text).byteLength;
      const bytes = (
        event.display_block as DisplayBlockIdentity & { content_bytes?: number }
      ).content_bytes;
      if (
        bytes !== encodedBytes ||
        !Number.isSafeInteger(offset) ||
        offset! < 0
      )
        node.invalid = true;
      else if (text.length === 0) node.contentObserved = true;
      else if (node.chunks[offset!] != null && node.chunks[offset!] !== text)
        node.invalid = true;
      else if (
        !(priorBody?.contiguous && offset! >= priorBody.bytes) &&
        Object.entries(node.chunks).some(
          ([start, chunk]) =>
            Number(start) !== offset &&
            Number(start) < offset! + encodedBytes &&
            Number(start) + new TextEncoder().encode(chunk).byteLength >
              offset!,
        )
      )
        node.invalid = true;
      else {
        node.chunks[offset!] = text;
        if (
          priorBody?.contiguous &&
          offset === priorBody.bytes &&
          !node.invalid
        )
          bodies.set(node, {
            text: priorBody.text + text,
            bytes: priorBody.bytes + encodedBytes,
            contiguous: true,
            present: true,
          });
      }
    }
    if (source.block_type.startsWith("tool")) {
      if (typeof event.id === "string" && event.id) {
        if (node.toolCallId && node.toolCallId !== event.id)
          node.invalid = true;
        else node.toolCallId = event.id;
      }
      if (typeof event.name === "string" && event.name)
        node.toolName = event.name;
      node.block.callId = node.toolCallId;
      node.block.tool = {
        ...node.block.tool,
        name:
          (typeof event.name === "string" && event.name) ||
          node.block.tool?.name ||
          "tool",
        callId: node.block.callId,
        input: node.block.tool?.input ?? {},
      };
    }
  }
  if (
    head &&
    (head.selected_block_id === null ||
      typeof head.selected_block_id === "string") &&
    Number.isSafeInteger(sequence) &&
    sequence > graph.selectionSequence
  ) {
    if (graph.selectedHead !== head.selected_block_id)
      dirtyGraph(graph).structural = true;
    graph.selectedHead = head.selected_block_id;
    if (event.phase === "display_head_selected") {
      if (graph.selectionKnown !== (event.selected_head_known !== false))
        dirtyGraph(graph).structural = true;
      graph.selectionKnown = event.selected_head_known !== false;
    }
    graph.selectionSequence = sequence;
  }
  // Terminal receipt applies to known segments from the exact producer only.
  if (
    (event.phase === "validated" || event.phase === "invalidated") &&
    attemptId &&
    sequence > (graph.terminalSequences?.[attemptId] ?? 0)
  ) {
    dirtyGraph(graph).structural = true;
    (graph.terminalSequences ??= {})[attemptId] = sequence;
    (graph.terminals ??= {})[attemptId] = event.phase;
    if (event.phase === "invalidated")
      (graph.stopReasons ??= {})[attemptId] = {
        reason: typeof event.reason === "string" ? event.reason : undefined,
        detail: typeof event.detail === "string" ? event.detail : undefined,
      };
    (graph.terminalTotals ??= {})[attemptId] = {
      reasoning:
        Number.isSafeInteger(event.reasoning_bytes) &&
        (event.reasoning_bytes as number) >= 0
          ? (event.reasoning_bytes as number)
          : undefined,
      text:
        Number.isSafeInteger(event.text_bytes) &&
        (event.text_bytes as number) >= 0
          ? (event.text_bytes as number)
          : undefined,
    };
    for (const id of dirtyGraph(graph).attempts.get(attemptId) ?? []) {
      const node = graph.nodes[id];
      const replacement = (graph.nodes[id] = {
        ...node,
        revision: (node.revision ?? 0) + 1,
        terminal: event.phase,
      });
      const cached = bodies.get(node);
      if (cached) bodies.set(replacement, cached);
    }
  }
  if (compose) composeDisplayGraph(transcript);
  return !!source || !!head;
}

/** A page carries selected-head authority separately from bounded identities.
 * `complete` certifies archive format coverage, never that this page is the graph. */
export function applyDisplayGraphEnvelope(
  transcript: Transcript,
  sessionId: string,
  envelope: DisplayGraphEnvelope,
  compose = true,
): boolean {
  if (
    !envelope ||
    !Number.isSafeInteger(envelope.revision) ||
    envelope.revision < 0 ||
    !(
      envelope.selected_head === null ||
      typeof envelope.selected_head === "string"
    ) ||
    !Array.isArray(envelope.nodes) ||
    envelope.nodes.some((node) => !identity(node))
  )
    return false;
  let graph = transcript.displayGraph;
  if (!graph || graph.sessionId !== sessionId)
    graph = transcript.displayGraph = {
      sessionId,
      nodes: {},
      selectionSequence: 0,
      incomplete: false,
    };
  if (
    envelope.revision === graph.selectionSequence &&
    graph.selectedHead !== undefined &&
    graph.selectedHead !== envelope.selected_head
  )
    return false;
  const immutableKeys: (keyof DisplayBlockIdentity)[] = [
    "block_id",
    "parent_block_id",
    "block_type",
    "content_ref",
    "sequence",
    "timestamp_ms",
    "attempt_id",
    "stream_key",
  ];
  if (
    envelope.nodes.some((source) => {
      const known = graph!.nodes[source.block_id];
      return (
        known &&
        immutableKeys.some((key) => known.identity[key] !== source[key])
      );
    })
  )
    return false;
  for (const source of envelope.nodes) {
    if (graph.nodes[source.block_id]) continue;
    const block = createBlock(
      sessionId,
      source.block_id,
      source.block_id,
      source.block_type.startsWith("tool") ? "tool" : source.block_type,
    );
    block.id = source.block_id;
    block.displayGraphId = source.block_id;
    block.temporary = false;
    let ids = dirtyGraph(graph).attempts.get(source.attempt_id);
    if (!ids)
      dirtyGraph(graph).attempts.set(source.attempt_id, (ids = new Set()));
    ids.add(source.block_id);
    graph.nodes[source.block_id] = {
      identity: { ...source },
      block,
      chunks: {},
    };
  }
  if (envelope.revision >= graph.selectionSequence) {
    graph.selectedHead = envelope.selected_head;
    graph.selectionKnown = envelope.selection_known !== false;
    graph.selectionSequence = envelope.revision;
  }
  dirtyGraph(graph).structural = true;
  if (compose) composeDisplayGraph(transcript);
  return true;
}

/** Rebuild selected ancestry without deleting retained sibling bodies. Missing
 * parents leave coverage unknown; a bounded page cannot certify exclusion. */
export function composeDisplayGraph(
  transcript: Transcript,
  placement: readonly Block[] = transcript.blocks,
): void {
  const graph = transcript.displayGraph;
  if (!graph) return;
  displayProjectionWork.compositions++;
  const pending = dirtyGraph(graph);
  const canUpdate =
    !pending.structural &&
    pending.blocks === transcript.blocks &&
    pending.connected === transcript.connected &&
    pending.status === transcript.sessionStatus &&
    [...pending.dirty].every((id) => {
      const node = graph.nodes[id];
      return (
        node &&
        (node.identity.block_type === "text" ||
          node.identity.block_type === "reasoning") &&
        !node.canonical &&
        !node.terminal &&
        !graph.bindings?.[node.identity.attempt_id] &&
        pending.indexes.has(id) &&
        pending.selected.has(id)
      );
    });
  if (canUpdate) {
    for (const id of pending.dirty) {
      const node = graph.nodes[id];
      const index = pending.indexes.get(id)!;
      const prior = transcript.blocks[index];
      const content = nodeBody(node);
      const streaming =
        content.contiguous &&
        transcript.connected &&
        transcript.sessionStatus === "busy";
      transcript.blocks[index] = {
        ...prior,
        operationId: node.block.operationId,
        position: node.block.position,
        responseAdmission: "preview",
        responseCompletedAtMs: undefined,
        payload: {
          ...prior.payload,
          text: content.text,
          stopReason: graph.stopReasons?.[node.identity.attempt_id],
        },
        validated: false,
        stream: streaming ? "streaming" : "stopped",
        displayIncomplete: !streaming || !content.contiguous || !!node.invalid,
      };
      displayProjectionWork.liveNodes++;
    }
    pending.dirty.clear();
    return;
  }
  displayProjectionWork.full++;
  if (graph.selectionKnown === false) {
    // The current canonical page owns readable Context rows. An uncertified
    // historical target cannot select any retained graph sibling or prove root.
    graph.incomplete = true;
    transcript.blocks = transcript.blocks.filter(
      (block) => !block.displayGraphId,
    );
    return;
  }
  const apiBase =
    transcript.displayApiBase ??
    (typeof location === "undefined"
      ? "http://127.0.0.1:4096/"
      : location.origin);
  for (const block of transcript.blocks) {
    const node = block.displayGraphId && graph.nodes[block.displayGraphId];
    if (node) {
      const replacement = (graph.nodes[node.identity.block_id] = {
        ...node,
        block: {
          ...node.block,
          executionId: block.executionId,
          execution: block.execution,
          clientInvocationId: block.clientInvocationId,
          tool:
            node.block.tool || block.tool
              ? {
                  ...node.block.tool,
                  ...block.tool,
                  name: node.block.tool?.name ?? block.tool?.name,
                }
              : null,
          payload: { ...block.payload },
        },
      });
      const cached = bodies.get(node);
      if (cached) bodies.set(replacement, cached);
    }
  }
  const selected: DisplayGraphNode[] = [];
  const visited = new Set<string>();
  let cursor = graph.selectedHead;
  let complete = cursor !== undefined;
  while (cursor) {
    const node = graph.nodes[cursor];
    if (!node || visited.has(cursor)) {
      complete = false;
      break;
    }
    visited.add(cursor);
    selected.push(node);
    cursor = node.identity.parent_block_id;
  }
  graph.incomplete = !complete;
  const prior = transcript.blocks;
  const completionScope = responseHistoryScope(transcript.historyView);
  const selectedCanonicalTimes = transcript.canonicalResponseTimes;
  const canonicalBindings = new Map<
    string,
    { attempt: string; time: number }
  >();
  for (const [attempt, binding] of Object.entries(graph.bindings ?? {})) {
    if (binding.completion?.scope !== completionScope) continue;
    const exact = responseIdentity(
      binding.canonical_message_id,
      binding.canonical_source_id,
    );
    if (exact && !graph.remaps?.[binding.canonical_source_id])
      canonicalBindings.set(exact, { attempt, time: binding.completion.time });
  }
  const selectedTime = (exact: string | undefined) =>
    exact ? selectedCanonicalTimes?.get(exact) : undefined;
  const bindingTime = (exact: string | undefined, attempt?: string) => {
    const bound = exact ? canonicalBindings.get(exact) : undefined;
    return attempt && bound?.attempt !== attempt ? undefined : bound?.time;
  };
  // An input certificate can precede RoundStarted. Hydrate its later recorded
  // position only through the exact canonical source, preserving unknown until then.
  const canonicalPositions = new Map(
    prior.flatMap((block) =>
      block.role === "user" && block.canonicalSourceId && block.position
        ? [[block.canonicalSourceId as string, block.position] as const]
        : [],
    ),
  );
  const retained = complete
    ? []
    : placement.flatMap((block) => {
        if (!block.displayGraphId || visited.has(block.displayGraphId))
          return [];
        // An incomplete walk preserves placement, not timing authority for an
        // unproven ancestor. A current canonical row may still prove its time.
        const exact = responseIdentity(
          block.messageId,
          block.canonicalSourceId,
        );
        const time =
          block.responseAdmission === "admitted"
            ? selectedTime(exact)
            : undefined;
        return [
          block.responseCompletedAtMs === time
            ? block
            : { ...block, responseCompletedAtMs: time },
        ];
      });
  const projected: Block[] = [];
  const exactCalls = new Map<string, Block>();
  const settledCalls = new Set<Block>();
  const registerCall = (block: Block) => {
    if (block.role !== "assistant") return;
    const key = callOccurrenceKey(block);
    if (!key) return;
    const selected = transcript.displayExecutionCertificates?.get(key);
    if (selected) preferDisplayExecution(block, selected);
    if (
      block.displayExecutionId != null &&
      block.executionId != null &&
      block.displayExecutionId !== block.executionId
    ) {
      delete block.executionId;
      delete block.execution;
      delete block.canonicalContent;
      delete block.payload.observedToolOutcome;
      if (block.tool) block.tool = { ...block.tool, status: undefined };
    }
    exactCalls.set(key, block);
  };
  const coveredSources = new Set<string>(
    retained.flatMap((block) =>
      block.canonicalSourceId ? [block.canonicalSourceId as string] : [],
    ),
  );
  const coveredMessages: import("./types").NativeMessage[] = [];
  const body = nodeBody;
  const coverage = new Map<string, { bytes: number; complete: boolean }>();
  for (const node of Object.values(graph.nodes)) {
    if (
      node.identity.block_type !== "reasoning" &&
      node.identity.block_type !== "text"
    )
      continue;
    const key = JSON.stringify([
      node.identity.attempt_id,
      node.identity.block_type,
    ]);
    const priorCoverage = coverage.get(key) ?? { bytes: 0, complete: true };
    const content = body(node);
    coverage.set(key, {
      bytes: priorCoverage.bytes + content.bytes,
      complete: priorCoverage.complete && content.present && content.contiguous,
    });
  }
  const attemptCovered = (node: DisplayGraphNode) => {
    if (
      node.identity.block_type !== "reasoning" &&
      node.identity.block_type !== "text"
    )
      return false;
    const total =
      graph.terminalTotals?.[node.identity.attempt_id]?.[
        node.identity.block_type
      ];
    const received = coverage.get(
      JSON.stringify([node.identity.attempt_id, node.identity.block_type]),
    );
    return (
      total != null && received?.complete === true && received.bytes === total
    );
  };
  const chronological = selected.reverse();
  const canonicalTextFallback = new Set<string>();
  const toolSegments = new Map<string, DisplayGraphNode[]>();
  const toolKey = (node: DisplayGraphNode) =>
    JSON.stringify([node.identity.attempt_id, node.identity.stream_key]);
  for (const node of chronological) {
    if (!node.identity.block_type.startsWith("tool")) continue;
    const key = toolKey(node);
    const group = toolSegments.get(key) ?? [];
    group.push(node);
    toolSegments.set(key, group);
  }
  const toolIdsByStream = new Map<string, Set<string>>();
  const streamsByToolId = new Map<string, Set<string>>();
  const attemptToolId = (attempt: string, id: string) =>
    JSON.stringify([attempt, id]);
  for (const [key, group] of toolSegments) {
    group.sort((a, b) => a.identity.sequence - b.identity.sequence);
    const ids = new Set(
      group.flatMap((segment) =>
        segment.toolCallId ? [segment.toolCallId] : [],
      ),
    );
    toolIdsByStream.set(key, ids);
    const attempt = group[0].identity.attempt_id;
    const binding = graph.bindings?.[attempt];
    if (!binding?.producer_block_ids.includes(group[0].identity.block_id))
      continue;
    for (const id of ids) {
      const claim = attemptToolId(attempt, id);
      const streams = streamsByToolId.get(claim) ?? new Set<string>();
      streams.add(key);
      streamsByToolId.set(claim, streams);
    }
  }
  for (const node of chronological) {
    if (node.canonical) {
      coveredSources.add(node.canonical.canonical_source_id);
      const remap = graph.remaps?.[node.canonical.canonical_source_id];
      const canonicalMessage = remap?.message ?? node.canonical.message;
      const exact = responseIdentity(
        canonicalMessage.id,
        canonicalMessage.canonical_source_id,
      );
      coveredMessages.push(canonicalMessage);
      const rows = cachedMessageBlocks(
        graph.sessionId,
        canonicalMessage,
        apiBase,
      );
      for (const [index, row] of rows.entries()) {
        row.id =
          index === 0
            ? node.identity.block_id
            : `${node.identity.block_id}:${row.partId}`;
        row.displayGraphId = node.identity.block_id;
        row.canonicalSourceId = node.canonical.canonical_source_id;
        if (row.responseAdmission === "admitted") {
          const archivedTime =
            node.canonicalResponseScope === completionScope
              ? row.responseCompletedAtMs
              : undefined;
          row.responseCompletedAtMs =
            selectedTime(exact) ??
            (remap
              ? remap.completion?.scope === completionScope
                ? remap.completion.time
                : undefined
              : (archivedTime ?? bindingTime(exact, node.identity.attempt_id)));
        }
        row.position =
          canonicalPositions.get(row.canonicalSourceId) ?? row.position;
        if (row.role === "tool") {
          const exact = resultOccurrenceKey(row);
          const call = exact
            ? exactCalls.get(exact)
            : row.displayExecutionId == null
              ? [...projected]
                  .reverse()
                  .find(
                    (candidate) =>
                      (candidate.kind === "tool" ||
                        candidate.kind === "child") &&
                      candidate.callId === row.callId &&
                      candidate.role === "assistant" &&
                      !settledCalls.has(candidate),
                  )
              : undefined;
          if (call) {
            if (exact) {
              mergeDisplayExecution(
                call,
                row.displayExecutionId,
                row.displayExecutionStatus,
              );
              registerCall(call);
            }
            // A selected call occurrence consumes one result, as in snapshot projection.
            const occurrence = callOccurrenceKey(call);
            if (occurrence) exactCalls.delete(occurrence);
            settledCalls.add(call);
            call.payload = {
              ...call.payload,
              text: row.payload.text,
              toolPresentation: row.payload.toolPresentation,
              structured: row.payload.structured,
              attachments: row.payload.attachments,
              mediaAttachments: row.payload.mediaAttachments,
            };
            call.tool = { ...call.tool, status: settledToolStatus(call) };
            call.displaySourceIds = [
              ...new Set([
                ...(call.displaySourceIds ?? []),
                node.canonical.canonical_source_id,
              ]),
            ];
            call.clientInvocationId = row.clientInvocationId;
            continue;
          }
        }
        registerCall(row);
        projected.push(row);
      }
      continue;
    }
    const toolNode = node.identity.block_type.startsWith("tool");
    const segments = toolNode ? toolSegments.get(toolKey(node))! : [node];
    if (segments[0] !== node) continue;
    const content = toolNode
      ? {
          text: segments.map((segment) => body(segment).text).join(""),
          bytes: segments.reduce(
            (sum, segment) => sum + body(segment).bytes,
            0,
          ),
          present: segments.some((segment) => body(segment).present),
          contiguous: segments.every((segment) => body(segment).contiguous),
        }
      : body(node);
    // Graph identity without a received body is coverage evidence, not a tool card.
    if (!content.present) continue;
    const invalidContent = segments.some((segment) => segment.invalid === true);
    const block: Block = {
      ...node.block,
      payload: { ...node.block.payload },
      responseAdmission: "preview",
      responseCompletedAtMs: undefined,
    };
    if (toolNode) {
      // Producer rows may be reused after a remap; call slots and historical
      // numbers are derived again from the currently selected binding below.
      delete block.toolCallIndex;
      delete block.displayExecutionId;
      delete block.displayExecutionStatus;
      const explicitId = segments.find(
        (segment) => segment.toolCallId,
      )?.toolCallId;
      const explicitName = segments.find(
        (segment) => segment.toolName,
      )?.toolName;
      block.callId = explicitId;
      block.tool = {
        ...block.tool,
        callId: explicitId,
        name: explicitName ?? block.tool?.name ?? "tool",
      };
      block.displaySegmentIds = segments.map(
        (segment) => segment.identity.block_id,
      );
    }
    const candidateBinding = graph.bindings?.[node.identity.attempt_id];
    const sourceBinding = candidateBinding?.producer_block_ids.includes(
      node.identity.block_id,
    )
      ? candidateBinding
      : undefined;
    const remap =
      sourceBinding && graph.remaps?.[sourceBinding.canonical_source_id];
    const binding =
      sourceBinding && remap ? { ...sourceBinding, ...remap } : sourceBinding;
    let admittedTool = false;
    let recoveredText: string | undefined;
    if (binding) {
      if (toolNode && binding.message.role === "assistant") {
        const calls = binding.message.tool_calls ?? [];
        const key = toolKey(node);
        const ids = toolIdsByStream.get(key)!;
        // The stream index belongs to the provider output. Canonical slots
        // count only tools, so an explicit ID takes precedence within this binding.
        const index =
          ids.size === 1
            ? calls.findIndex((call) => ids.has(call.id))
            : Number(/^tool:(\d+)$/.exec(node.identity.stream_key)?.[1]);
        const acceptedCall = Number.isSafeInteger(index)
          ? calls[index]
          : undefined;
        const streams = acceptedCall
          ? streamsByToolId.get(
              attemptToolId(node.identity.attempt_id, acceptedCall.id),
            )
          : undefined;
        if (
          !invalidContent &&
          ids.size <= 1 &&
          (!streams || (streams.size === 1 && streams.has(key))) &&
          acceptedCall &&
          calls.findIndex((call) => call.id === acceptedCall.id) === index &&
          !calls.slice(index + 1).some((call) => call.id === acceptedCall.id) &&
          binding.tool_call_ids.includes(acceptedCall.id)
        ) {
          admittedTool = true;
          block.toolCallIndex = index;
          block.callId = acceptedCall.id;
          block.tool = {
            ...block.tool,
            presentation: acceptedCall.presentation,
            callId: acceptedCall.id,
            name: acceptedCall.name,
          };
        }
      }
      coveredMessages.push(binding.message);
      coveredSources.add(binding.canonical_source_id);
      block.messageId = binding.canonical_message_id;
      block.canonicalSourceId = binding.canonical_source_id;
      if ((!toolNode || admittedTool) && !invalidContent) {
        block.responseAdmission = "admitted";
        const exact = responseIdentity(
          binding.canonical_message_id,
          binding.canonical_source_id,
        );
        block.responseCompletedAtMs =
          selectedTime(exact) ??
          (remap
            ? remap.completion?.scope === completionScope
              ? remap.completion.time
              : undefined
            : bindingTime(exact, node.identity.attempt_id));
      }
      const canonical = cachedMessageBlocks(
        graph.sessionId,
        binding.message,
        apiBase,
      ).find(
        (candidate) =>
          candidate.kind === (toolNode ? "tool" : block.kind) &&
          (!toolNode ||
            (candidate.callId === block.callId &&
              candidate.toolCallIndex === block.toolCallIndex)),
      );
      if (canonical) {
        block.position = canonical.position;
        block.payload.providerMetadata = canonical.payload.providerMetadata;
        if (admittedTool) {
          block.tool = { ...block.tool, ...canonical.tool };
          block.payload = {
            ...block.payload,
            providerMetadata: canonical.payload.providerMetadata,
            ...(canonical.position?.epoch != null && !remap
              ? {
                  auditSchemaSelector: {
                    epoch: canonical.position.epoch,
                    call_id: node.identity.attempt_id,
                  },
                }
              : {}),
          };
          mergeDisplayExecution(
            block,
            canonical.displayExecutionId,
            canonical.displayExecutionStatus,
          );
          block.clientInvocationId =
            canonical.clientInvocationId ?? block.clientInvocationId;
        }
      }
      if (node.identity.block_type === "text" && !invalidContent && !attemptCovered(node)) {
        const committed = prior.find((row) => !row.displayGraphId && row.kind === "text" &&
          row.messageId === binding.canonical_message_id && row.responseAdmission === "admitted" &&
          (!row.canonicalSourceId || row.canonicalSourceId === binding.canonical_source_id));
        const exactText = committed?.payload.text ?? canonical?.payload.text;
        if (typeof exactText === "string" &&
          (committed || graph.terminals?.[node.identity.attempt_id] === "validated") &&
          new TextEncoder().encode(exactText).byteLength > (coverage.get(JSON.stringify([node.identity.attempt_id, "text"]))?.bytes ?? 0)) {
          if (canonicalTextFallback.has(node.identity.attempt_id)) continue;
          canonicalTextFallback.add(node.identity.attempt_id);
          recoveredText = exactText;
        }
      }
    }
    if (toolNode) {
      if (!admittedTool) {
        const tool = { ...(block.tool ?? {}) };
        try {
          tool.input = JSON.parse(content.text);
        } catch {
          tool.input = content.text;
        }
        block.tool = tool;
      }
    } else block.payload.text = recoveredText ?? content.text;
    block.validated =
      !invalidContent &&
      (admittedTool || recoveredText !== undefined ||
        (node.terminal === "validated" &&
          content.contiguous &&
          attemptCovered(node)));
    block.stream = block.validated
      ? "complete"
      : node.terminal ||
          !content.contiguous ||
          !transcript.connected ||
          transcript.sessionStatus !== "busy"
        ? "stopped"
        : "streaming";
    block.payload.stopReason = graph.stopReasons?.[node.identity.attempt_id];
    block.displayIncomplete =
      !block.validated &&
      (block.stream === "stopped" || !content.contiguous || !!node.invalid);
    registerCall(block);
    projected.push(block);
  }
  const loadedSources = new Set<string>(transcript.displayWindowSources ?? []);
  const windowStart = transcript.displayWindowBounded
    ? projected.findIndex(
        (block) =>
          (block.canonicalSourceId != null &&
            loadedSources.has(block.canonicalSourceId)) ||
          (block.displaySourceIds ?? []).some((source: string) =>
            loadedSources.has(source),
          ),
      )
    : -1;
  if (windowStart >= 0) {
    const visible = graph.windowApplied
      ? new Set(
          placement
            .filter(
              (block) => block.displayGraphId && !block.displayWindowHidden,
            )
            .map((block) => block.id),
        )
      : new Set<string>();
    projected.forEach((block, index) => {
      block.displayWindowHidden = index < windowStart && !visible.has(block.id);
    });
    graph.windowApplied = true;
  } else if (!transcript.displayWindowBounded) {
    projected.forEach((block) => {
      block.displayWindowHidden = false;
    });
    graph.windowApplied = true;
  } else {
    const previousVisibility = new Map(
      placement.map((block) => [block.id, block.displayWindowHidden]),
    );
    projected.forEach((block) => {
      block.displayWindowHidden = previousVisibility.get(block.id) === true;
    });
  }
  const selectedSources = new Set<string>();
  const ownedSources = new Set<string>();
  for (const node of Object.values(graph.nodes)) {
    if (node.canonical) {
      ownedSources.add(node.canonical.canonical_source_id);
      if (visited.has(node.identity.block_id))
        selectedSources.add(node.canonical.canonical_source_id);
    }
  }
  for (const binding of Object.values(graph.bindings ?? {})) {
    ownedSources.add(binding.canonical_source_id);
    if (binding.producer_block_ids.some((id) => visited.has(id)))
      selectedSources.add(binding.canonical_source_id);
  }
  const admittedSubmissions = new Set(
    coveredMessages.flatMap((message) =>
      message.role === "user" &&
      isDirectUserSource(message.source) &&
      message.submission_operation_id
        ? [message.submission_operation_id]
        : [],
    ),
  );
  const fallback = prior.filter(
    (block) =>
      !block.displayGraphId &&
      !(
        block.temporary &&
        block.role === "user" &&
        isDirectUserSource(block.payload.source) &&
        block.sessionId === graph.sessionId &&
        admittedSubmissions.has(block.operationId ?? "")
      ) &&
      !(
        complete &&
        block.canonicalSourceId &&
        ownedSources.has(block.canonicalSourceId) &&
        !selectedSources.has(block.canonicalSourceId)
      ) &&
      ((block.role === "assistant" && block.kind === "text" && block.responseAdmission === "admitted" &&
        !projected.some((row) => row.kind === "text" && row.messageId === block.messageId &&
          row.responseAdmission === "admitted")) || !(block.canonicalSourceId
        ? coveredSources.has(block.canonicalSourceId)
        : coveredMessages.some(
            (message) =>
              message.id === block.messageId &&
              message.position?.epoch === block.position?.epoch &&
              message.position?.turn === block.position?.turn &&
              message.position?.round === block.position?.round,
          ))),
  );
  // A canonical page can arrive between producer validation and its binding.
  // Keep the fallback readable, but defer effects until we know which rows
  // survive. A shared round is only a reason to wait, never an identity match.
  const pendingText = projected.filter(
    (row) => row.kind === "text" && row.responseAdmission === "preview" &&
      row.position && (row.stream === "streaming" || row.validated),
  );
  for (const [index, block] of fallback.entries()) {
    if (block.responseAdmission !== "admitted") continue;
    const position = block.position;
    const waiting = transcript.connected && transcript.sessionStatus === "busy" &&
      block.kind === "text" && !!position && pendingText.some((row) =>
        row.position?.epoch === position.epoch &&
        row.position.turn === position.turn && row.position.round === position.round,
      );
    if (waiting !== !!block.displayBindingPending)
      fallback[index] = { ...block, displayBindingPending: waiting };
    const exact = responseIdentity(block.messageId, block.canonicalSourceId);
    if (!exact || !selectedCanonicalTimes?.has(exact)) continue;
    const time = selectedTime(exact) ?? bindingTime(exact);
    if (block.responseCompletedAtMs !== time)
      fallback[index] = { ...fallback[index], responseCompletedAtMs: time };
  }
  const byId = new Map<string, number>();
  const bySource = new Map<string, number>();
  placement.forEach((block, index) => {
    if (!byId.has(block.id)) byId.set(block.id, index);
    const source = block.canonicalSourceId;
    if (source && !bySource.has(source)) bySource.set(source, index);
  });
  const anchorIndex = (block: Block) =>
    byId.get(block.id) ??
    (block.canonicalSourceId ? bySource.get(block.canonicalSourceId) : undefined);
  // A preceding page has never been displayed. Place its rows before their
  // first observed successor, including a row now represented by a graph node.
  // A new suffix has no successor and stays after already visible live output.
  const boundaries = new Map<string, number>();
  let successor = placement.length;
  for (let i = prior.length - 1; i >= 0; i--) {
    const block = prior[i];
    const observed = anchorIndex(block);
    boundaries.set(block.id, observed === undefined ? successor : observed + 1);
    if (observed !== undefined) successor = observed;
  }
  const graphRows = [...retained, ...projected];
  const anchors = graphRows.map((block) => anchorIndex(block) ?? placement.length);
  const buckets: Block[][] = Array.from(
    { length: graphRows.length + 1 },
    () => [],
  );
  for (const block of fallback) {
    // Exact operation ownership places error/limit feedback after its observed
    // output even when a later Turn has already appended new graph segments.
    const operationTail = block.operationId
      ? graphRows.reduce(
          (tail, candidate, index) =>
            candidate.operationId === block.operationId ? index : tail,
          -1,
        )
      : -1;
    if (operationTail >= 0) {
      buckets[operationTail + 1].push(block);
      continue;
    }
    const boundary = boundaries.get(block.id) ?? placement.length;
    const next = anchors.findIndex((anchor) => anchor >= boundary);
    buckets[next < 0 ? graphRows.length : next].push(block);
  }
  transcript.blocks = [];
  graphRows.forEach((block, index) => {
    transcript.blocks.push(...buckets[index], block);
  });
  transcript.blocks.push(...buckets[graphRows.length]);
  pending.selected = visited;
  pending.structural = false;
  pending.dirty.clear();
  pending.blocks = transcript.blocks;
  pending.connected = transcript.connected;
  pending.status = transcript.sessionStatus;
  pending.indexes = new Map(
    transcript.blocks.flatMap((block, index) =>
      block.displayGraphId ? [[block.displayGraphId, index] as const] : [],
    ),
  );
}
