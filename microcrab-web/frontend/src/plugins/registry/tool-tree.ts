import {
  isLegalToolTreeProgress,
  type ToolTreeCancelPatch,
  type ToolTreeDescriptor,
  type ToolTreeFailure,
  type ToolTreeStep,
} from "../tool-tree-schema";
import { assertJson, resolveViewState, validateProjection } from "../schema";
import { identityKey } from "../tool-hub";
import { LIMITS, type BlockSlot, type PluginToolIdentity, type Vars } from "../types";
import type { ActiveToolTreeEntry, Live } from "./types";

export class ToolTreeFailureError extends Error {
  constructor(public readonly failure: ToolTreeFailure) {
    super(`${failure.code}: ${failure.message} (outcome=${failure.outcome})`);
    this.name = "ToolTreeFailureError";
  }
}

export function clearToolTreeTimers(entry: ActiveToolTreeEntry): void {
  if (entry.timer !== undefined) {
    clearTimeout(entry.timer);
    entry.timer = undefined;
  }
  entry.signal.removeEventListener("abort", entry.cancelListener);
}

export function retireToolTreeEntry(
  entries: Map<string, ActiveToolTreeEntry>,
  invocationId: string,
  error: Error,
): ActiveToolTreeEntry | undefined {
  const entry = entries.get(invocationId);
  if (!entry) return undefined;
  entries.delete(invocationId);
  clearToolTreeTimers(entry);
  entry.pendingRequests.clear();
  entry.controller.abort(error);
  const reject = entry.rejectCurrent;
  entry.resolveCurrent = undefined;
  entry.rejectCurrent = undefined;
  reject?.(error);
  return entry;
}

export function applyValidatedToolTreeVars(
  pluginId: string,
  instance: Live,
  slots: Map<string, BlockSlot & { pluginId: string }>,
  patch: Vars | undefined,
  rerender: boolean,
  triggerRerender: () => void,
  publish: () => void,
): void {
  if (!patch && !rerender) return;
  if (patch) {
    const vars = { ...instance.vars, ...patch };
    assertJson(vars);
    for (const output of instance.trees.values()) {
      if (output.tree) validateProjection(output.tree, vars);
      if (output.mode === "webview-html")
        resolveViewState(output.viewState, vars);
    }
    for (const slot of slots.values())
      if (slot.pluginId === pluginId && slot.tree)
        validateProjection(slot.tree, vars);
    instance.vars = vars;
  }
  if (rerender) triggerRerender();
  publish();
}

export function applyToolTreeCancelPatch(
  pluginId: string,
  instance: Live,
  slots: Map<string, BlockSlot & { pluginId: string }>,
  patch: ToolTreeCancelPatch | undefined,
  triggerRerender: () => void,
  publish: () => void,
): void {
  if (!patch) return;
  applyValidatedToolTreeVars(
    pluginId,
    instance,
    slots,
    patch.vars_patch,
    patch.rerender === true,
    triggerRerender,
    publish,
  );
}

export function verifyEchoedToolIdentity(
  identityJson: string,
  expected: PluginToolIdentity,
): void {
  let parsed: unknown;
  try {
    parsed = JSON.parse(identityJson);
  } catch {
    throw new Error("tool-tree step identityJson is not valid JSON");
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
    throw new Error("tool-tree step identityJson must encode an object");
  const echoed = parsed as PluginToolIdentity;
  if (identityKey(echoed) !== identityKey(expected))
    throw new Error("tool-tree step echoed tool_invocation identity mismatch");
}

export function settleToolTreeStep(
  entries: Map<string, ActiveToolTreeEntry>,
  entry: ActiveToolTreeEntry,
  step: ToolTreeStep,
  applyUi: (patch: Vars | undefined, rerender: boolean) => void,
): void {
  if (entries.get(entry.identity.invocation_id) !== entry)
    throw new Error("tool-tree operation is no longer active");
  if (entry.phase !== "running")
    throw new Error("tool-tree step received while operation is not running");
  verifyEchoedToolIdentity(step.identityJson, entry.identity);
  if (!isLegalToolTreeProgress(entry.activeOp, step.state.tag))
    throw new Error(
      `illegal tool-tree progress '${step.state.tag}' for operation '${entry.activeOp}'`,
    );
  if (++entry.steps > LIMITS.toolTreeMaxSteps)
    throw new Error(
      `tool-tree invocation exceeded ${LIMITS.toolTreeMaxSteps} steps`,
    );
  // Validate and commit any UI patch before settling the operation promise.
  applyUi(step.varsPatch, step.rerender);
  if (step.state.tag === "pending") return;

  const resolve = entry.resolveCurrent;
  const reject = entry.rejectCurrent;
  entry.resolveCurrent = undefined;
  entry.rejectCurrent = undefined;

  if (step.state.tag === "prepared") {
    entry.phase = "prepared";
    entry.pendingRequests.clear();
    entry.preparedDescriptor = step.state.val as ToolTreeDescriptor;
    resolve?.(step.state.val);
    return;
  }

  entries.delete(entry.identity.invocation_id);
  clearToolTreeTimers(entry);
  entry.pendingRequests.clear();
  entry.controller.abort();
  if (step.state.tag === "failed") {
    reject?.(new ToolTreeFailureError(step.state.val));
    return;
  }
  resolve?.(step.state.val);
}
