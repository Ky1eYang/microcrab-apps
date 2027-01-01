import { assertJson, parseBoundedPluginJson } from "./schema";
import { LIMITS, type Json, type Vars } from "./types";

export type ToolTreeNodeKind = "directory" | "tool";
export type ToolTreeEffectOutcome =
  | "not-dispatched"
  | "rejected"
  | "succeeded"
  | "failed"
  | "unknown";
export type ToolTreeOperationKind =
  | "browse-directory"
  | "describe"
  | "prepare"
  | "execute";

export interface ToolTreeEntry {
  segment: string;
  kind: ToolTreeNodeKind;
  summary: string;
}

export interface ToolTreePage {
  entries: ToolTreeEntry[];
  nextCursor?: string;
}

export interface ToolTreeResourceRef {
  id: string;
  revision: string;
}

export interface ToolTreeTarget {
  key: Uint8Array;
  resources: ToolTreeResourceRef[];
}

export interface ToolTreeDescriptor {
  description: string;
  inputSchemaJson: string;
  outputSchemaJson?: string;
  hintsJson?: string;
  privateTarget: ToolTreeTarget;
}

export interface ToolTreeFailure {
  code: string;
  message: string;
  outcome: ToolTreeEffectOutcome;
  detailsJson?: string;
}

export type ToolTreeProgress =
  | { tag: "pending" }
  | { tag: "listed"; val: ToolTreePage }
  | { tag: "described"; val: ToolTreeDescriptor }
  | { tag: "prepared"; val: ToolTreeDescriptor }
  | { tag: "completed"; val: string }
  | { tag: "failed"; val: ToolTreeFailure };

export interface ToolTreeStep {
  identityJson: string;
  state: ToolTreeProgress;
  varsPatch?: Vars;
  rerender: boolean;
}

export type ToolTreeRequest =
  | {
      tag: "browse-directory";
      val: { at: string[]; cursor?: string; limit: number };
    }
  | { tag: "describe"; val: string[] }
  | { tag: "prepare"; val: string[] };

export interface ToolTreeExecution {
  at: string[];
  argumentsJson: string;
}

export interface ToolTreeHostEvent {
  requestId: number;
  terminal: boolean;
  response: { tag: "ok"; val: string } | { tag: "err"; val: string };
}

export interface ToolTreeCancelPatch {
  vars_patch?: Vars;
  rerender?: boolean;
}

const encoder = new TextEncoder();
const NODE_KINDS = new Set<string>(["directory", "tool"]);
const EFFECT_OUTCOMES = new Set<string>([
  "not-dispatched",
  "rejected",
  "succeeded",
  "failed",
  "unknown",
]);
const LEGAL_PROGRESS: Record<
  ToolTreeOperationKind,
  ReadonlySet<ToolTreeProgress["tag"]>
> = {
  "browse-directory": new Set(["pending", "listed", "failed"]),
  describe: new Set(["pending", "described", "failed"]),
  prepare: new Set(["pending", "prepared", "failed"]),
  execute: new Set(["pending", "completed", "failed"]),
};

export function isLegalToolTreeProgress(
  op: ToolTreeOperationKind,
  tag: ToolTreeProgress["tag"],
): boolean {
  return LEGAL_PROGRESS[op].has(tag);
}

export function validateToolTreePath(segments: unknown): string[] {
  if (!Array.isArray(segments))
    throw new Error("tool-tree path must be an array of string segments");
  if (segments.length > LIMITS.toolTreeDepth)
    throw new Error(`tool-tree path exceeds depth limit ${LIMITS.toolTreeDepth}`);
  let totalBytes = 0;
  const out: string[] = [];
  for (const segment of segments) {
    if (typeof segment !== "string" || segment.length === 0)
      throw new Error("tool-tree path segment must be a nonempty string");
    const len = encoder.encode(segment).length;
    if (len > LIMITS.toolTreeSegmentBytes)
      throw new Error(
        `tool-tree path segment exceeds ${LIMITS.toolTreeSegmentBytes} UTF-8 bytes`,
      );
    totalBytes += len;
    if (totalBytes > LIMITS.toolTreePathBytes)
      throw new Error(
        `tool-tree path exceeds ${LIMITS.toolTreePathBytes} UTF-8 bytes`,
      );
    out.push(segment);
  }
  return out;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return (
    !!value &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    Object.getPrototypeOf(value) === Object.prototype
  );
}

function parseOptionalObjectJson(
  raw: unknown,
  label: string,
): Record<string, Json> | undefined {
  if (raw === undefined) return undefined;
  if (typeof raw !== "string")
    throw new Error(`${label} must be a JSON string`);
  const parsed = parseBoundedPluginJson<unknown>(raw);
  if (!isPlainObject(parsed))
    throw new Error(`${label} must encode a JSON object`);
  assertJson(parsed);
  return parsed as Record<string, Json>;
}

const FORBIDDEN_UI_PATCH_KEYS = [
  "tool_completion",
  "effects",
  "error",
  "rewritten_input",
  "turn_variables",
  "block_slots",
  "block_variants",
  "remove_block_slots",
  "remove_block_variants",
] as const;

function validateUiPatchRecord(
  parsed: unknown,
  label: string,
): Vars {
  if (!isPlainObject(parsed))
    throw new Error(`${label} must encode a JSON object`);
  assertJson(parsed);
  for (const key of FORBIDDEN_UI_PATCH_KEYS) {
    if (Object.hasOwn(parsed, key))
      throw new Error(
        `${label} cannot include tool completions, effects, or non-UI directives (${key})`,
      );
  }
  return parsed as Vars;
}

function parseUiPatchObject(raw: unknown, label: string): Vars | undefined {
  const parsed = parseOptionalObjectJson(raw, label);
  if (!parsed) return undefined;
  return validateUiPatchRecord(parsed, label);
}

function parseDescriptor(raw: unknown): ToolTreeDescriptor {
  if (!isPlainObject(raw))
    throw new Error("tool-tree descriptor must be an object");
  if (typeof raw.description !== "string")
    throw new Error("tool-tree descriptor description must be a string");
  if (encoder.encode(raw.description).length > LIMITS.text)
    throw new Error("tool-tree descriptor description exceeds text quota");
  if (typeof raw.inputSchemaJson !== "string")
    throw new Error("tool-tree descriptor inputSchemaJson must be a string");
  const inputSchema = parseBoundedPluginJson<unknown>(raw.inputSchemaJson);
  if (!isPlainObject(inputSchema))
    throw new Error("tool-tree inputSchemaJson must encode a JSON object");
  assertJson(inputSchema);

  let outputSchemaJson: string | undefined;
  if (raw.outputSchemaJson !== undefined) {
    const outSchema = parseOptionalObjectJson(
      raw.outputSchemaJson,
      "tool-tree outputSchemaJson",
    );
    if (outSchema !== undefined) outputSchemaJson = raw.outputSchemaJson as string;
  }
  let hintsJson: string | undefined;
  if (raw.hintsJson !== undefined) {
    const hints = parseOptionalObjectJson(raw.hintsJson, "tool-tree hintsJson");
    if (hints !== undefined) hintsJson = raw.hintsJson as string;
  }

  const target = raw.privateTarget;
  if (!isPlainObject(target))
    throw new Error("tool-tree descriptor privateTarget must be an object");
  if (!(target.key instanceof Uint8Array))
    throw new Error("tool-tree privateTarget.key must be a Uint8Array");
  if (target.key.length > LIMITS.toolTreeTargetKeyBytes)
    throw new Error(
      `tool-tree privateTarget.key exceeds ${LIMITS.toolTreeTargetKeyBytes} bytes`,
    );
  if (!Array.isArray(target.resources))
    throw new Error("tool-tree privateTarget.resources must be an array");
  if (target.resources.length > LIMITS.toolTreeResources)
    throw new Error(
      `tool-tree privateTarget.resources exceeds ${LIMITS.toolTreeResources} entries`,
    );
  const resources: ToolTreeResourceRef[] = [];
  for (const item of target.resources) {
    if (
      !isPlainObject(item) ||
      typeof item.id !== "string" ||
      !item.id ||
      item.id.length > 128 ||
      typeof item.revision !== "string" ||
      item.revision.length > 256
    )
      throw new Error("tool-tree resource-ref must have valid id and revision");
    resources.push({ id: item.id, revision: item.revision });
  }
  return {
    description: raw.description,
    inputSchemaJson: raw.inputSchemaJson,
    ...(outputSchemaJson !== undefined ? { outputSchemaJson } : {}),
    ...(hintsJson !== undefined ? { hintsJson } : {}),
    privateTarget: {
      key: target.key.slice(),
      resources,
    },
  };
}

function parsePage(raw: unknown): ToolTreePage {
  if (!isPlainObject(raw)) throw new Error("tool-tree page must be an object");
  if (!Array.isArray(raw.entries))
    throw new Error("tool-tree page entries must be an array");
  if (raw.entries.length > LIMITS.toolTreeEntries)
    throw new Error(
      `tool-tree page exceeds ${LIMITS.toolTreeEntries} entries`,
    );
  const entries: ToolTreeEntry[] = [];
  for (const item of raw.entries) {
    if (
      !isPlainObject(item) ||
      typeof item.segment !== "string" ||
      !item.segment ||
      encoder.encode(item.segment).length > LIMITS.toolTreeSegmentBytes ||
      typeof item.kind !== "string" ||
      !NODE_KINDS.has(item.kind) ||
      typeof item.summary !== "string" ||
      encoder.encode(item.summary).length > LIMITS.text
    )
      throw new Error("invalid tool-tree page entry");
    entries.push({
      segment: item.segment,
      kind: item.kind as ToolTreeNodeKind,
      summary: item.summary,
    });
  }
  let nextCursor: string | undefined;
  if (raw.nextCursor !== undefined) {
    if (
      typeof raw.nextCursor !== "string" ||
      !raw.nextCursor ||
      encoder.encode(raw.nextCursor).length > 4096
    )
      throw new Error("invalid tool-tree nextCursor");
    nextCursor = raw.nextCursor;
  }
  return {
    entries,
    ...(nextCursor !== undefined ? { nextCursor } : {}),
  };
}

function parseFailure(raw: unknown): ToolTreeFailure {
  if (!isPlainObject(raw))
    throw new Error("tool-tree failure must be an object");
  if (
    typeof raw.code !== "string" ||
    !raw.code ||
    raw.code.length > 128 ||
    typeof raw.message !== "string" ||
    encoder.encode(raw.message).length > 8192 ||
    typeof raw.outcome !== "string" ||
    !EFFECT_OUTCOMES.has(raw.outcome)
  )
    throw new Error("invalid tool-tree failure code/message/outcome");
  let detailsJson: string | undefined;
  if (raw.detailsJson !== undefined) {
    if (typeof raw.detailsJson !== "string")
      throw new Error("tool-tree failure detailsJson must be a string");
    const parsed = parseBoundedPluginJson<unknown>(raw.detailsJson);
    assertJson(parsed);
    detailsJson = raw.detailsJson;
  }
  return {
    code: raw.code,
    message: raw.message,
    outcome: raw.outcome as ToolTreeEffectOutcome,
    ...(detailsJson !== undefined ? { detailsJson } : {}),
  };
}

export function parseToolTreeStep(raw: unknown): ToolTreeStep {
  if (!isPlainObject(raw))
    throw new Error("tool-tree export must return a typed step record");
  if (typeof raw.identityJson !== "string")
    throw new Error("tool-tree step identityJson must be a string");
  const identity = parseBoundedPluginJson<unknown>(raw.identityJson);
  if (!isPlainObject(identity))
    throw new Error("tool-tree step identityJson must encode an object");
  assertJson(identity);
  if (typeof raw.rerender !== "boolean")
    throw new Error("tool-tree step rerender must be a boolean");
  const varsPatch = parseUiPatchObject(
    raw.varsPatchJson,
    "tool-tree varsPatchJson",
  );
  if (!isPlainObject(raw.state) || typeof raw.state.tag !== "string")
    throw new Error("tool-tree step state must be a tagged variant");
  let state: ToolTreeProgress;
  switch (raw.state.tag) {
    case "pending":
      state = { tag: "pending" };
      break;
    case "listed":
      state = { tag: "listed", val: parsePage(raw.state.val) };
      break;
    case "described":
      state = { tag: "described", val: parseDescriptor(raw.state.val) };
      break;
    case "prepared":
      state = { tag: "prepared", val: parseDescriptor(raw.state.val) };
      break;
    case "completed": {
      if (typeof raw.state.val !== "string")
        throw new Error("tool-tree completed payload must be a JSON string");
      const parsed = parseBoundedPluginJson<unknown>(raw.state.val);
      assertJson(parsed);
      state = { tag: "completed", val: raw.state.val };
      break;
    }
    case "failed":
      state = { tag: "failed", val: parseFailure(raw.state.val) };
      break;
    default:
      throw new Error(`unknown tool-tree progress tag: ${raw.state.tag}`);
  }
  return {
    identityJson: raw.identityJson,
    state,
    ...(varsPatch !== undefined ? { varsPatch } : {}),
    rerender: raw.rerender,
  };
}

export function parseToolTreeCancelPatch(
  raw: unknown,
): ToolTreeCancelPatch | undefined {
  if (raw === undefined) return undefined;
  if (typeof raw !== "string")
    throw new Error("tool-tree cancel patch must be a JSON string or none");
  const parsed = parseBoundedPluginJson<unknown>(raw);
  if (!isPlainObject(parsed))
    throw new Error("tool-tree cancel patch must encode a JSON object");
  for (const key of Object.keys(parsed)) {
    if (key !== "vars_patch" && key !== "rerender")
      throw new Error(
        `tool-tree cancel patch contains forbidden field: ${key}`,
      );
  }
  let vars_patch: Vars | undefined;
  if (parsed.vars_patch !== undefined) {
    vars_patch = validateUiPatchRecord(
      parsed.vars_patch,
      "tool-tree cancel vars_patch",
    );
  }
  if (parsed.rerender !== undefined && typeof parsed.rerender !== "boolean")
    throw new Error("tool-tree cancel rerender must be a boolean");
  return {
    ...(vars_patch !== undefined ? { vars_patch } : {}),
    ...(parsed.rerender !== undefined ? { rerender: parsed.rerender } : {}),
  };
}
