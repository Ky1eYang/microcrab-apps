import { authorizeKind } from "../component";
import {
  HTTP_REQUEST_TIMEOUT,
  validateHttpRequestTimeout,
} from "../http-deadline";
import { approveNetworkGrant } from "../network-approval";
import type { WorkerRequest } from "../protocol";
import { assertJson, validateBlockSlot } from "../schema";
import {
  LIMITS,
  type BlockSlot,
  type Json,
  type PluginContext,
  type PluginEffect,
} from "../types";
import type { Live, PluginEffectContext } from "./types";

export function abortable<T>(
  promise: Promise<T>,
  signal: AbortSignal,
): Promise<T> {
  return new Promise((resolve, reject) => {
    const abort = () =>
      reject(
        signal.reason instanceof Error
          ? signal.reason
          : new Error("plugin effect cancelled"),
      );
    if (signal.aborted) {
      abort();
      return;
    }
    signal.addEventListener("abort", abort, { once: true });
    promise.then(
      (v) => {
        signal.removeEventListener("abort", abort);
        resolve(v);
      },
      (e) => {
        signal.removeEventListener("abort", abort);
        reject(e);
      },
    );
  });
}

export async function dispatchPluginEffect(
  ctx: PluginEffectContext,
  id: string,
  instance: Live,
  effect: PluginEffect,
  context: PluginContext,
): Promise<void> {
  if (!ctx.isLive(id, instance) || !ctx.currentContext(instance, context))
    return;
  authorizeKind(ctx.require(id).imports, effect.kind);
  assertJson(effect.payload);
  if (context.tool_invocation) {
    if (context.tool_cleanup) {
      const cleanup = ctx.getCleanupTool(
        context.tool_invocation.invocation_id,
      );
      if (
        !cleanup ||
        cleanup.used ||
        effect.kind !== "http" ||
        !effect.payload ||
        typeof effect.payload !== "object" ||
        Array.isArray(effect.payload) ||
        effect.payload.response_mode !== "discard" ||
        (effect.payload.method !== undefined &&
          effect.payload.method !== "POST")
      )
        throw Error(
          "Cancellation cleanup permits one bounded resource notification only",
        );
      cleanup.used = true;
    }
    const surfaceOnly = [
      "state-change",
      "state-operation",
      "storage-set",
      "storage-remove",
      "block-slots",
      "resource-configure",
    ];
    if (surfaceOnly.includes(effect.kind))
      throw Error(
        "This capability requires an explicit owner surface action",
      );
    if (
      ["http", "ws-open", "ws-send", "ws-close"].includes(effect.kind) &&
      (effect.kind !== "http" ||
        !effect.payload ||
        typeof effect.payload !== "object" ||
        Array.isArray(effect.payload) ||
        typeof effect.payload.resource !== "string")
    )
      throw Error(
        "Model plugin networking requires an exact configured resource grant",
      );
    if (effect.kind === "http" && effect.payload && typeof effect.payload === "object" && !Array.isArray(effect.payload)) {
      const allowed = context.tool_cleanup
        ? ctx.getCleanupTool(context.tool_invocation.invocation_id)
            ?.allowedResources
        : ctx.getToolTree(context.tool_invocation.invocation_id)
            ?.allowedResources;
      if (allowed) {
        const resourceId = effect.payload.resource;
        const configPin = effect.payload.config_pin;
        if (
          typeof resourceId !== "string" ||
          typeof configPin !== "string" ||
          allowed.get(resourceId) !== configPin
        )
          throw Error(
            context.tool_cleanup
              ? "Cancellation HTTP request is outside the admitted tool target grants"
              : "HTTP request resource is outside the admitted tool target grants",
          );
      }
    }
  }
  const requestId =
    effect.request_id ?? 0x80000000 + ++instance.effectSequence;
  if (requestId > 0xffffffff || instance.effectIds.size >= 65536)
    throw new Error(
      "plugin exceeds 65536 asynchronous request identities per instance",
    );
  if (instance.effectIds.has(requestId))
    throw new Error(`duplicate plugin request identity: ${requestId}`);
  if (instance.controllers.size >= LIMITS.pending)
    throw new Error("plugin exceeds 128 pending asynchronous requests");
  instance.effectIds.add(requestId);
  if (context.tool_invocation && !context.tool_cleanup) {
    ctx.registerToolTreeRequest(
      context.tool_invocation.invocation_id,
      requestId,
    );
  }
  const controller = new AbortController();
  instance.controllers.set(controller, context.surface?.surface_id);
  const toolSignal = context.tool_invocation
    ? context.tool_cleanup
      ? ctx.getCleanupTool(context.tool_invocation.invocation_id)?.controller
          .signal
      : (ctx.getTool(context.tool_invocation.invocation_id)?.controller
          .signal ??
        ctx.getToolTree(context.tool_invocation.invocation_id)?.controller
          .signal)
    : undefined;
  const cancelToolEffect = () => controller.abort();
  toolSignal?.addEventListener("abort", cancelToolEffect, { once: true });
  if (toolSignal?.aborted) controller.abort();
  const history = ctx.getHistoryGeneration();
  const surfaceRevision = context.surface
    ? instance.surfaces.get(context.surface.surface_id)?.revision
    : undefined;
  let deadlineExceeded = false,
    completed = false;
  const finish = (ok: boolean, value?: Json, error?: string): void => {
    if (
      completed ||
      (controller.signal.aborted && !deadlineExceeded) ||
      !ctx.isLive(id, instance) ||
      history !== ctx.getHistoryGeneration() ||
      context.session_id !== ctx.getSessionId() ||
      (context.surface &&
        (instance.surfaces.get(context.surface.surface_id)?.revision !==
          surfaceRevision ||
          !instance.surfaces.get(context.surface.surface_id)?.visible))
    )
      return;
    completed = true;
    ctx.completion(
      id,
      instance,
      requestId,
      ok,
      value,
      error,
      context,
      undefined,
      true,
    );
  };
  // The invocation's trusted host context is the shared guest/host snapshot.
  // Changing a preference never shortens an already admitted request.
  const payload =
    effect.payload &&
    typeof effect.payload === "object" &&
    !Array.isArray(effect.payload)
      ? effect.payload
      : undefined;
  const asksNetworkApproval =
    effect.kind === "resource-configure" &&
    payload?.methods !== undefined &&
    payload.enabled === true &&
    payload.remove !== true;
  const streaming =
    effect.kind === "http" && payload?.response_mode === "sse";
  if (asksNetworkApproval || streaming) ctx.markCancelOnSurfaceHide(controller);
  const requestTimeout =
    effect.kind === "http"
      ? validateHttpRequestTimeout(
          context.host_http_timeout_ms ?? HTTP_REQUEST_TIMEOUT.defaultMs,
        )
      : asksNetworkApproval
        ? 60_000
        : 10_000;
  const timeout = Math.max(
    1,
    Math.min(
      requestTimeout,
      context.tool_cleanup
        ? 1000
        : context.tool_invocation && context.tool_invocation.deadline_ms > 0
          ? context.tool_invocation.deadline_ms - Date.now()
          : requestTimeout,
    ),
  );
  const timer = setTimeout(() => {
    // Scope cancellation is silent. A deadline in the current scope must
    // settle the guest even if the underlying host operation ignores abort.
    if (controller.signal.aborted) return;
    deadlineExceeded = true;
    const error = `plugin host effect exceeded ${timeout}ms deadline`;
    controller.abort(new Error(error));
    finish(false, undefined, error);
    instance.controllers.delete(controller);
  }, timeout);
  try {
    let value: Json;
    if (effect.kind === "resource-list") value = instance.resources.list();
    else if (effect.kind === "resource-configure")
      value = await instance.resources.configure(
        effect.payload,
        context.user_action === true && !context.tool_invocation,
        (endpoint, methods) =>
          approveNetworkGrant(
            `${ctx.require(id).manifest.name} (${id})`,
            endpoint,
            methods,
            controller.signal,
          ),
        controller.signal,
      );
    else if (effect.kind.startsWith("storage-")) {
      const p = effect.payload;
      if (
        !p ||
        typeof p !== "object" ||
        Array.isArray(p) ||
        typeof p.key !== "string"
      )
        throw new Error("storage effect requires key");
      if (effect.kind === "storage-get") {
        value = (await ctx.readStorageKv(id))[p.key] ?? null;
      } else if (
        effect.kind === "storage-set" ||
        effect.kind === "storage-remove"
      ) {
        if (effect.kind === "storage-set" && typeof p.value !== "string")
          throw new Error("storage-set requires string value");
        const cache = await ctx.writeStorageKv(
          id,
          p.key,
          effect.kind === "storage-set" ? (p.value as string) : undefined,
          controller.signal,
        );
        if (ctx.isLive(id, instance))
          instance.worker.postMessage({
            type: "cache",
            cache,
            generation: instance.generation,
            callId: 0,
          } satisfies WorkerRequest);
        value = { ack: true };
      } else throw new Error(`unsupported storage operation: ${effect.kind}`);
    } else if (
      ["http", "ws-open", "ws-send", "ws-close"].includes(effect.kind)
    )
      value = await instance.network.execute(
        effect.kind,
        effect.payload,
        controller.signal,
        requestId,
        {
          isCurrent: () =>
            ctx.isLive(id, instance) && ctx.currentContext(instance, context),
          event: (requestId, value, current, terminal = false) =>
            ctx.completion(
              id,
              instance,
              requestId,
              true,
              value,
              undefined,
              context,
              current,
              terminal,
            ),
        },
      );
    else if (effect.kind === "sessions") value = ctx.getSessions();
    else if (effect.kind === "projects") value = ctx.getProjects();
    else if (effect.kind === "block-slots") {
      const p = effect.payload;
      if (
        !p ||
        typeof p !== "object" ||
        Array.isArray(p) ||
        !Array.isArray(p.slots)
      )
        throw new Error("block-slots requires slots array");
      const slots = p.slots as unknown as BlockSlot[];
      for (const slot of slots) {
        validateBlockSlot(slot);
        if (
          typeof slot.block_id !== "string" ||
          typeof slot.slot_id !== "string"
        )
          throw new Error("invalid block slot identity");
      }
      ctx.applyBlockSlots(id, instance, slots, context);
      value = { ack: true };
    } else {
      const handler = ctx.getHandler();
      if (!handler)
        throw new Error(`no host adapter installed for ${effect.kind}`);
      const frozen = Object.freeze({ ...context });
      value = await abortable(
        handler({
          ...effect,
          pluginId: id,
          instanceGeneration: instance.generation,
          sessionId: context.session_id,
          requestId,
          context: frozen,
          signal: controller.signal,
        }),
        controller.signal,
      );
    }
    assertJson(value);
    finish(true, value);
  } catch (error) {
    finish(
      false,
      undefined,
      error instanceof Error ? error.message : String(error),
    );
  } finally {
    clearTimeout(timer);
    toolSignal?.removeEventListener("abort", cancelToolEffect);
    instance.controllers.delete(controller);
  }
}
