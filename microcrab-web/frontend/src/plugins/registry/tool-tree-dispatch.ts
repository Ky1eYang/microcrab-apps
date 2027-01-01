import { parseBoundedPluginJson } from "../schema";
import {
  clipUtf16Safe,
  encodeTreePath,
  parseTreeToolRequest,
  ToolTreePublicError,
  type ToolTreePublicOutcome,
} from "../tool-tree-path";
import type {
  ToolTreeDescriptor,
  ToolTreeEffectOutcome,
  ToolTreeExecution,
  ToolTreePage,
} from "../tool-tree-schema";
import {
  LIMITS,
  type InstalledPlugin,
  type Json,
  type PluginToolIdentity,
  type ToolTreeExecutionLease,
} from "../types";
import { sha256Hex } from "./bundled";
import { ToolTreeFailureError } from "./tool-tree";
import {
  bytesToHex,
  canonicalDescriptorDigest,
  isSafeOrderPosition,
  makeScopeKey,
  normalizeAndVerifyResources,
  sameNormalizedResources,
  type ActiveToolBinding,
  type DescribeCandidate,
  type ProviderCursorRecord,
  type PublicListEntry,
  type RootCursorRecord,
  type ToolTreeBindingState,
  type ToolTreeScope,
} from "./tool-tree-bindings";

const encoder = new TextEncoder();

export type ToolTreeInvocationInput = Omit<
  PluginToolIdentity,
  "artifact" | "generation" | "history_generation"
>;

export interface ToolTreeLiveProvider {
  plugin: InstalledPlugin;
  workerGeneration: number;
  getEnabledResourceRevision: (resourceId: string) => string | null;
}

export interface ToolTreeDispatchHost {
  state: ToolTreeBindingState;
  assertActive: () => void;
  getServerOrigin: () => string;
  getOwnerId: () => string;
  getSessionId: () => string | null;
  getHistoryGeneration: () => number;
  getReadyTreeProviders: () => InstalledPlugin[];
  getLiveProvider: (pluginId: string) => ToolTreeLiveProvider | null;
  browse: (
    pluginId: string,
    req: { at: string[]; cursor?: string; limit: number },
    invocation: ToolTreeInvocationInput,
    signal: AbortSignal,
  ) => Promise<ToolTreePage>;
  describe: (
    pluginId: string,
    path: string[],
    invocation: ToolTreeInvocationInput,
    signal: AbortSignal,
  ) => Promise<ToolTreeDescriptor>;
  prepare: (
    pluginId: string,
    path: string[],
    invocation: ToolTreeInvocationInput,
    signal: AbortSignal,
    allowedResources: ReadonlyMap<string, string>,
  ) => Promise<ToolTreeDescriptor>;
  execute: (
    pluginId: string,
    invocationId: string,
    execution: ToolTreeExecution,
  ) => Promise<string>;
  cancel: (invocationId: string) => void;
  onSemanticChange?: (event: {
    kind: "definition-changed";
    pluginId: string;
    resourceId?: string;
  }) => void;
}

function mapOutcome(outcome: ToolTreeEffectOutcome): ToolTreePublicOutcome {
  return outcome === "not-dispatched" ? "not_dispatched" : outcome;
}

function toPublicError(
  error: unknown,
  path: string,
  fallbackOutcome: ToolTreePublicOutcome,
  fallbackCode: string,
  nextAction?: string,
): ToolTreePublicError {
  if (error instanceof ToolTreePublicError) return error;
  if (error instanceof ToolTreeFailureError) {
    const outcome = mapOutcome(error.failure.outcome);
    return new ToolTreePublicError({
      code: error.failure.code,
      path,
      outcome,
      cause: error.failure.message,
      ...(error.failure.detailsJson !== undefined
        ? { detail: error.failure.detailsJson }
        : {}),
      ...(nextAction !== undefined
        ? { next_action: nextAction }
        : outcome === "unknown"
          ? {
              next_action:
                "Do not retry automatically; reconcile by operation identity if supported.",
            }
          : outcome === "succeeded"
            ? { next_action: "Do not repeat the action." }
            : undefined),
    });
  }
  const message = error instanceof Error ? error.message : String(error);
  return new ToolTreePublicError({
    code: fallbackCode,
    path,
    outcome: fallbackOutcome,
    cause: message,
    ...(nextAction !== undefined
      ? { next_action: nextAction }
      : fallbackOutcome === "unknown"
        ? {
            next_action:
              "Do not retry automatically; reconcile by operation identity if supported.",
          }
        : undefined),
  });
}

function utf8Bytes(value: unknown): number {
  return encoder.encode(JSON.stringify(value)).byteLength;
}

function verifyLiveBindingGuards(
  host: ToolTreeDispatchHost,
  binding: Pick<
    DescribeCandidate | ActiveToolBinding,
    "pluginId" | "artifact" | "abi" | "workerGeneration" | "resources"
  >,
  expectedSession: string,
  expectedHistory: number,
): boolean {
  if (
    host.getSessionId() !== expectedSession ||
    host.getHistoryGeneration() !== expectedHistory
  ) {
    return false;
  }
  const live = host.getLiveProvider(binding.pluginId);
  if (!live) return false;
  if (
    live.plugin.artifact !== binding.artifact ||
    live.plugin.abi !== binding.abi ||
    live.workerGeneration !== binding.workerGeneration
  ) {
    return false;
  }
  for (const ref of binding.resources) {
    if (live.getEnabledResourceRevision(ref.id) !== ref.revision) return false;
  }
  return true;
}

export function verifyToolTreeLiveGuards(
  host: ToolTreeDispatchHost,
  binding: Pick<
    DescribeCandidate | ActiveToolBinding,
    "pluginId" | "artifact" | "abi" | "workerGeneration" | "resources"
  >,
): boolean {
  const sessionId = host.getSessionId();
  if (!sessionId) return false;
  return verifyLiveBindingGuards(
    host,
    binding,
    sessionId,
    host.getHistoryGeneration(),
  );
}

function assertNotCancelledOrExpired(
  signal: AbortSignal,
  deadlineMs: number,
  path: string,
  outcome: ToolTreePublicOutcome,
): void {
  if (signal.aborted) {
    throw new ToolTreePublicError({
      code: "cancelled",
      path,
      outcome,
      cause: "Tool invocation was cancelled",
      ...(outcome === "unknown"
        ? { next_action: "Do not retry automatically." }
        : undefined),
    });
  }
  if (deadlineMs > 0 && Date.now() >= deadlineMs) {
    throw new ToolTreePublicError({
      code: "deadline_exceeded",
      path,
      outcome,
      cause: "Tool invocation deadline expired",
      ...(outcome === "unknown"
        ? { next_action: "Do not retry automatically." }
        : undefined),
    });
  }
}

function buildListResponse(
  path: string,
  entries: PublicListEntry[],
  nextCursor?: string,
): Json {
  return {
    path,
    entries: entries.map((e) => ({
      type: e.type,
      path: e.path,
      description: e.description,
    })),
    ...(nextCursor !== undefined ? { next_cursor: nextCursor } : {}),
  };
}

function fitEntriesToBudget(
  path: string,
  entries: PublicListEntry[],
  limit: number,
  reserveCursor: boolean,
): { page: PublicListEntry[]; overflow: PublicListEntry[] } {
  const placeholderCursor = reserveCursor
    ? "00000000-0000-0000-0000-000000000000"
    : undefined;
  const page: PublicListEntry[] = [];
  const cap = Math.min(limit, entries.length);
  for (let i = 0; i < cap; i++) {
    const candidate = [...page, entries[i]];
    const willNeedCursor = reserveCursor || i + 1 < entries.length;
    const size = utf8Bytes(
      buildListResponse(
        path,
        candidate,
        willNeedCursor ? (placeholderCursor ?? "00000000-0000-0000-0000-000000000000") : undefined,
      ),
    );
    if (size <= LIMITS.toolTreePublicOutputBytes) {
      page.push(entries[i]);
    } else {
      break;
    }
  }
  if (page.length === 0 && entries.length > 0) {
    throw new ToolTreePublicError({
      code: "result_too_large",
      path,
      outcome: "not_dispatched",
      cause: "A single directory entry exceeds the 60 KiB public output ceiling",
    });
  }
  return { page, overflow: entries.slice(page.length) };
}

function isTargetChangeFailure(code: string): boolean {
  return (
    code === "target_changed" ||
    code === "not_found" ||
    code === "target_not_found" ||
    code === "definition_changed" ||
    code === "schema_changed" ||
    code === "resource_changed" ||
    code === "invalid_target"
  );
}

export async function dispatchTreeTool(
  host: ToolTreeDispatchHost,
  rawArgs: unknown,
  invocation: ToolTreeInvocationInput,
  lease: ToolTreeExecutionLease,
  signal: AbortSignal,
): Promise<Json> {
  const parsed = parseTreeToolRequest(rawArgs);
  const canonicalPath = parsed.path.canonical;

  try {
    host.assertActive();
  } catch (error) {
    throw toPublicError(error, canonicalPath, "not_dispatched", "scope_expired");
  }

  const activeSession = host.getSessionId();
  if (
    !activeSession ||
    invocation.session_id !== activeSession ||
    invocation.parent_session_id !== activeSession
  ) {
    throw new ToolTreePublicError({
      code: "scope_unavailable",
      path: canonicalPath,
      outcome: "not_dispatched",
      cause: "Plugin authority is unavailable for this delegated or inactive Session",
    });
  }
  if (!lease.leaseId || !Number.isSafeInteger(lease.leaseGeneration)) {
    throw new ToolTreePublicError({
      code: "lease_required",
      path: canonicalPath,
      outcome: "not_dispatched",
      cause: "An active executor lease is required for tool-tree dispatch",
    });
  }

  assertNotCancelledOrExpired(
    signal,
    invocation.deadline_ms,
    canonicalPath,
    "not_dispatched",
  );

  const historyGeneration = host.getHistoryGeneration();
  const scope: ToolTreeScope = {
    serverOrigin: host.getServerOrigin(),
    ownerId: host.getOwnerId(),
    sessionId: invocation.session_id,
    parentSessionId: invocation.parent_session_id,
    leaseId: lease.leaseId,
    leaseGeneration: lease.leaseGeneration,
    catalogDigest: invocation.catalog_digest,
    epoch: invocation.epoch,
    historyGeneration,
  };
  const scopeKey = makeScopeKey(scope);
  host.state.retireOlderEpochs(invocation.session_id, invocation.epoch);

  // --- LIST ---
  if (parsed.action === "list") {
    if (parsed.path.pluginId === null) {
      const providers = host.getReadyTreeProviders();
      const allEntries: PublicListEntry[] = providers
        .slice()
        .sort((a, b) =>
          a.manifest.id < b.manifest.id
            ? -1
            : a.manifest.id > b.manifest.id
              ? 1
              : 0,
        )
        .map((p) => ({
          type: "directory",
          path: encodeTreePath(p.manifest.id, [], true),
          description: clipUtf16Safe(p.manifest.description ?? "", 256),
        }));
      const snapshotDigest = await sha256Hex(JSON.stringify(allEntries));
      let startIndex = 0;
      if (parsed.cursor !== undefined) {
        const cur = host.state.takeCursor(parsed.cursor, scopeKey, "/", {
          snapshotDigest,
        });
        if (!cur || cur.kind !== "root") {
          throw new ToolTreePublicError({
            code: "cursor_invalid",
            path: "/",
            outcome: "not_dispatched",
            cause: "Root directory cursor is invalid, reused, evicted, or stale",
            next_action: "Call list on '/' without a cursor.",
          });
        }
        startIndex = cur.nextIndex;
      }
      const slice = allEntries.slice(startIndex);
      const { page, overflow } = fitEntriesToBudget("/", slice, parsed.limit, false);
      let nextCursor: string | undefined;
      if (overflow.length > 0) {
        const rec: RootCursorRecord = {
          kind: "root",
          scopeKey,
          canonicalPath: "/",
          snapshotDigest,
          nextIndex: startIndex + page.length,
          providerInvalidation: host.state.getProviderInvalidation("/"),
        };
        nextCursor = host.state.issueCursor("/", rec);
      }
      return buildListResponse("/", page, nextCursor);
    }

    const pluginId = parsed.path.pluginId;
    const live = host.getLiveProvider(pluginId);
    if (!live || !live.plugin.artifact) {
      throw new ToolTreePublicError({
        code: "provider_unavailable",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: `Plugin provider '${pluginId}' is not enabled, ready, or does not export tool-tree@0.4.1`,
        next_action: "List '/' to see available enabled tool providers.",
      });
    }
    const artifact = live.plugin.artifact;
    const workerGeneration = live.workerGeneration;
    let providerCursor: string | undefined;
    let buffered: PublicListEntry[] = [];
    let seenKinds = new Map<string, "directory" | "tool">();
    let providerInvalidation = host.state.getProviderInvalidation(pluginId);

    if (parsed.cursor !== undefined) {
      const cur = host.state.takeCursor(parsed.cursor, scopeKey, canonicalPath, {
        pluginId,
        artifact,
        workerGeneration,
      });
      if (!cur || cur.kind !== "provider") {
        throw new ToolTreePublicError({
          code: "cursor_invalid",
          path: canonicalPath,
          outcome: "not_dispatched",
          cause: "Directory cursor is invalid, reused, evicted, or stale",
          next_action: "List the directory again without a cursor.",
        });
      }
      providerCursor = cur.providerCursor;
      buffered = cur.bufferedEntries;
      seenKinds = new Map(cur.seenKinds);
      providerInvalidation = cur.providerInvalidation;
    }

    let entries: PublicListEntry[] = buffered;
    let nextProviderCursor: string | undefined = providerCursor;

    if (entries.length === 0) {
      let page: ToolTreePage;
      try {
        page = await host.browse(
          pluginId,
          {
            at: parsed.path.relativeSegments,
            ...(providerCursor !== undefined ? { cursor: providerCursor } : {}),
            limit: parsed.limit,
          },
          invocation,
          signal,
        );
      } catch (error) {
        throw toPublicError(error, canonicalPath, "not_dispatched", "browse_failed");
      }
      assertNotCancelledOrExpired(
        signal,
        invocation.deadline_ms,
        canonicalPath,
        "not_dispatched",
      );
      if (
        host.getSessionId() !== activeSession ||
        host.getHistoryGeneration() !== historyGeneration ||
        host.state.getProviderInvalidation(pluginId) !== providerInvalidation
      ) {
        throw new ToolTreePublicError({
          code: "scope_expired",
          path: canonicalPath,
          outcome: "not_dispatched",
          cause: "Provider or session scope changed while listing directory",
          next_action: "List the directory again without a cursor.",
        });
      }
      const mapped: PublicListEntry[] = [];
      for (const item of page.entries) {
        if (item.segment.includes("\0")) {
          throw new ToolTreePublicError({
            code: "invalid_provider_entry",
            path: canonicalPath,
            outcome: "not_dispatched",
            cause: "Provider returned an invalid directory entry segment",
          });
        }
        const entryPath = encodeTreePath(
          pluginId,
          [...parsed.path.relativeSegments, item.segment],
          item.kind === "directory",
        );
        const existingKind = seenKinds.get(item.segment);
        if (existingKind !== undefined) {
          throw new ToolTreePublicError({
            code: existingKind === item.kind ? "duplicate_entry" : "kind_changed",
            path: canonicalPath,
            outcome: "not_dispatched",
            cause:
              existingKind === item.kind
                ? `Provider returned duplicate entry '${item.segment}'`
                : `Entry '${item.segment}' changed kind during pagination`,
            next_action: "List the directory again without a cursor.",
          });
        }
        seenKinds.set(item.segment, item.kind);
        mapped.push({
          type: item.kind,
          path: entryPath,
          description: item.summary,
        });
      }
      entries = mapped;
      nextProviderCursor = page.nextCursor;
      if (nextProviderCursor !== undefined && nextProviderCursor === providerCursor) {
        throw new ToolTreePublicError({
          code: "cursor_invalid",
          path: canonicalPath,
          outcome: "not_dispatched",
          cause: "Provider returned a repeating pagination cursor",
          next_action: "List the directory again without a cursor.",
        });
      }
    }

    const hasMoreUpstream = nextProviderCursor !== undefined;
    const { page: fitted, overflow } = fitEntriesToBudget(
      canonicalPath,
      entries,
      parsed.limit,
      hasMoreUpstream,
    );
    let nextCursor: string | undefined;
    if (overflow.length > 0 || hasMoreUpstream) {
      // Only carry providerCursor forward when we haven't consumed it or when
      // a fresh upstream nextCursor was returned.
      const rec: ProviderCursorRecord = {
        kind: "provider",
        scopeKey,
        canonicalPath,
        pluginId,
        artifact,
        workerGeneration,
        providerInvalidation,
        ...(nextProviderCursor !== undefined
          ? { providerCursor: nextProviderCursor }
          : {}),
        bufferedEntries: overflow,
        seenKinds,
      };
      nextCursor = host.state.issueCursor(pluginId, rec);
    }
    return buildListResponse(canonicalPath, fitted, nextCursor);
  }

  // --- DESCRIBE ---
  if (parsed.action === "describe") {
    if (!isSafeOrderPosition(invocation.turn_id, invocation.round_id)) {
      throw new ToolTreePublicError({
        code: "invalid_order",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Safe integer turn_id and round_id are required to establish a tool binding",
      });
    }
    const position = {
      turn_id: invocation.turn_id,
      round_id: invocation.round_id as number,
    };
    const pluginId = parsed.path.pluginId!;
    const live = host.getLiveProvider(pluginId);
    if (!live || !live.plugin.artifact || !live.plugin.abi) {
      throw new ToolTreePublicError({
        code: "provider_unavailable",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: `Plugin provider '${pluginId}' is not enabled, ready, or does not export tool-tree@0.4.1`,
        next_action: "List '/' to see available enabled tool providers.",
      });
    }
    const identity: PluginToolIdentity = {
      ...invocation,
      artifact: live.plugin.artifact,
      generation: live.workerGeneration,
      history_generation: historyGeneration,
    };
    host.state.beginDescribe(scope, canonicalPath, pluginId, identity, position);

    let descriptor: ToolTreeDescriptor;
    try {
      descriptor = await host.describe(
        pluginId,
        parsed.path.relativeSegments,
        invocation,
        signal,
      );
    } catch (error) {
      host.state.abortDescribe(invocation.invocation_id, (candidate) =>
        verifyToolTreeLiveGuards(host, candidate),
      );
      throw toPublicError(error, canonicalPath, "not_dispatched", "describe_failed");
    }

    const guardsCurrent = () =>
      verifyLiveBindingGuards(
        host,
        {
          pluginId,
          artifact: identity.artifact,
          abi: live.plugin.abi!,
          workerGeneration: live.workerGeneration,
          resources: [],
        },
        activeSession,
        historyGeneration,
      );
    if (!guardsCurrent()) {
      host.state.abortDescribe(invocation.invocation_id, (candidate) =>
        verifyToolTreeLiveGuards(host, candidate),
      );
      throw new ToolTreePublicError({
        code: "scope_expired",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Plugin provider or session scope changed during describe",
      });
    }

    let normalizedResources;
    try {
      normalizedResources = normalizeAndVerifyResources(
        descriptor.privateTarget.resources,
        (resourceId) => live.getEnabledResourceRevision(resourceId),
      );
    } catch (error) {
      host.state.abortDescribe(invocation.invocation_id, (candidate) =>
        verifyToolTreeLiveGuards(host, candidate),
      );
      throw toPublicError(
        error,
        canonicalPath,
        "not_dispatched",
        "resource_unavailable",
      );
    }

    let parameters: Json;
    let outputSchema: Json | undefined;
    let hints: Json | undefined;
    try {
      parameters = parseBoundedPluginJson<Json>(descriptor.inputSchemaJson);
      if (descriptor.outputSchemaJson !== undefined) {
        outputSchema = parseBoundedPluginJson<Json>(descriptor.outputSchemaJson);
      }
      if (descriptor.hintsJson !== undefined) {
        hints = parseBoundedPluginJson<Json>(descriptor.hintsJson);
      }
    } catch (error) {
      host.state.abortDescribe(invocation.invocation_id, (candidate) =>
        verifyToolTreeLiveGuards(host, candidate),
      );
      throw toPublicError(
        error,
        canonicalPath,
        "not_dispatched",
        "invalid_descriptor",
      );
    }

    const response: Json = {
      path: canonicalPath,
      description: descriptor.description,
      parameters,
      ...(outputSchema !== undefined ? { output_schema: outputSchema } : {}),
      ...(hints !== undefined ? { hints } : {}),
    };
    if (utf8Bytes(response) > LIMITS.toolTreePublicOutputBytes) {
      host.state.abortDescribe(invocation.invocation_id, (candidate) =>
        verifyToolTreeLiveGuards(host, candidate),
      );
      throw new ToolTreePublicError({
        code: "result_too_large",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Tool description and schema exceed the 60 KiB public output ceiling",
      });
    }

    let descriptorDigest: string;
    try {
      descriptorDigest = await canonicalDescriptorDigest(descriptor);
    } catch (error) {
      host.state.abortDescribe(invocation.invocation_id, (candidate) =>
        verifyToolTreeLiveGuards(host, candidate),
      );
      throw toPublicError(
        error,
        canonicalPath,
        "not_dispatched",
        "invalid_descriptor",
      );
    }
    const privateTargetKeyHex = bytesToHex(descriptor.privateTarget.key);

    const completion = host.state.completeDescribe(
      invocation.invocation_id,
      {
        pluginId,
        artifact: identity.artifact,
        abi: live.plugin.abi,
        workerGeneration: live.workerGeneration,
        privateTargetKeyHex,
        resources: normalizedResources,
        descriptorDigest,
      },
      () =>
        verifyLiveBindingGuards(
          host,
          {
            pluginId,
            artifact: identity.artifact,
            abi: live.plugin.abi!,
            workerGeneration: live.workerGeneration,
            resources: normalizedResources,
          },
          activeSession,
          historyGeneration,
        ),
    );
    if (completion.conflict) {
      host.onSemanticChange?.({
        kind: "definition-changed",
        pluginId,
        ...(normalizedResources.length === 1
          ? { resourceId: normalizedResources[0].id }
          : {}),
      });
      throw new ToolTreePublicError({
        code: "description_conflict",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Conflicting descriptions were observed for this path in the same round",
        next_action: "Call describe again in a later round before calling this tool.",
      });
    }
    if (completion.replaced) {
      host.onSemanticChange?.({
        kind: "definition-changed",
        pluginId,
        ...(normalizedResources.length === 1
          ? { resourceId: normalizedResources[0].id }
          : {}),
      });
    }
    if (!completion.accepted) {
      throw new ToolTreePublicError({
        code: "target_changed",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Provider or binding state changed while describing this tool",
        next_action: "Call describe again in a later round.",
      });
    }
    return response;
  }

  // --- CALL ---
  if (!isSafeOrderPosition(invocation.turn_id, invocation.round_id)) {
    throw new ToolTreePublicError({
      code: "invalid_order",
      path: canonicalPath,
      outcome: "not_dispatched",
      cause: "Safe integer turn_id and round_id are required to verify tool binding order",
    });
  }
  const position = {
    turn_id: invocation.turn_id,
    round_id: invocation.round_id as number,
  };
  const capture = host.state.captureBindingForCall(
    scope,
    canonicalPath,
    position,
    (binding) =>
      verifyLiveBindingGuards(host, binding, activeSession, historyGeneration),
  );
  if (!capture.ok) {
    throw new ToolTreePublicError({
      code: capture.code,
      path: canonicalPath,
      outcome: "not_dispatched",
      cause: capture.cause,
      next_action: "Call plugin with action 'describe' on this exact path before calling it.",
    });
  }

  const { binding, invalidationCounter, release } = capture.captured;
  try {
    const allowedResources = new Map<string, string>(
      binding.resources.map((r) => [r.id, r.revision]),
    );
    let prepared: ToolTreeDescriptor;
    try {
      prepared = await host.prepare(
        binding.pluginId,
        parsed.path.relativeSegments,
        invocation,
        signal,
        allowedResources,
      );
    } catch (error) {
      if (
        error instanceof ToolTreeFailureError &&
        isTargetChangeFailure(error.failure.code)
      ) {
        if (
          host.state.invalidateBindingIfExact(
            scopeKey,
            canonicalPath,
            binding,
            invalidationCounter,
          )
        ) {
          host.onSemanticChange?.({
            kind: "definition-changed",
            pluginId: binding.pluginId,
            ...(binding.resources.length === 1
              ? { resourceId: binding.resources[0].id }
              : {}),
          });
        }
      }
      throw toPublicError(
        error,
        canonicalPath,
        "not_dispatched",
        "prepare_failed",
        error instanceof ToolTreeFailureError &&
          isTargetChangeFailure(error.failure.code)
          ? "Describe this exact path again before calling it."
          : undefined,
      );
    }

    // Recheck scope, cancellation, deadline, and live grants before execute.
    if (
      signal.aborted ||
      (invocation.deadline_ms > 0 && Date.now() >= invocation.deadline_ms)
    ) {
      host.cancel(invocation.invocation_id);
      assertNotCancelledOrExpired(
        signal,
        invocation.deadline_ms,
        canonicalPath,
        "not_dispatched",
      );
    }
    const live = host.getLiveProvider(binding.pluginId);
    if (
      !live ||
      !verifyLiveBindingGuards(host, binding, activeSession, historyGeneration)
    ) {
      host.cancel(invocation.invocation_id);
      host.state.invalidateBindingIfExact(
        scopeKey,
        canonicalPath,
        binding,
        invalidationCounter,
      );
      throw new ToolTreePublicError({
        code: "target_changed",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Plugin instance, artifact, or resource grant changed before execution",
        next_action: "Describe this exact path again before calling it.",
      });
    }

    let preparedResources;
    try {
      preparedResources = normalizeAndVerifyResources(
        prepared.privateTarget.resources,
        (resourceId) => live.getEnabledResourceRevision(resourceId),
      );
    } catch (error) {
      host.cancel(invocation.invocation_id);
      host.state.invalidateBindingIfExact(
        scopeKey,
        canonicalPath,
        binding,
        invalidationCounter,
      );
      throw new ToolTreePublicError({
        code: "target_changed",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause:
          error instanceof Error
            ? error.message
            : "Prepared resource grants no longer match the bound target",
        next_action: "Describe this exact path again before calling it.",
      });
    }

    const preparedKeyHex = bytesToHex(prepared.privateTarget.key);
    let preparedDigest: string;
    try {
      preparedDigest = await canonicalDescriptorDigest(prepared);
    } catch (error) {
      host.cancel(invocation.invocation_id);
      host.state.invalidateBindingIfExact(
        scopeKey,
        canonicalPath,
        binding,
        invalidationCounter,
      );
      throw toPublicError(
        error,
        canonicalPath,
        "not_dispatched",
        "invalid_descriptor",
        "Describe this exact path again before calling it.",
      );
    }

    if (
      preparedKeyHex !== binding.privateTargetKeyHex ||
      !sameNormalizedResources(preparedResources, binding.resources) ||
      preparedDigest !== binding.descriptorDigest
    ) {
      host.cancel(invocation.invocation_id);
      if (
        host.state.invalidateBindingIfExact(
          scopeKey,
          canonicalPath,
          binding,
          invalidationCounter,
        )
      ) {
        host.onSemanticChange?.({
          kind: "definition-changed",
          pluginId: binding.pluginId,
          ...(binding.resources.length === 1
            ? { resourceId: binding.resources[0].id }
            : {}),
        });
      }
      throw new ToolTreePublicError({
        code: "target_changed",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Tool definition or target changed since it was described",
        next_action: "Describe this exact path again before calling it.",
      });
    }

    // Final synchronous guard immediately before consuming the prepared continuation.
    if (
      signal.aborted ||
      (invocation.deadline_ms > 0 && Date.now() >= invocation.deadline_ms) ||
      !verifyLiveBindingGuards(host, binding, activeSession, historyGeneration)
    ) {
      host.cancel(invocation.invocation_id);
      throw new ToolTreePublicError({
        code: signal.aborted ? "cancelled" : "scope_expired",
        path: canonicalPath,
        outcome: "not_dispatched",
        cause: "Tool invocation expired or scope changed before execution",
      });
    }

    // Dispatch execute with the original business arguments verbatim.
    let rawResult: string;
    try {
      rawResult = await host.execute(
        binding.pluginId,
        invocation.invocation_id,
        {
          at: parsed.path.relativeSegments,
          argumentsJson: JSON.stringify(parsed.arguments),
        },
      );
    } catch (error) {
      throw toPublicError(
        error,
        canonicalPath,
        "unknown",
        "execute_outcome_unknown",
      );
    }

    let parsedResult: Json;
    try {
      parsedResult = parseBoundedPluginJson<Json>(rawResult);
    } catch (error) {
      throw new ToolTreePublicError({
        code: "malformed_result",
        path: canonicalPath,
        outcome: "unknown",
        cause:
          error instanceof Error
            ? error.message
            : "Tool returned malformed JSON after execution",
        next_action:
          "Do not retry automatically; verify whether the operation already took effect.",
      });
    }

    const response: Json = {
      path: canonicalPath,
      status: "succeeded",
      result: parsedResult,
    };
    if (utf8Bytes(response) > LIMITS.toolTreePublicOutputBytes) {
      throw new ToolTreePublicError({
        code: "result_too_large",
        path: canonicalPath,
        outcome: "succeeded",
        cause:
          "Tool call succeeded, but the result exceeded the 60 KiB public output ceiling",
        next_action: "Result is unavailable. Do not repeat the action.",
      });
    }
    return response;
  } finally {
    release();
  }
}
