import {
  HTTP_REQUEST_TIMEOUT,
  validateHttpRequestTimeout,
} from "./http-deadline";
import {
  authorizeKind,
  hasCapabilityImport,
  PluginImportError,
  wasmSourceKind,
} from "./component";
import {
  validateToolTreePath,
  type ToolTreeDescriptor,
  type ToolTreeExecution,
  type ToolTreeHostEvent,
  type ToolTreeOperationKind,
  type ToolTreePage,
  type ToolTreeRequest,
} from "./tool-tree-schema";
import { buildPluginsInventory, type PluginChangeHint, type PluginInventoryMode } from "./inventory";
import { PluginNetwork } from "./network";
import { PluginResources } from "./resources";
import { identityKey } from "./tool-hub";
import {
  assertJson,
  overlayVariables,
  validateProjection,
  resolveViewState,
  validateBlockSlot,
  writePath,
} from "./schema";
import {
  ownRecordValue,
  setRecordValue,
  PluginStore,
  type Preferences,
} from "./store";
import {
  LIMITS,
  type BlockSlot,
  type BlockTextVariant,
  type HostEffectHandler,
  type InstalledPlugin,
  type Json,
  type PluginContext,
  type PluginToolIdentity,
  type PluginToolRequest,
  type PluginEffect,
  type PluginRegistryAPI,
  type PluginResult,
  type PluginToolChangeEvent,
  type PluginView,
  type PluginSurfaceDescriptor,
  type ToolTreeExecutionLease,
  type ToolTreeLeaseNotice,
  type ToolTreeSettledNotice,
  type ViewTarget,
  type RuntimeOptions,
  type SubmitResult,
  type VariablesChange,
} from "./types";
import type { WorkerReply, WorkerRequest } from "./protocol";
import {
  fetchValidatedBundledBytes,
  readBundledIndex,
  sha256Hex,
} from "./registry/bundled";
import { dispatchPluginEffect } from "./registry/effects";
import {
  applyToolTreeCancelPatch,
  applyValidatedToolTreeVars,
  clearToolTreeTimers,
  retireToolTreeEntry,
  settleToolTreeStep,
} from "./registry/tool-tree";
import {
  ToolTreeBindingState,
} from "./registry/tool-tree-bindings";
import {
  dispatchTreeTool,
  verifyToolTreeLiveGuards,
  type ToolTreeDispatchHost,
} from "./registry/tool-tree-dispatch";
import {
  StalePluginCall,
  type ActiveToolEntry,
  type ActiveToolTreeEntry,
  type BundledPlugin,
  type CleanupToolEntry,
  type Live,
  type Pending,
  type PluginEffectContext,
} from "./registry/types";
import { VariantRetention, type DecorationSnapshot } from "./registry/variants";

const identityEncoder = new TextEncoder();
function decorationIdentity(parts: string[]): Promise<string> {
  return sha256Hex(identityEncoder.encode(parts.map((part) =>
    `${identityEncoder.encode(part).length}:${part}`).join("")));
}
export { type BundledPlugin };
/** A tab-local owner. No Server API is imported; effects use the injected frozen bridge. */
export class PluginRegistry implements PluginRegistryAPI {
  private readonly store: PluginStore;
  private plugins = new Map<string, InstalledPlugin>();
  private live = new Map<string, Live>();
  private artifactReferences = new Map<string, string | null>();
  private listeners = new Set<() => void>();
  private toolChangeListeners = new Set<(event: PluginToolChangeEvent) => void>();
  private snapshot: readonly InstalledPlugin[] = [];
  private preferences: Preferences = { sessions: {}, tombstones: [] };
  private preferenceWrites: Promise<void> = Promise.resolve();
  private updatePreferences(update: (draft: Preferences) => void): Promise<void> {
    const operation = this.preferenceWrites.then(async () => {
      this.assertActive();
      const draft = structuredClone(this.preferences);
      update(draft);
      await this.store.savePreferences(draft);
      this.assertActive();
      this.preferences = draft;
    });
    this.preferenceWrites = operation.catch(() => {});
    return operation;
  }
  private resultContexts = new WeakMap<PluginResult, PluginContext>();
  private decorationSnapshots = new WeakMap<PluginContext, DecorationSnapshot>();
  // Streams and native consent have a live user-facing lifecycle. Keep the
  // existing bounded receipt observation for ordinary, potentially mutating HTTP.
  private cancelOnSurfaceHide = new WeakSet<AbortController>();
  private pending = new Map<number, Pending>();
  private cleanupTools = new Map<string, CleanupToolEntry>();
  private toolSeen = new Set<string>();
  private tools = new Map<string, ActiveToolEntry>();
  private toolTreeOps = new Map<string, ActiveToolTreeEntry>();
  private readonly toolTreeState = new ToolTreeBindingState();
  private currentTreeLease: ToolTreeLeaseNotice = {
    role: null,
    leaseId: null,
    leaseGeneration: 0,
    sessionId: null,
    catalogDigest: null,
  };
  private generation = 0;
  private callId = 0;
  private sessionId: string | null = null;
  private sessionTransition = 0;
  private sessions: Json[] = [];
  private projects: Json[] = [];
  private environment: {
    locale?: string;
    theme?: string;
    target_visible?: boolean;
  } = {};
  private handler?: HostEffectHandler;
  private disposed = false;
  private initialized?: Promise<void>;
  private slots = new Map<string, BlockSlot & { pluginId: string }>();
  private readonly retention = new VariantRetention();
  getBlockVariants(
    blockId: string,
    sourceText?: string,
  ): readonly (BlockTextVariant & { pluginId: string })[] {
    return this.retention.getBlockVariants(
      blockId,
      sourceText,
      (pluginId) =>
        this.isEnabled(pluginId) &&
        this.plugins.get(pluginId)?.status === "ready",
    );
  }
  private retireVariantSurfaces(
    blockId: string,
    pluginId?: string,
    variantId?: string,
  ): void {
    for (const [id, instance] of this.live) {
      if (pluginId !== undefined && pluginId !== id) continue;
      for (const [key, mount] of instance.surfaces) {
        if (
          mount.descriptor.target === "block-slot" &&
          mount.descriptor.block_id === blockId &&
          (variantId === undefined || mount.descriptor.slot_id === variantId)
        ) {
          instance.surfaces.delete(key);
          instance.trees.delete(key);
          for (const [controller, surfaceId] of instance.controllers)
            if (surfaceId === key) {
              controller.abort(new Error("block variant retired"));
              instance.controllers.delete(controller);
            }
        }
      }
      instance.network.retireStale();
    }
  }
  private historyGeneration = 0;
  constructor(private readonly options: RuntimeOptions) {
    this.store = new PluginStore(
      JSON.stringify([new URL(options.serverOrigin).origin, options.ownerId]),
    );
    this.handler = options.effectHandler;
  }
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  getSnapshot = (): readonly InstalledPlugin[] => this.snapshot;
  private publish(): void {
    this.snapshot = [...this.plugins.values()]
      .sort(
        (a, b) =>
          a.priority - b.priority || a.manifest.id.localeCompare(b.manifest.id),
      )
      .map((p) => ({ ...p }));
    for (const listener of this.listeners) listener();
  }
  initialize(): Promise<void> {
    return (this.initialized ??= this.load());
  }
  private assertActive(): void {
    if (this.disposed) throw new Error("plugin registry disposed");
  }
  private async installBundled(
    item: BundledPlugin,
    invocation?: { sessionId: string | null; transition: number },
  ): Promise<boolean> {
    const bytes = await fetchValidatedBundledBytes(item, () =>
      this.assertActive(),
    );
    if (this.plugins.has(item.id)) return false;
    await this.importComponent(
      bytes,
      {
        replace: false,
        expectedId: item.id,
        enabledByDefault: item.default_enabled,
      },
      invocation,
    );
    return true;
  }
  async restoreBundled(): Promise<number> {
    this.assertActive();
    const invocation = {
      sessionId: this.sessionId,
      transition: this.sessionTransition,
    };
    const index = await readBundledIndex(() => this.assertActive());
    let restored = 0;
    for (const item of index) {
      this.assertActive();
      if (this.plugins.has(item.id)) continue;
      if (await this.installBundled(item, invocation)) restored++;
    }
    return restored;
  }
  private async load(): Promise<void> {
    this.preferences = await this.store.preferences();
    this.assertActive();
    const installed = await this.store.plugins();
    this.assertActive();
    for (const p of installed) {
      const artifact = await sha256Hex(p.bytes);
      const referenceAvailable = await this.store.registerArtifactReference(
        p.manifest.id,
        artifact,
      );
      this.assertActive();
      this.artifactReferences.set(
        p.manifest.id,
        referenceAvailable ? artifact : null,
      );
      this.plugins.set(p.manifest.id, { ...p, artifact, status: "disabled" });
    }
    this.publish();
    // Normal startup seeds fresh browsers once and never overwrites installed
    // plugins or tombstones. Only an explicit action restores tombstones.
    try {
      for (const item of await readBundledIndex(() => this.assertActive())) {
        if (this.preferences.tombstones.includes(item.id)) continue;
        if (this.plugins.has(item.id)) continue;
        await this.installBundled(item);
      }
    } catch (error) {
      console.warn(
        "Client plugin default installation failed:",
        error instanceof Error ? error.message : String(error),
      );
    }
    if (this.disposed) return;
    for (const p of this.plugins.values())
      if (this.isEnabled(p.manifest.id))
        void this.start(p.manifest.id).catch(() => {});
  }
  private createWorker(): Worker {
    if (this.disposed) throw new Error("plugin registry disposed");
    return (
      this.options.workerFactory?.() ??
      new Worker(new URL("./worker.ts", import.meta.url), { type: "module" })
    );
  }
  private context(
    generation: number,
    surface?: PluginSurfaceDescriptor,
  ): PluginContext {
    const entry = [...this.live.entries()].find(([, live]) => live.generation === generation);
    const mount = surface ? entry?.[1].surfaces.get(surface.surface_id) : undefined;
    return {
      schema_version: 1,
      server_origin: new URL(this.options.serverOrigin).origin,
      owner_id: this.options.ownerId,
      session_id: this.sessionId,
      instance_generation: generation,
      ...this.environment,
      history_generation: this.historyGeneration,
      host_http_timeout_ms: entry ? this.getHttpRequestTimeout(entry[0]) : HTTP_REQUEST_TIMEOUT.defaultMs,
      host_time_ms: Date.now(),
      host_monotonic_ms: performance.now(),
      ...(surface
        ? {
            surface: structuredClone(surface),
            surface_id: surface.surface_id,
            surface_generation: mount?.revision,
            target_visible: mount?.visible ?? true,
          }
        : {}),
    };
  }
  private bind(worker: Worker, id?: string): void {
    worker.onmessage = ({ data }: MessageEvent<WorkerReply>) => {
      if (data.type === "effect") {
        // Worker messages retain order: legitimate import effects precede their
        // call result. A delayed old effect must not gain the current history's
        // authority merely because its instance and Session are still alive.
        const pending = this.pending.get(data.callId);
        if (
          !pending ||
          (pending.isCurrent && !pending.isCurrent()) ||
          pending.worker !== worker ||
          pending.generation !== data.generation ||
          pending.historyGeneration !== this.historyGeneration ||
          pending.sessionId !== this.sessionId ||
          data.context.session_id !== pending.sessionId ||
          (pending.context.surface &&
            (this.live
              .get(id ?? "")
              ?.surfaces.get(pending.context.surface.surface_id)?.revision !==
              pending.surfaceRevision ||
              !this.live
                .get(id ?? "")
                ?.surfaces.get(pending.context.surface.surface_id)?.visible))
        )
          return;
        if (id) {
          const instance = this.live.get(id);
          if (
            instance?.worker === worker &&
            instance.generation === data.generation
          ) {
            if (!instance.ready) {
              this.fault(
                id,
                new Error("manifest must not issue host requests"),
              );
              return;
            }
            void this.effect(id, instance, data.effect, pending.context).catch(
              (e) => {
                const invId = pending.context.tool_invocation?.invocation_id;
                if (
                  invId &&
                  pending.context.tool_cleanup &&
                  this.cleanupTools.get(invId)?.isToolTree
                )
                  return;
                if (
                  pending.isToolTree ||
                  (invId && this.toolTreeOps.has(invId))
                ) {
                  if (invId) {
                    retireToolTreeEntry(
                      this.toolTreeOps,
                      invId,
                      e instanceof Error ? e : new Error(String(e)),
                    );
                  }
                  return;
                }
                this.fault(id, e);
              },
            );
          }
        }
        return;
      }
      const p = this.pending.get(data.callId);
      if (!p || p.worker !== worker || p.generation !== data.generation) return;
      clearTimeout(p.timer);
      this.pending.delete(data.callId);
      if (data.type === "error")
        p.reject(
          data.code
            ? new PluginImportError(data.code, data.error)
            : new Error(data.error),
        );
      else p.resolve(data);
    };
    worker.onerror = (event) => {
      const error = new Error(`plugin Worker failed: ${event.message}`);
      for (const [key, p] of this.pending)
        if (p.worker === worker) {
          clearTimeout(p.timer);
          this.pending.delete(key);
          p.reject(error);
        }
      if (id) this.fault(id, error);
    };
    worker.onmessageerror = () => {
      if (id)
        this.fault(id, new Error("plugin Worker message could not be decoded"));
    };
  }
  private send(
    worker: Worker,
    generation: number,
    data:
      | Omit<Extract<WorkerRequest, { type: "load" }>, "generation" | "callId">
      | Omit<Extract<WorkerRequest, { type: "call" }>, "generation" | "callId">,
    timeout: number,
    isCurrent?: () => boolean,
  ): Promise<WorkerReply> {
    if (this.pending.size >= LIMITS.pending)
      return Promise.reject(new Error("plugin exceeds 128 pending calls"));
    const callId = ++this.callId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(
        () => {
          this.pending.delete(callId);
          worker.terminate();
          const error = new Error(
            `plugin ${data.type} exceeded main-thread deadline ${timeout}ms`,
          );
          for (const [id, instance] of this.live)
            if (instance.worker === worker) this.fault(id, error);
          reject(error);
        },
        Math.max(1, timeout),
      );
      this.pending.set(callId, {
        worker,
        generation,
        historyGeneration: this.historyGeneration,
        sessionId: data.context.session_id,
        context: structuredClone(data.context),
        isCurrent,
        surfaceRevision: data.context.surface
          ? [...this.live.values()]
              .find((live) => live.worker === worker)
              ?.surfaces.get(data.context.surface.surface_id)?.revision
          : undefined,
        resolve,
        reject,
        timer,
      });
      worker.postMessage({
        ...data,
        generation,
        callId,
      } satisfies WorkerRequest);
    });
  }
  async importPlugin(
    bytes: Uint8Array,
    options: {
      replace?: boolean;
      enabledByDefault?: boolean;
      expectedId?: string;
    } = {},
  ): Promise<InstalledPlugin> {
    return this.importComponent(bytes, options);
  }
  private async importComponent(
    bytes: Uint8Array,
    options: {
      replace?: boolean;
      enabledByDefault?: boolean;
      expectedId?: string;
    },
    invocation?: { sessionId: string | null; transition: number },
  ): Promise<InstalledPlugin> {
    this.assertActive();
    wasmSourceKind(bytes);
    const worker = this.createWorker(),
      generation = ++this.generation;
    this.bind(worker);
    let reply: WorkerReply;
    try {
      reply = await this.send(
        worker,
        generation,
        {
          type: "load",
          bytes: bytes.slice(),
          context: this.context(generation),
          cache: {},
          sessions: this.sessions,
          projects: this.projects,
        },
        LIMITS.startupMs,
      );
    } finally {
      worker.terminate();
    }
    this.assertActive();
    if (reply.type !== "loaded")
      throw new Error("unexpected Component inspection response");
    const storedBytes = reply.normalizedBytes ?? bytes;
    if (
      !(storedBytes instanceof Uint8Array) ||
      wasmSourceKind(storedBytes) !== "component" ||
      (reply.normalizedBytes !== undefined && reply.sourceKind !== "core") ||
      (reply.sourceKind === "core" && reply.normalizedBytes === undefined)
    )
      throw new Error("invalid normalized Component inspection response");
    if (
      options.expectedId !== undefined &&
      reply.manifest.id !== options.expectedId
    )
      throw new Error(
        `update expected plugin ${options.expectedId}, but Component manifest declares ${reply.manifest.id}`,
      );
    const id = reply.manifest.id,
      old = this.plugins.get(id);
    if (old && !options.replace)
      throw new PluginImportError(
        "already-installed",
        `plugin already installed: ${id}; use update`,
      );
    if (!old && this.plugins.size >= 64)
      throw new Error("client installation exceeds 64 plugins");
    if (
      [...this.plugins.values()].reduce(
        (sum, p) => sum + (p.manifest.id === id ? 0 : p.bytes.length),
        storedBytes.length,
      ) >
      64 * 1024 * 1024
    )
      throw new Error("installed plugin Components exceed 64 MiB total");
    const artifact = await sha256Hex(storedBytes);
    const referenceAvailable = await this.store.registerArtifactReference(
      id,
      artifact,
    );
    this.assertActive();
    this.stop(id);
    const p: InstalledPlugin = {
      manifest: reply.manifest,
      imports: reply.imports,
      bytes: storedBytes.slice(),
      abi: reply.abi,
      importFormat: reply.sourceKind,
      providesTools: reply.providesTools,
      providesLegacyTools: reply.providesLegacyTools,
      providesToolTree: reply.providesToolTree,
      artifact,
      priority: old?.priority ?? this.plugins.size,
      enabledByDefault:
        old?.enabledByDefault ?? options.enabledByDefault ?? false,
      status: "disabled",
    };
    await this.store.put(p);
    this.assertActive();
    this.plugins.set(id, p);
    this.artifactReferences.set(id, referenceAvailable ? artifact : null);
    await this.updatePreferences((draft) => {
      draft.tombstones = draft.tombstones.filter(
        (x) => x !== id,
      );
      if (invocation?.sessionId !== undefined && invocation.sessionId !== null) {
        let choices = ownRecordValue(
          draft.sessions,
          invocation.sessionId,
        );
        if (!choices) {
          choices = {};
          setRecordValue(
            draft.sessions,
            invocation.sessionId,
            choices,
          );
        }
        setRecordValue(choices, id, p.enabledByDefault);
      }
    });
    this.assertActive();
    this.publish();
    if (
      (!invocation ||
        (invocation.sessionId === this.sessionId &&
          invocation.transition === this.sessionTransition)) &&
      this.isEnabled(id)
    )
      await this.start(id);
    return { ...this.plugins.get(id)! };
  }
  async remove(id: string): Promise<void> {
    this.stop(id);
    await this.store.remove(id);
    this.plugins.delete(id);
    this.artifactReferences.delete(id);
    await this.updatePreferences((draft) => {
      if (!draft.tombstones.includes(id))
        draft.tombstones.push(id);
      for (const enabled of Object.values(draft.sessions))
        delete enabled[id];
    });
    this.publish();
  }
  async restart(id: string): Promise<void> {
    this.assertActive();
    const p = this.require(id);
    if (!this.isEnabled(id))
      throw new Error(`plugin is disabled in the current Session: ${id}`);
    const session = this.sessionId,
      transition = this.sessionTransition;
    this.stop(id);
    p.error = undefined;
    p.status = "disabled";
    this.publish();
    // Publishing may synchronously change scope or enablement through a listener.
    if (
      session !== this.sessionId ||
      transition !== this.sessionTransition ||
      !this.isEnabled(id)
    )
      throw new StalePluginCall(
        "Session or enablement changed during plugin restart",
      );
    await this.start(id);
    if (session !== this.sessionId || transition !== this.sessionTransition)
      throw new StalePluginCall("Session changed during plugin restart");
  }
  async reset(id: string): Promise<void> {
    this.require(id);
    this.stop(id);
    await this.store.clearKV(id);
    PluginResources.reset(this.options.serverOrigin, this.options.ownerId, id);
    const p = this.require(id);
    p.error = undefined;
    p.status = "disabled";
    this.publish();
    if (this.isEnabled(id)) await this.start(id);
  }
  async setDefaultEnabled(id: string, enabled: boolean): Promise<void> {
    const p = this.require(id);
    p.enabledByDefault = enabled;
    await this.store.put(p);
    this.publish();
    if (!this.sessionId) {
      if (enabled) await this.start(id);
      else this.stop(id);
    }
  }
  async setEnabled(
    id: string,
    sessionId: string,
    enabled: boolean,
  ): Promise<void> {
    this.require(id);
    await this.updatePreferences((draft) => {
      let choices = ownRecordValue(draft.sessions, sessionId);
      if (!choices) {
        choices = {};
        setRecordValue(draft.sessions, sessionId, choices);
      }
      setRecordValue(choices, id, enabled);
    });
    if (sessionId === this.sessionId) {
      if (enabled) await this.start(id);
      else this.stop(id);
    }
    this.publish();
  }
  isEnabled(id: string, sessionId: string | null = this.sessionId): boolean {
    const p = this.plugins.get(id);
    if (!p) return false;
    const saved = sessionId
      ? ownRecordValue(this.preferences.sessions, sessionId)
      : undefined;
    return saved ? (ownRecordValue(saved, id) ?? false) : p.enabledByDefault;
  }
  async setPriority(id: string, priority: number): Promise<void> {
    if (!Number.isFinite(priority) || Math.abs(priority) > 1000000)
      throw new Error("plugin priority outside supported range");
    const p = this.require(id);
    p.priority = priority;
    await this.store.put(p);
    this.publish();
  }
  async setSession(
    sessionId: string | null,
    snapshots?: { sessions?: Json[]; projects?: Json[] },
  ): Promise<void> {
    if (sessionId === this.sessionId) {
      if (!snapshots) return;
      this.sessions = structuredClone(snapshots.sessions ?? this.sessions);
      this.projects = structuredClone(snapshots.projects ?? this.projects);
      assertJson(this.sessions);
      assertJson(this.projects);
      for (const instance of this.live.values())
        instance.worker.postMessage({
          type: "snapshots",
          sessions: this.sessions,
          projects: this.projects,
          generation: instance.generation,
          callId: 0,
        } satisfies WorkerRequest);
      this.observe("session-list-changed", {
        sessions: this.sessions,
        projects: this.projects,
      });
      return;
    }
    const transition = ++this.sessionTransition;
    this.toolTreeState.retireAll();
    for (const id of this.live.keys()) this.stop(id);
    this.sessionId = sessionId;
    if (sessionId && !ownRecordValue(this.preferences.sessions, sessionId)) {
      await this.updatePreferences((draft) => {
        setRecordValue(
          draft.sessions,
          sessionId,
          Object.fromEntries(
            [...this.plugins.values()].map((p) => [
              p.manifest.id,
              p.enabledByDefault,
            ]),
          ),
        );
      });
    }
    if (transition !== this.sessionTransition || this.disposed) return;
    this.sessions = structuredClone(snapshots?.sessions ?? this.sessions);
    this.projects = structuredClone(snapshots?.projects ?? this.projects);
    this.slots.clear();
    this.retention.clear();
    this.historyGeneration++;
    this.publish();
    await Promise.all(
      [...this.plugins.keys()]
        .filter((id) => this.isEnabled(id))
        .map((id) => this.start(id).catch(() => {})),
    );
  }
  setEffectHandler(handler: HostEffectHandler): void {
    this.handler = handler;
  }
  setEnvironment(environment: {
    locale?: string;
    theme?: string;
    target_visible?: boolean;
  }): void {
    this.environment = { ...this.environment, ...environment };
    this.observe("environment-changed", environment as Json);
  }
  getHttpRequestTimeout(id: string): number {
    this.require(id);
    return ownRecordValue(this.preferences.request_timeout_ms ?? {}, id) ?? HTTP_REQUEST_TIMEOUT.defaultMs;
  }
  async setHttpRequestTimeout(id: string, timeoutMs: number): Promise<void> {
    this.assertActive();
    this.require(id);
    validateHttpRequestTimeout(timeoutMs);
    await this.updatePreferences((draft) => {
      draft.request_timeout_ms ??= {};
      setRecordValue(draft.request_timeout_ms, id, timeoutMs);
    });
    this.publish();
  }
  private require(id: string): InstalledPlugin {
    const p = this.plugins.get(id);
    if (!p) throw new Error(`plugin is not installed: ${id}`);
    return p;
  }
  private async start(id: string): Promise<void> {
    const previous = this.live.get(id);
    if (previous) return previous.queue.then(() => {});
    const p = this.require(id);
    if (!p.artifact) throw Error("Plugin artifact pin is unavailable");
    const resources = new PluginResources(
      this.options.serverOrigin,
      this.options.ownerId,
      id,
      p.artifact,
      (event) => {
        if (this.live.get(id) !== instance) return;
        this.toolTreeState.invalidateProvider(
          id,
          event.all ? undefined : event.resourceId,
        );
        this.emitToolChange({
          kind: "resource-changed",
          pluginId: id,
          ...(!event.all && event.resourceId
            ? { resourceId: event.resourceId }
            : {}),
        });
      },
    );
    const worker = this.createWorker(),
      generation = ++this.generation;
    const instance: Live = {
      worker,
      generation,
      vars: {},
      trees: new Map(),
      surfaces: new Map(),
      surfaceSequence: 0,
      renderTimes: [],
      eventTimes: [],
      queue: Promise.resolve(),
      queued: 0,
      controllers: new Map(),
      resources,
      network: new PluginNetwork(
        p.manifest,
        (requestId, value) =>
          this.completion(id, instance, requestId, true, value),
        resources,
      ),
      ready: false,
      effectIds: new Set(),
      effectSequence: 0,
    };
    this.live.set(id, instance);
    this.bind(worker, id);
    p.status = "loading";
    p.error = undefined;
    this.publish();
    const load = async () => {
      try {
        const cache = await this.store.kv(id);
        if (this.live.get(id) !== instance) return;
        const reply = await this.send(
          worker,
          generation,
          {
            type: "load",
            bytes: p.bytes,
            context: this.context(generation),
            cache,
            sessions: this.sessions,
            projects: this.projects,
          },
          LIMITS.startupMs,
        );
        if (
          reply.type !== "loaded" ||
          JSON.stringify(reply.imports) !== JSON.stringify(p.imports) ||
          JSON.stringify(reply.manifest) !== JSON.stringify(p.manifest)
        )
          throw new Error(
            "installed Component inspection differs from persisted manifest/imports",
          );
        if (this.live.get(id) !== instance) return;
        p.abi = reply.abi;
        p.providesTools = reply.providesTools;
        p.providesLegacyTools = reply.providesLegacyTools;
        p.providesToolTree = reply.providesToolTree;
        const artifact = await sha256Hex(p.bytes);
        const referenceAvailable = await this.store.registerArtifactReference(
          id,
          artifact,
        );
        if (this.live.get(id) !== instance) return;
        p.artifact = artifact;
        this.artifactReferences.set(id, referenceAvailable ? artifact : null);
        instance.ready = true;
        const session = this.sessionId,
          deadline = Date.now() + LIMITS.callMs;
        let init: PluginResult;
        for (;;) {
          const remaining = deadline - Date.now();
          if (remaining <= 0)
            throw new Error("plugin init exceeded history recovery deadline");
          try {
            init = await this.invoke(
              id,
              instance,
              "init",
              [JSON.stringify(this.context(generation))],
              remaining,
            );
            break;
          } catch (error) {
            // History can arrive while the initial subscription is loading.
            // Reinitialize only the retained instance, sharing one call budget.
            if (
              !(error instanceof StalePluginCall) ||
              this.live.get(id) !== instance ||
              session !== this.sessionId
            )
              throw error;
          }
        }
        this.apply(id, instance, init);
        p.status = "ready";
        if (!referenceAvailable)
          p.error =
            "Plugin artifact reference is ambiguous; short discovery is unavailable; use the full SHA-256";
        this.publish();
        if (this.retention.settledSize) {
          const history = this.historyGeneration,
            blocks = this.retention.settledPayloads();
          queueMicrotask(() => {
            if (
              this.live.get(id) !== instance ||
              history !== this.historyGeneration
            )
              return;
            void this.enqueue(id, async (live) => {
              const r = await this.invoke(
                id,
                live,
                "onPhase",
                [
                  "settled-blocks",
                  JSON.stringify({ blocks }),
                  JSON.stringify(live.vars),
                  JSON.stringify(this.context(live.generation)),
                ],
                LIMITS.callMs,
              );
              this.apply(id, live, r);
            }).catch((error) => {
              if (
                !(error instanceof StalePluginCall) &&
                this.live.get(id) === instance
              )
                this.fault(id, error);
            });
          });
        }
      } catch (error) {
        if (this.live.get(id) === instance) this.fault(id, error);
        throw error;
      }
    };
    instance.queue = load();
    return instance.queue.then(() => {});
  }
  private stop(id: string): void {
    this.toolTreeState.invalidateProvider(id);
    const instance = this.live.get(id);
    if (instance) {
      this.live.delete(id);
      instance.worker.terminate();
      instance.network.close();
      instance.resources.close();
      for (const [key, cleanup] of this.cleanupTools)
        if (cleanup.instance === instance) {
          if (cleanup.timer !== undefined) clearTimeout(cleanup.timer);
          this.cleanupTools.delete(key);
          cleanup.controller.abort();
        }
      for (const [key, tool] of this.tools)
        if (tool.instance === instance) {
          this.tools.delete(key);
          tool.controller.abort();
          tool.reject(
            new Error("Plugin authority retired; outcome may be unknown"),
          );
        }
      for (const [key, entry] of this.toolTreeOps)
        if (entry.instance === instance)
          retireToolTreeEntry(
            this.toolTreeOps,
            key,
            new Error("Plugin authority retired; outcome may be unknown"),
          );
      for (const controller of instance.controllers.keys()) controller.abort();
      for (const [key, p] of this.pending)
        if (p.worker === instance.worker) {
          clearTimeout(p.timer);
          this.pending.delete(key);
          p.reject(new StalePluginCall("plugin instance ended"));
        }
    }
    this.retention.clearPluginVariants(id);
    for (const [key, slot] of this.slots)
      if (slot.pluginId === id) this.slots.delete(key);
    const plugin = this.plugins.get(id);
    if (plugin && plugin.status !== "faulted") plugin.status = "disabled";
    this.publish();
  }
  private fault(id: string, error: unknown): void {
    this.stop(id);
    const p = this.plugins.get(id);
    if (p) {
      p.status = "faulted";
      p.error = error instanceof Error ? error.message : String(error);
      this.publish();
    }
  }
  private async invoke(
    id: string,
    instance: Live,
    method:
      | "init"
      | "renderView"
      | "onAction"
      | "onPhase"
      | "startTool"
      | "cancelTool",
    args: string[],
    timeout: number,
    surface?: PluginSurfaceDescriptor,
    captured?: PluginContext,
    isCurrent?: () => boolean,
  ): Promise<PluginResult> {
    if (this.live.get(id) !== instance)
      throw new StalePluginCall("stale plugin instance");
    const authority = captured ?? {
        ...this.context(instance.generation, surface),
        user_action: method === "onAction",
        invocation_id: crypto.randomUUID(),
      },
      context: PluginContext = {
        ...authority,
        host_time_ms: Date.now(),
        host_monotonic_ms: performance.now(),
       },
       history = this.historyGeneration;
    const surfaceRevision = surface
      ? instance.surfaces.get(surface.surface_id)?.revision
      : undefined;
    const checkScope = () => {
      if (
        this.live.get(id) !== instance ||
        context.session_id !== this.sessionId ||
        history !== this.historyGeneration ||
        (surface &&
          (instance.surfaces.get(surface.surface_id)?.revision !== surfaceRevision ||
            instance.surfaces.get(surface.surface_id)?.visible === false))
      ) throw new StalePluginCall("stale plugin call result discarded");
    };
    if (hasCapabilityImport(this.require(id).imports, "conversation")) {
      const snapshot: DecorationSnapshot = {
        settledBlocks: this.retention.settledIdentities(),
        ownedVariants: this.retention.ownedIdentities(id),
        ownedSlots: [...this.slots.values()]
          .filter((slot) => slot.pluginId === id)
          .map((slot) => [slot.block_id, slot.slot_id]),
      };
      [context.settled_blocks, context.owned_block_variants, context.owned_block_slots] =
        await Promise.all([
          snapshot.settledBlocks,
          snapshot.ownedVariants,
          snapshot.ownedSlots,
        ].map((entries) => Promise.all(entries.map(decorationIdentity))));
      checkScope();
      this.decorationSnapshots.set(context, snapshot);
    }
    args = [...args];
    args[args.length - 1] = JSON.stringify(context);
    const response = await this.send(
      instance.worker,
      instance.generation,
      { type: "call", method, args, context },
      timeout,
      isCurrent,
    );
    checkScope();
    if (response.type !== "result")
      throw new Error("unexpected plugin call response");
    this.resultContexts.set(response.result, context);
    return response.result;
  }
  private enqueue<T>(
    id: string,
    work: (instance: Live) => Promise<T>,
  ): Promise<T> {
    const instance = this.live.get(id);
    if (!instance)
      return Promise.reject(new Error(`plugin ${id} is not enabled/ready`));
    const now = Date.now();
    instance.eventTimes = instance.eventTimes.filter((t) => now - t < 1000);
    if (
      instance.queued >= LIMITS.eventQueue ||
      instance.eventTimes.length >= LIMITS.eventQueue
    ) {
      this.fault(
        id,
        new Error("plugin exceeds 128 queued events or events per second"),
      );
      return Promise.reject(
        new Error("plugin event queue/rate quota exceeded"),
      );
    }
    instance.eventTimes.push(now);
    instance.queued++;
    const history = this.historyGeneration,
      session = this.sessionId;
    const task = instance.queue.then(() => {
      if (
        this.live.get(id) !== instance ||
        history !== this.historyGeneration ||
        session !== this.sessionId
      )
        throw new StalePluginCall("stale plugin event dropped");
      return work(instance);
    });
    instance.queue = task
      .catch(() => {})
      .finally(() => {
        instance.queued--;
      });
    return task;
  }
  private apply(
    id: string,
    instance: Live,
    r: PluginResult,
    target?: string,
    context?: PluginContext,
  ): void {
    if (this.live.get(id) !== instance) return;
    const invoked = this.resultContexts.get(r);
    const decoration = invoked && this.decorationSnapshots.get(invoked);
    context ??= invoked;
    // Share the actual invocation's HTTP snapshot and decoration proof while
    // preserving explicit surface/tool authority for its returned effects.
    if (context && invoked && context !== invoked) {
      context = { ...context, host_http_timeout_ms: invoked.host_http_timeout_ms };
      if (decoration) this.decorationSnapshots.set(context, decoration);
    }
    const vars = r.vars_patch
      ? { ...instance.vars, ...r.vars_patch }
      : instance.vars;
    assertJson(vars);
    const trees = new Map(instance.trees);
    const retiredSurfaces = new Set<string>();
    let slots = this.slots;
    if (r.remove_block_slots !== undefined) {
      authorizeKind(this.require(id).imports, "block-slots");
      if (
        !Array.isArray(r.remove_block_slots) ||
        r.remove_block_slots.length > 128
      )
        throw new Error("block slot removal quota exceeded");
      slots = new Map(slots);
      const seen = new Set<string>();
      for (const removal of r.remove_block_slots) {
        const pair = JSON.stringify([removal.block_id, removal.slot_id]);
        if (seen.has(pair))
          throw new Error("duplicate block slot removal identity");
        seen.add(pair);
        const key = JSON.stringify([id, removal.block_id, removal.slot_id]);
        const existing = slots.get(key);
        if (!existing && !this.retention.hasSettled(removal.block_id) &&
            decoration?.ownedSlots.some(([block, slot]) =>
              block === removal.block_id && slot === removal.slot_id,
            )) continue;
        if (
          !existing ||
          existing.pluginId !== id ||
          existing.block_id !== removal.block_id ||
          existing.slot_id !== removal.slot_id
        )
          throw new Error(
            "block slot removal does not address an existing owned slot",
          );
        slots.delete(key);
        for (const [surfaceId, mount] of instance.surfaces) {
          if (
            mount.descriptor.target === "block-slot" &&
            mount.descriptor.block_id === removal.block_id &&
            mount.descriptor.slot_id === removal.slot_id
          ) {
            retiredSurfaces.add(surfaceId);
            trees.delete(surfaceId);
          }
        }
      }
    }
    if (r.view_output && target) {
      if (retiredSurfaces.has(target))
        throw new Error("retired block slot cannot publish a replacement view");
      trees.set(target, r.view_output);
    }
    for (const output of trees.values()) {
      if (output.tree) validateProjection(output.tree, vars);
      if (output.mode === "webview-html")
        resolveViewState(output.viewState, vars);
    }
    if (r.block_slots) {
      authorizeKind(this.require(id).imports, "block-slots");
      if (r.block_slots.length > 64)
        throw new Error("plugin exceeds 64 settled slots per call");
      slots = new Map(slots);
      for (const slot of r.block_slots) {
        validateBlockSlot(slot);
        if (slot.tree) validateProjection(slot.tree, vars);
        if (!this.retention.hasSettled(slot.block_id)) {
          if (decoration?.settledBlocks.some(([block]) => block === slot.block_id)) continue;
          throw new Error(
            `decoration target is not a settled block: ${slot.block_id}`,
          );
        }
        slots.set(JSON.stringify([id, slot.block_id, slot.slot_id]), {
          ...slot,
          pluginId: id,
        });
      }
      if (slots.size > 512)
        throw new Error("plugin settled slot quota exceeds 512");
    }
    for (const slot of slots.values())
      if (slot.pluginId === id && slot.tree)
        validateProjection(slot.tree, vars);
    if (
      r.block_variants !== undefined ||
      r.remove_block_variants !== undefined
    )
      authorizeKind(this.require(id).imports, "block-slots");
    const variantPlan = this.retention.planMutations(
      id,
      r.block_variants,
      r.remove_block_variants,
      decoration,
    );
    for (const effect of r.effects ?? [])
      authorizeKind(this.require(id).imports, effect.kind);
    // A rejected projection/patch must not publish a terminal tool success or
    // abort its observation scope before the complete result passes admission.
    if (r.tool_completion) {
      const c = r.tool_completion;
      const tool = this.tools.get(c.identity.invocation_id);
      if (
        !tool ||
        tool.pluginId !== id ||
        tool.instance !== instance ||
        identityKey(c.identity) !== identityKey(tool.identity) ||
        !this.currentContext(instance, tool.context)
      )
        throw new StalePluginCall(
          "Tool completion identity expired or differs",
        );
      if (c.status !== "pending") {
        this.tools.delete(c.identity.invocation_id);
        tool.controller.abort();
        if (c.status === "completed" && c.output !== undefined)
          tool.resolve(c.output);
        else
          tool.reject(
            new Error(
              (c.error ?? "Plugin tool failed") +
                (c.outcome_unknown
                  ? "; outcome unknown; do not retry automatically"
                  : ""),
            ),
          );
      }
    }
    // All sibling slots, projections, effects and terminal receipts validated.
    // Retire old mounts before publishing new variables so index reuse cannot
    // route another block's projection into an evicted iframe.
    for (const surfaceId of retiredSurfaces)
      instance.surfaces.delete(surfaceId);
    for (const [controller, surfaceId] of instance.controllers) {
      if (surfaceId !== undefined && retiredSurfaces.has(surfaceId)) {
        controller.abort(new Error("block slot retired"));
        instance.controllers.delete(controller);
      }
    }
    instance.network.retireStale();
    instance.vars = vars;
    instance.trees = trees;
    this.slots = slots;
    variantPlan.commit();
    for (const removal of variantPlan.retirements)
      this.retireVariantSurfaces(removal.block_id, id, removal.variant_id);
    for (const effect of r.effects ?? [])
      void this.effect(
        id,
        instance,
        effect,
        context ?? this.context(instance.generation),
      ).catch((error) => this.fault(id, error));
    if (r.rerender) {
      const targets = [...instance.trees.keys()];
      // Keep each mounted output until its forced render validates and replaces it.
      // Publishing an empty cache here would unmount HTML documents and drafts
      // before the queued render/host completion can acknowledge the action.
      for (const name of targets) {
        const mounted = instance.surfaces.get(name);
        if (mounted?.visible)
          void this.render(
            id,
            mounted.descriptor.target,
            true,
            mounted.descriptor,
          ).catch(() => {});
      }
    }
    this.publish();
  }
  private surface(
    target: string,
    descriptor?: PluginSurfaceDescriptor,
  ): PluginSurfaceDescriptor {
    if (
      ![
        "sidebar",
        "expanded-page",
        "session-tab",
        "block-slot",
        "setting-page",
      ].includes(target)
    )
      throw new Error(`unsupported view target: ${target}`);
    const surface = descriptor ?? {
      surface_id: `default:${target}`,
      target: target as ViewTarget,
    };
    if (
      surface.target !== target ||
      !surface.surface_id ||
      surface.surface_id.length > 512
    )
      throw new Error("invalid host surface identity/target");
    if (target === "block-slot" && (!surface.block_id || !surface.slot_id))
      throw new Error("block surface requires exact block and slot identity");
    return structuredClone(surface);
  }
  releaseSurface(id: string, descriptor: PluginSurfaceDescriptor): void {
    const instance = this.live.get(id);
    if (!instance) return;
    this.setSurfaceVisible(id, descriptor, false);
    instance.surfaces.delete(descriptor.surface_id);
    instance.trees.delete(descriptor.surface_id);
    instance.network.retireStale();
  }
  setSurfaceVisible(
    id: string,
    descriptor: PluginSurfaceDescriptor,
    visible: boolean,
  ): void {
    const surface = this.surface(descriptor.target, descriptor),
      instance = this.live.get(id);
    if (!instance) return;
    const previous = instance.surfaces.get(surface.surface_id);
    if (
      previous &&
      JSON.stringify(previous.descriptor) !== JSON.stringify(surface)
    )
      throw new Error(
        "surface identity cannot be rebound to another target/block",
      );
    // Cleanup after eviction/reset must not recreate a retired mount.
    if (!previous && !visible) return;
    if (visible && surface.block_id && !this.retention.hasSettled(surface.block_id))
      throw new StalePluginCall(
        "block surface is not settled in the current history",
      );
    if (
      visible &&
      surface.target === "block-slot" &&
      !this.slots.has(JSON.stringify([id, surface.block_id, surface.slot_id])) &&
      !(
        surface.block_id &&
        surface.slot_id &&
        this.retention.hasVariant(id, surface.block_id, surface.slot_id)
      )
    )
      throw new StalePluginCall("block slot is absent or retired");
    if (previous?.visible === visible) return;
    if (!previous && instance.surfaces.size >= 512)
      throw new Error("plugin exceeds 512 surface identities per instance");
    instance.surfaces.set(surface.surface_id, {
      descriptor: surface,
      visible,
      revision: ++instance.surfaceSequence,
    });
    if (!visible) {
      instance.trees.delete(surface.surface_id);
      for (const [controller, surfaceId] of instance.controllers)
        if (surfaceId === surface.surface_id && this.cancelOnSurfaceHide.has(controller))
          controller.abort(new Error("plugin network surface retired"));
    }
    instance.network.retireStale();
    this.publish();
  }
  view(
    id: string,
    target: string,
    descriptor?: PluginSurfaceDescriptor,
  ): PluginView {
    const p = this.require(id),
      instance = this.live.get(id),
      surface = this.surface(target, descriptor),
      output = instance?.trees.get(surface.surface_id);
    return {
      pluginId: id,
      target,
      mode: output?.mode ?? "native-json",
      content: output?.content,
      viewState:
        output?.mode === "webview-html"
          ? resolveViewState(output.viewState, instance?.vars ?? {})
          : output?.viewState,
      tree: output?.tree ?? null,
      vars: instance?.vars ?? {},
      surface,
      instanceGeneration: instance?.generation,
      historyGeneration: this.historyGeneration,
      status: p.status,
      error: p.error,
    };
  }
  async render(
    id: string,
    target: string,
    force = false,
    descriptor?: PluginSurfaceDescriptor,
  ): Promise<PluginView> {
    const p = this.require(id),
      surface = this.surface(target, descriptor);
    if (!p.manifest.targets.includes(target as ViewTarget))
      throw new Error(`plugin ${id} does not declare target ${target}`);
    if (!this.isEnabled(id)) return this.view(id, target, surface);
    const existing = this.live.get(id);
    if (existing && !existing.surfaces.has(surface.surface_id))
      this.setSurfaceVisible(id, surface, true);
    const originRevision = existing?.surfaces.get(surface.surface_id)?.revision;
    if (existing?.trees.has(surface.surface_id) && !force)
      return this.view(id, target, surface);
    await this.enqueue(id, async (instance) => {
      if (!instance.surfaces.has(surface.surface_id)) {
        if (originRevision !== undefined)
          throw new StalePluginCall("render surface was retired");
        this.setSurfaceVisible(id, surface, true);
      }
      const mount = instance.surfaces.get(surface.surface_id)!;
      if (
        !mount.visible ||
        (originRevision !== undefined && mount.revision !== originRevision) ||
        (surface.block_id && !this.retention.hasSettled(surface.block_id))
      )
        throw new StalePluginCall(
          "surface is hidden, retired or outside current settled history",
        );
      if (instance.trees.has(surface.surface_id) && !force) return;
      const now = Date.now();
      instance.renderTimes = instance.renderTimes.filter((t) => now - t < 1000);
      if (instance.renderTimes.length >= LIMITS.rendersPerSecond)
        throw new Error("plugin exceeds 12 structural renders per second");
      instance.renderTimes.push(now);
      const ctx = this.context(instance.generation, surface);
      const r = await this.invoke(
        id,
        instance,
        "renderView",
        [target, JSON.stringify(instance.vars), JSON.stringify(ctx)],
        LIMITS.callMs,
        surface,
      );
      if (!r.view_output)
        throw new Error("render-view did not return a typed view output");
      this.apply(id, instance, r, surface.surface_id, ctx);
    }).catch((error) => {
      if (!(error instanceof StalePluginCall)) this.fault(id, error);
      throw error;
    });
    return this.view(id, target, surface);
  }
  async action(
    id: string,
    action: string,
    payload: Json = null,
    descriptor?: PluginSurfaceDescriptor,
  ): Promise<void> {
    assertJson(payload);
    const surface = descriptor
      ? this.surface(descriptor.target, descriptor)
      : this.surface("sidebar");
    if (
      !descriptor &&
      this.live.has(id) &&
      !this.live.get(id)!.surfaces.has(surface.surface_id)
    )
      this.setSurfaceVisible(id, surface, true);
    const original = this.live.get(id),
      mount = original?.surfaces.get(surface.surface_id),
      revision = mount?.revision;
    if (!mount?.visible)
      throw new StalePluginCall("action surface is not mounted/visible");
    const sameDescriptor = (actual: PluginSurfaceDescriptor | undefined) =>
      actual?.surface_id === surface.surface_id && actual.target === surface.target &&
      actual.block_id === surface.block_id && actual.slot_id === surface.slot_id &&
      actual.placement === surface.placement;
    if (!sameDescriptor(mount.descriptor))
      throw new StalePluginCall("action descriptor differs from its mounted surface");
    await this.enqueue(id, async (instance) => {
      if (
        instance !== original ||
        !sameDescriptor(instance.surfaces.get(surface.surface_id)?.descriptor) ||
        instance.surfaces.get(surface.surface_id)?.revision !== revision ||
        !instance.surfaces.get(surface.surface_id)?.visible
      )
        throw new StalePluginCall("action surface was retired");
      const ctx = {
        ...this.context(instance.generation, surface),
        user_action: true,
      };
      const r = await this.invoke(
        id,
        instance,
        "onAction",
        [
          action,
          JSON.stringify(payload),
          JSON.stringify(instance.vars),
          JSON.stringify(ctx),
        ],
        LIMITS.callMs,
        surface,
      );
      this.apply(id, instance, r, undefined, ctx);
    }).catch((error) => {
      if (!(error instanceof StalePluginCall)) this.fault(id, error);
      throw error;
    });
  }
  setVariable(
    id: string,
    path: string,
    value: Json,
    descriptor?: PluginSurfaceDescriptor,
  ): void {
    const instance = this.live.get(id);
    if (!instance) throw new Error("plugin is not enabled");
    if (
      descriptor &&
      !instance.surfaces.get(
        this.surface(descriptor.target, descriptor).surface_id,
      )?.visible
    )
      throw new StalePluginCall("variable binding surface is retired");
    try {
      const vars = writePath(instance.vars, path, value);
      for (const output of instance.trees.values()) {
        if (output.tree) validateProjection(output.tree, vars);
        if (output.mode === "webview-html")
          resolveViewState(output.viewState, vars);
      }
      for (const slot of this.slots.values())
        if (slot.pluginId === id && slot.tree)
          validateProjection(slot.tree, vars);
      instance.vars = vars;
      this.publish();
    } catch (error) {
      this.fault(id, error);
    }
  }
  async beforeSubmit(
    input: string,
    options: { sessionId?: string; deadlineMs?: number } = {},
  ): Promise<SubmitResult> {
    assertJson(input);
    if (
      options.deadlineMs !== undefined &&
      (!Number.isFinite(options.deadlineMs) || options.deadlineMs <= 0)
    )
      throw new Error(
        "preprocessing deadline must be a positive finite number",
      );
    if (options.sessionId !== undefined && options.sessionId !== this.sessionId)
      throw new Error("beforeSubmit Session differs from active Session");
    const session = this.sessionId,
      history = this.historyGeneration,
      deadline =
        Date.now() +
        Math.min(options.deadlineMs ?? LIMITS.submitMs, LIMITS.submitMs);
    let transformed = input,
      changes: VariablesChange = {};
    for (const p of this.snapshot) {
      const id = p.manifest.id;
      if (!this.isEnabled(id)) continue;
      if (p.status === "faulted") throw new Error(`${id}: ${p.error}`);
      const remaining = deadline - Date.now();
      if (remaining <= 0)
        throw new Error("plugin preprocessing exceeded total 4000ms deadline");
      const r = await this.totalDeadline(
        this.enqueue(id, async (instance) => {
          const time = deadline - Date.now();
          if (time <= 0)
            throw new Error(
              "plugin preprocessing deadline exceeded in event queue",
            );
          const result = await this.invoke(
            id,
            instance,
            "onPhase",
            [
              "before-submit",
              JSON.stringify({ input: transformed }),
              JSON.stringify(instance.vars),
              JSON.stringify(this.context(instance.generation)),
            ],
            time,
          );
          this.apply(id, instance, result);
          return result;
        }),
        remaining,
        id,
      ).catch((error) => {
        if (!(error instanceof StalePluginCall)) this.fault(id, error);
        throw error;
      });
      if (session !== this.sessionId || history !== this.historyGeneration)
        throw new Error("Session/history changed during input preprocessing");
      if (r.rewritten_input !== undefined) transformed = r.rewritten_input;
      if (r.turn_variables)
        changes = overlayVariables(changes, r.turn_variables);
    }
    const freeze = (value: unknown): void => {
      if (value && typeof value === "object") {
        for (const child of Object.values(value)) freeze(child);
        Object.freeze(value);
      }
    };
    const output: SubmitResult = { input: transformed };
    if (Object.keys(changes).length)
      output.variables = structuredClone(changes);
    freeze(output);
    return output;
  }
  private totalDeadline<T>(
    work: Promise<T>,
    ms: number,
    id: string,
  ): Promise<T> {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const error = new Error(
          `plugin ${id} exceeded total preprocessing deadline`,
        );
        this.fault(id, error);
        reject(error);
      }, ms);
      work.then(
        (v) => {
          clearTimeout(timer);
          resolve(v);
        },
        (e) => {
          clearTimeout(timer);
          reject(e);
        },
      );
    });
  }
  private rememberSettled(payload: Json): void {
    this.retention.rememberSettled(payload, {
      retireVariantSurfaces: (blockId, pluginId, variantId) =>
        this.retireVariantSurfaces(blockId, pluginId, variantId),
      deleteSlotsForBlock: (blockId) => {
        for (const [key, slot] of this.slots)
          if (slot.block_id === blockId) this.slots.delete(key);
      },
      evictLiveBlockSurfaces: (blockId) => {
        for (const instance of this.live.values()) {
          for (const [key, mount] of instance.surfaces)
            if (mount.descriptor.block_id === blockId) {
              instance.surfaces.delete(key);
              instance.trees.delete(key);
            }
          instance.network.retireStale();
        }
      },
    });
  }
  observe(phase: string, payload: Json): void {
    try {
      assertJson(payload);
      if (phase === "history-reset") {
        this.historyGeneration++;
        this.toolTreeState.retireAll();
        for (const instance of this.live.values()) {
          for (const controller of instance.controllers.keys())
            controller.abort(new Error("history replaced"));
          instance.network.close();
          instance.resources.retireRequests();
          for (const [key, cleanup] of this.cleanupTools)
            if (cleanup.instance === instance) {
              if (cleanup.timer !== undefined) clearTimeout(cleanup.timer);
              this.cleanupTools.delete(key);
              cleanup.controller.abort();
            }
          for (const [key, tool] of this.tools)
            if (tool.instance === instance) {
              this.tools.delete(key);
              tool.controller.abort();
              tool.reject(
                new Error("Plugin authority retired; outcome may be unknown"),
              );
            }
          for (const [key, entry] of this.toolTreeOps)
            if (entry.instance === instance)
              retireToolTreeEntry(
                this.toolTreeOps,
                key,
                new Error("Plugin authority retired; outcome may be unknown"),
              );
          instance.trees.clear();
          for (const [key, mount] of instance.surfaces) {
            if (mount.descriptor.target === "block-slot")
              instance.surfaces.delete(key);
            else mount.revision = ++instance.surfaceSequence;
          }
        }
        this.slots.clear();
        this.retention.clear();
        this.publish();
      }
      if (phase === "settled-block") this.rememberSettled(payload);
      if (phase === "settled-blocks") {
        if (
          !payload ||
          typeof payload !== "object" ||
          Array.isArray(payload) ||
          !Array.isArray(payload.blocks)
        )
          throw new Error("settled-blocks requires blocks array");
        for (const block of payload.blocks) this.rememberSettled(block);
      }
      for (const p of this.snapshot) {
        const id = p.manifest.id;
        if (!this.isEnabled(id) || p.status !== "ready") continue;
        void this.enqueue(id, async (instance) => {
          const r = await this.invoke(
            id,
            instance,
            "onPhase",
            [
              phase,
              JSON.stringify(payload),
              JSON.stringify(instance.vars),
              JSON.stringify(this.context(instance.generation)),
            ],
            LIMITS.callMs,
          );
          this.apply(id, instance, r);
        }).catch((error) => {
          if (!(error instanceof StalePluginCall) && this.live.has(id))
            this.fault(id, error);
        });
      }
    } catch (error) {
      for (const id of [...this.live.keys()]) this.fault(id, error);
    }
  }
  getBlockSlots(
    blockId: string,
  ): readonly (BlockSlot & { pluginId: string })[] {
    return [...this.slots.values()].filter((s) => s.block_id === blockId);
  }
  subscribeToolChanges(
    listener: (event: PluginToolChangeEvent) => void,
  ): () => void {
    this.toolChangeListeners.add(listener);
    return () => this.toolChangeListeners.delete(listener);
  }
  private emitToolChange(event: PluginToolChangeEvent): void {
    for (const listener of this.toolChangeListeners) listener(event);
  }
  buildToolInventory(options: {
    mode: PluginInventoryMode;
    shortArtifacts: boolean;
    hints?: ReadonlyMap<string, PluginChangeHint>;
  }): Json[] {
    return buildPluginsInventory({
      snapshot: this.snapshot,
      isEnabled: (id) => this.isEnabled(id),
      isShortRefAvailable: (id, artifact) =>
        this.artifactReferences.get(id) === artifact,
      mode: options.mode,
      shortArtifacts: options.shortArtifacts,
      hints: options.hints,
    }) as unknown as Json[];
  }
  toolInventory(): Json[] {
    return this.buildToolInventory({ mode: "legacy", shortArtifacts: true });
  }
  async executeTool(
    request: PluginToolRequest,
    invocation: Omit<
      PluginToolIdentity,
      "artifact" | "generation" | "history_generation"
    >,
    signal: AbortSignal,
  ): Promise<Json> {
    this.assertActive();
    request = structuredClone(request);
    const id = request.plugin,
      p = this.require(id),
      instance = this.live.get(id),
      transition = this.sessionTransition,
      history = this.historyGeneration;
    if (
      !instance?.ready ||
      p.status !== "ready" ||
      !(p.providesLegacyTools ?? p.providesTools) ||
      !this.isEnabled(id) ||
      !p.artifact ||
      !/^(?:[a-f0-9]{16}|[a-f0-9]{64})$/.test(request.artifact)
    )
      throw Error(
        "Plugin provider/artifact is unavailable or changed; discover again",
      );
    let artifact = request.artifact;
    if (artifact.length === 16) {
      try {
        // Read the authoritative persisted binding on every short dispatch so
        // another tab's collision cannot be hidden by the inventory cache.
        artifact = await this.store.resolveArtifactReference(id, artifact);
      } catch (error) {
        if (
          this.live.get(id) === instance &&
          this.plugins.get(id) === p &&
          request.artifact === p.artifact.slice(0, 16)
        ) {
          this.artifactReferences.delete(id);
          p.error = error instanceof Error ? error.message : String(error);
          this.publish();
        }
        throw error;
      }
    }
    this.assertActive();
    if (
      this.live.get(id) !== instance ||
      this.plugins.get(id) !== p ||
      transition !== this.sessionTransition ||
      history !== this.historyGeneration ||
      !instance.ready ||
      p.status !== "ready" ||
      !(p.providesLegacyTools ?? p.providesTools) ||
      !this.isEnabled(id) ||
      p.artifact !== artifact
    )
      throw Error(
        "Plugin provider/artifact is unavailable or changed; discover again",
      );
    // The guest and all host-owned invocation identities retain exact bytes.
    request.artifact = artifact;
    // Delegated sessions must own their own registry; do not borrow the selected
    // main Session's authority through its execution lease.
    if (
      invocation.session_id !== this.sessionId ||
      invocation.parent_session_id !== this.sessionId
    )
      throw Error("Plugin authority is unavailable for this delegated Session");
    if (
      signal.aborted ||
      (invocation.deadline_ms > 0 && invocation.deadline_ms <= Date.now())
    )
      throw Error("Plugin invocation was cancelled or expired before dispatch");
    if (
      this.toolSeen.has(invocation.invocation_id) ||
      this.toolSeen.size >= 8192 ||
      this.tools.size + this.toolTreeOps.size >= 32
    )
      throw Error("Plugin invocation is duplicate or pending budget exceeded");
    const identity: PluginToolIdentity = {
      ...invocation,
      artifact: request.artifact,
      generation: instance.generation,
      history_generation: this.historyGeneration,
    };
    const context: PluginContext = {
      ...this.context(instance.generation),
      invocation_id: invocation.invocation_id,
      tool_invocation: identity,
    };
    this.toolSeen.add(invocation.invocation_id);
    const controller = new AbortController();
    let cancel = () => {};
    let timer: ReturnType<typeof setTimeout> | undefined;
    const completion = new Promise<Json>((resolve, reject) => {
      this.tools.set(identity.invocation_id, {
        pluginId: id,
        instance,
        identity,
        context,
        resolve,
        reject,
        controller,
      });
      cancel = () => {
        if (!this.tools.delete(identity.invocation_id)) return;
        controller.abort();
        const cleanup = {
          instance,
          identity,
          controller: new AbortController(),
          expires: Date.now() + 1000,
          used: false,
        };
        this.cleanupTools.set(identity.invocation_id, cleanup);
        setTimeout(() => {
          if (this.cleanupTools.get(identity.invocation_id) === cleanup)
            this.cleanupTools.delete(identity.invocation_id);
          cleanup.controller.abort();
        }, 1000);
        reject(
          Error(
            "Plugin invocation cancelled or deadline exceeded; outcome may be unknown; do not retry automatically",
          ),
        );
        // Cancellation is queued after the bounded synchronous export, never after
        // the unresolved tool promise. The worker is always free to process it.
        void this.enqueue(id, async (live) => {
          if (live !== instance) return;
          await this.invoke(
            id,
            live,
            "cancelTool",
            [JSON.stringify(context)],
            LIMITS.callMs,
            undefined,
            { ...context, tool_cleanup: true },
          );
        }).catch(() => {});
      };
      signal.addEventListener("abort", cancel, { once: true });
      // Nonpositive deadlines leave cancellation to the external signal.
      if (identity.deadline_ms > 0)
        timer = setTimeout(
          cancel,
          Math.max(1, Math.min(2147483647, identity.deadline_ms - Date.now())),
        );
    });
    // Only start/ack occupies the serial worker queue; event-result can now run.
    void this.enqueue(id, async (live) => {
      if (!this.tools.has(identity.invocation_id) || live !== instance) return;
      const r = await this.invoke(
        id,
        live,
        "startTool",
        [JSON.stringify(request), JSON.stringify(context)],
        LIMITS.callMs,
        undefined,
        context,
      );
      if (
        !r.tool_completion ||
        identityKey(r.tool_completion.identity) !== identityKey(identity)
      )
        throw Error("Tool provider did not acknowledge the exact invocation");
      this.apply(id, live, r, undefined, context);
    }).catch((error) => {
      const tool = this.tools.get(identity.invocation_id);
      if (tool) {
        this.tools.delete(identity.invocation_id);
        controller.abort();
        tool.reject(
          error instanceof Error ? error : Error("Plugin start failed"),
        );
      }
    });
    try {
      return await completion;
    } finally {
      clearTimeout(timer);
      signal.removeEventListener("abort", cancel);
      controller.abort();
    }
  }
  private currentContext(instance: Live, context: PluginContext): boolean {
    return (
      context.owner_id === this.options.ownerId &&
      context.session_id === this.sessionId &&
      context.instance_generation === instance.generation &&
      context.history_generation === this.historyGeneration &&
      (!context.tool_invocation ||
        (() => {
          if (context.tool_cleanup) {
            const cleanup = this.cleanupTools.get(
              context.tool_invocation.invocation_id,
            );
            return (
              !!cleanup &&
              cleanup.instance === instance &&
              Date.now() < cleanup.expires &&
              !cleanup.controller.signal.aborted &&
              identityKey(cleanup.identity) ===
                identityKey(context.tool_invocation)
            );
          }
          const tool =
            this.tools.get(context.tool_invocation.invocation_id) ??
            this.toolTreeOps.get(context.tool_invocation.invocation_id);
          return (
            !!tool &&
            tool.instance === instance &&
            !tool.controller.signal.aborted &&
            (tool.identity.deadline_ms <= 0 ||
              Date.now() < tool.identity.deadline_ms) &&
            identityKey(tool.identity) === identityKey(context.tool_invocation)
          );
        })()) &&
      (!context.surface ||
        (instance.surfaces.get(context.surface.surface_id)?.visible === true &&
          instance.surfaces.get(context.surface.surface_id)?.revision ===
            context.surface_generation))
    );
  }
  private sendToolTree(
    instance: Live,
    data: Omit<
      Extract<WorkerRequest, { type: "toolTreeCall" }>,
      "generation" | "callId"
    >,
    timeout: number,
    isCurrent?: () => boolean,
  ): Promise<WorkerReply> {
    if (this.pending.size >= LIMITS.pending)
      return Promise.reject(new Error("plugin exceeds 128 pending calls"));
    const callId = ++this.callId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(
        () => {
          this.pending.delete(callId);
          instance.worker.terminate();
          const error = new Error(
            `plugin tool-tree ${data.method} exceeded main-thread deadline ${timeout}ms`,
          );
          for (const [pid, live] of this.live)
            if (live.worker === instance.worker) this.fault(pid, error);
          reject(error);
        },
        Math.max(1, timeout),
      );
      this.pending.set(callId, {
        worker: instance.worker,
        generation: instance.generation,
        historyGeneration: this.historyGeneration,
        sessionId: data.context.session_id,
        context: structuredClone(data.context),
        isCurrent,
        isToolTree: true,
        resolve,
        reject,
        timer,
      });
      instance.worker.postMessage({
        ...data,
        generation: instance.generation,
        callId,
      } satisfies WorkerRequest);
    });
  }
  private triggerInstanceRerender(id: string, instance: Live): void {
    for (const name of [...instance.trees.keys()]) {
      const mounted = instance.surfaces.get(name);
      if (mounted?.visible)
        void this.render(
          id,
          mounted.descriptor.target,
          true,
          mounted.descriptor,
        ).catch(() => {});
    }
  }
  cancelToolTree(invocationId: string): void {
    const retired = retireToolTreeEntry(
      this.toolTreeOps,
      invocationId,
      new Error(
        "Plugin tool-tree invocation cancelled or deadline exceeded; outcome may be unknown; do not retry automatically",
      ),
    );
    if (!retired) return;
    const { pluginId, instance, identity, context } = retired;
    if (this.live.get(pluginId) !== instance) return;
    const cleanup: CleanupToolEntry = {
      instance,
      identity,
      controller: new AbortController(),
      expires: Date.now() + 1000,
      used: false,
      isToolTree: true,
      allowedResources: retired.allowedResources,
    };
    cleanup.timer = setTimeout(() => {
      if (this.cleanupTools.get(invocationId) === cleanup)
        this.cleanupTools.delete(invocationId);
      cleanup.controller.abort();
    }, 1000);
    this.cleanupTools.set(invocationId, cleanup);
    const cleanupContext: PluginContext = { ...context, tool_cleanup: true };
    void this.enqueue(pluginId, async (live) => {
      if (
        live !== instance ||
        this.cleanupTools.get(invocationId) !== cleanup ||
        Date.now() >= cleanup.expires
      )
        return;
      const remaining = Math.max(1, Math.min(1000, cleanup.expires - Date.now()));
      const reply = await this.sendToolTree(
        live,
        { type: "toolTreeCall", method: "cancel", context: cleanupContext },
        remaining,
      );
      if (
        this.live.get(pluginId) !== live ||
        this.cleanupTools.get(invocationId) !== cleanup ||
        Date.now() >= cleanup.expires ||
        cleanupContext.session_id !== this.sessionId ||
        cleanupContext.history_generation !== this.historyGeneration
      )
        return;
      if (reply.type === "toolTreeCancel" && reply.patch) {
        applyToolTreeCancelPatch(
          pluginId,
          live,
          this.slots,
          reply.patch,
          () => this.triggerInstanceRerender(pluginId, live),
          () => this.publish(),
        );
      }
    }).catch(() => {});
  }
  private async startToolTreeOp<T>(
    pluginId: string,
    opKind: ToolTreeOperationKind,
    request: ToolTreeRequest,
    invocation: Omit<
      PluginToolIdentity,
      "artifact" | "generation" | "history_generation"
    >,
    signal: AbortSignal,
    allowedResources?: ReadonlyMap<string, string>,
  ): Promise<T> {
    this.assertActive();
    const p = this.require(pluginId);
    const instance = this.live.get(pluginId);
    if (
      !instance?.ready ||
      p.status !== "ready" ||
      !p.providesToolTree ||
      !this.isEnabled(pluginId) ||
      !p.artifact
    )
      throw new Error(
        `Plugin ${pluginId} does not provide an active tool-tree@0.4.1 export`,
      );
    if (
      invocation.session_id !== this.sessionId ||
      invocation.parent_session_id !== this.sessionId
    )
      throw new Error("Plugin authority is unavailable for this delegated Session");
    if (
      signal.aborted ||
      (invocation.deadline_ms > 0 && invocation.deadline_ms <= Date.now())
    )
      throw new Error("Plugin invocation was cancelled or expired before dispatch");
    if (
      this.toolSeen.has(invocation.invocation_id) ||
      this.toolSeen.size >= 8192 ||
      this.tools.size + this.toolTreeOps.size >= 32
    )
      throw new Error("Plugin invocation is duplicate or pending budget exceeded");

    const identity: PluginToolIdentity = {
      ...invocation,
      artifact: p.artifact,
      generation: instance.generation,
      history_generation: this.historyGeneration,
    };
    const context: PluginContext = {
      ...this.context(instance.generation),
      invocation_id: invocation.invocation_id,
      tool_invocation: identity,
    };
    this.toolSeen.add(invocation.invocation_id);
    const controller = new AbortController();
    const cancelListener = () => this.cancelToolTree(identity.invocation_id);
    return await new Promise<T>((resolve, reject) => {
      const entry: ActiveToolTreeEntry = {
        pluginId,
        instance,
        identity,
        context,
        signal,
        activeOp: opKind,
        phase: "running",
        pendingRequests: new Set(),
        steps: 0,
        controller,
        preparedPath:
          request.tag === "prepare" ? [...request.val] : undefined,
        allowedResources,
        resolveCurrent: (value) => resolve(value as T),
        rejectCurrent: reject,
        cancelListener,
      };
      this.toolTreeOps.set(identity.invocation_id, entry);
      signal.addEventListener("abort", cancelListener, { once: true });
      if (identity.deadline_ms > 0) {
        entry.timer = setTimeout(
          cancelListener,
          Math.max(1, Math.min(2147483647, identity.deadline_ms - Date.now())),
        );
      }
      void this.enqueue(pluginId, async (live) => {
        if (
          this.toolTreeOps.get(identity.invocation_id) !== entry ||
          live !== instance ||
          !this.currentContext(live, entry.context)
        )
          return;
        const callTimeout =
          entry.identity.deadline_ms > 0
            ? Math.min(
                LIMITS.callMs,
                Math.max(1, entry.identity.deadline_ms - Date.now()),
              )
            : LIMITS.callMs;
        const reply = await this.sendToolTree(
          live,
          { type: "toolTreeCall", method: "start", op: request, context },
          callTimeout,
        );
        if (
          this.toolTreeOps.get(identity.invocation_id) !== entry ||
          live !== instance ||
          !this.currentContext(live, entry.context)
        )
          return;
        if (reply.type !== "toolTreeStep")
          throw new Error("unexpected tool-tree start response");
        settleToolTreeStep(
          this.toolTreeOps,
          entry,
          reply.step,
          (patch, rerender) =>
            applyValidatedToolTreeVars(
              pluginId,
              live,
              this.slots,
              patch,
              rerender,
              () => this.triggerInstanceRerender(pluginId, live),
              () => this.publish(),
            ),
        );
      }).catch((error) => {
        if (this.toolTreeOps.get(identity.invocation_id) === entry) {
          retireToolTreeEntry(
            this.toolTreeOps,
            identity.invocation_id,
            error instanceof Error ? error : new Error(String(error)),
          );
        }
      });
    });
  }
  toolTreeBrowse(
    pluginId: string,
    browse: { at: string[]; cursor?: string; limit?: number },
    invocation: Omit<
      PluginToolIdentity,
      "artifact" | "generation" | "history_generation"
    >,
    signal: AbortSignal,
  ): Promise<ToolTreePage> {
    const at = validateToolTreePath(browse.at);
    const limit = browse.limit ?? 20;
    if (!Number.isSafeInteger(limit) || limit < 1 || limit > 32)
      return Promise.reject(new Error("tool-tree browse limit must be 1..32"));
    return this.startToolTreeOp<ToolTreePage>(
      pluginId,
      "browse-directory",
      {
        tag: "browse-directory",
        val: {
          at,
          ...(browse.cursor !== undefined ? { cursor: browse.cursor } : {}),
          limit,
        },
      },
      invocation,
      signal,
    );
  }
  toolTreeDescribe(
    pluginId: string,
    path: string[],
    invocation: Omit<
      PluginToolIdentity,
      "artifact" | "generation" | "history_generation"
    >,
    signal: AbortSignal,
  ): Promise<ToolTreeDescriptor> {
    const at = validateToolTreePath(path);
    return this.startToolTreeOp<ToolTreeDescriptor>(
      pluginId,
      "describe",
      { tag: "describe", val: at },
      invocation,
      signal,
    );
  }
  toolTreePrepare(
    pluginId: string,
    path: string[],
    invocation: Omit<
      PluginToolIdentity,
      "artifact" | "generation" | "history_generation"
    >,
    signal: AbortSignal,
    allowedResources?: ReadonlyMap<string, string>,
  ): Promise<ToolTreeDescriptor> {
    const at = validateToolTreePath(path);
    return this.startToolTreeOp<ToolTreeDescriptor>(
      pluginId,
      "prepare",
      { tag: "prepare", val: at },
      invocation,
      signal,
      allowedResources,
    );
  }
  private toolTreeDispatchHost(): ToolTreeDispatchHost {
    return {
      state: this.toolTreeState,
      assertActive: () => this.assertActive(),
      getServerOrigin: () => this.options.serverOrigin,
      getOwnerId: () => this.options.ownerId,
      getSessionId: () => this.sessionId,
      getHistoryGeneration: () => this.historyGeneration,
      getReadyTreeProviders: () =>
        this.snapshot.filter(
          (p) =>
            p.providesToolTree === true &&
            p.status === "ready" &&
            this.isEnabled(p.manifest.id) &&
            !!this.live.get(p.manifest.id)?.ready &&
            !!p.artifact,
        ),
      getLiveProvider: (pluginId) => {
        const plugin = this.plugins.get(pluginId);
        const instance = this.live.get(pluginId);
        if (
          !plugin ||
          !instance?.ready ||
          plugin.status !== "ready" ||
          !plugin.providesToolTree ||
          !this.isEnabled(pluginId) ||
          !plugin.artifact
        )
          return null;
        return {
          plugin,
          workerGeneration: instance.generation,
          getEnabledResourceRevision: (resourceId) =>
            instance.resources.getEnabledRevision(resourceId),
        };
      },
      browse: (pluginId, req, invocation, signal) =>
        this.toolTreeBrowse(pluginId, req, invocation, signal),
      describe: (pluginId, path, invocation, signal) =>
        this.toolTreeDescribe(pluginId, path, invocation, signal),
      prepare: (pluginId, path, invocation, signal, allowedResources) =>
        this.toolTreePrepare(
          pluginId,
          path,
          invocation,
          signal,
          allowedResources,
        ),
      execute: (pluginId, invocationId, execution) =>
        this.toolTreeExecute(pluginId, invocationId, execution),
      cancel: (invocationId) => this.cancelToolTree(invocationId),
      onSemanticChange: (event) => this.emitToolChange(event),
    };
  }
  executeTreeTool(
    rawArgs: unknown,
    invocation: Omit<
      PluginToolIdentity,
      "artifact" | "generation" | "history_generation"
    >,
    lease: ToolTreeExecutionLease,
    signal: AbortSignal,
  ): Promise<Json> {
    return dispatchTreeTool(
      this.toolTreeDispatchHost(),
      rawArgs,
      invocation,
      lease,
      signal,
    );
  }
  settleToolTreeInvocation(
    settled: ToolTreeSettledNotice,
    lease: { leaseId: string | null; leaseGeneration: number },
  ): void {
    const host = this.toolTreeDispatchHost();
    this.toolTreeState.settleInvocation(settled, lease, (binding) =>
      verifyToolTreeLiveGuards(host, binding),
    );
  }
  syncToolTreeLease(lease: ToolTreeLeaseNotice): void {
    const prev = this.currentTreeLease;
    this.currentTreeLease = { ...lease };
    if (
      prev.role !== lease.role ||
      prev.leaseId !== lease.leaseId ||
      prev.leaseGeneration !== lease.leaseGeneration ||
      prev.sessionId !== lease.sessionId ||
      prev.catalogDigest !== lease.catalogDigest
    ) {
      this.toolTreeState.retireForLeaseChange(lease);
    }
  }
  async toolTreeExecute(
    pluginId: string,
    invocationId: string,
    execution: ToolTreeExecution,
  ): Promise<string> {
    this.assertActive();
    const entry = this.toolTreeOps.get(invocationId);
    if (!entry || entry.pluginId !== pluginId || entry.phase !== "prepared")
      throw new Error("no active prepared tool-tree continuation for this invocation");
    const instance = this.live.get(pluginId);
    if (
      !instance ||
      entry.instance !== instance ||
      !this.currentContext(instance, entry.context)
    ) {
      retireToolTreeEntry(
        this.toolTreeOps,
        invocationId,
        new Error("prepared tool-tree continuation expired or scope changed"),
      );
      throw new Error("prepared tool-tree continuation expired or scope changed");
    }
    const at = validateToolTreePath(execution.at);
    if (
      !entry.preparedPath ||
      at.length !== entry.preparedPath.length ||
      at.some((seg, i) => seg !== entry.preparedPath![i])
    )
      throw new Error("tool-tree execute path does not match prepared continuation");
    if (new TextEncoder().encode(execution.argumentsJson).length > 64 * 1024)
      throw new Error("tool-tree execute arguments exceed 64 KiB");
    // Consume the prepared phase and release prepared metadata before dispatching
    // so concurrent execute calls fail immediately without retaining old descriptors.
    entry.phase = "running";
    entry.activeOp = "execute";
    entry.preparedDescriptor = undefined;
    entry.preparedPath = undefined;
    entry.pendingRequests.clear();
    return await new Promise<string>((resolve, reject) => {
      entry.resolveCurrent = (value) => resolve(value as string);
      entry.rejectCurrent = reject;
      void this.enqueue(pluginId, async (live) => {
        if (
          this.toolTreeOps.get(invocationId) !== entry ||
          live !== instance ||
          !this.currentContext(live, entry.context)
        )
          return;
        const callTimeout =
          entry.identity.deadline_ms > 0
            ? Math.min(
                LIMITS.callMs,
                Math.max(1, entry.identity.deadline_ms - Date.now()),
              )
            : LIMITS.callMs;
        const reply = await this.sendToolTree(
          live,
          {
            type: "toolTreeCall",
            method: "execute",
            op: { at, argumentsJson: execution.argumentsJson },
            context: entry.context,
          },
          callTimeout,
        );
        if (
          this.toolTreeOps.get(invocationId) !== entry ||
          live !== instance ||
          !this.currentContext(live, entry.context)
        )
          return;
        if (reply.type !== "toolTreeStep")
          throw new Error("unexpected tool-tree execute response");
        settleToolTreeStep(
          this.toolTreeOps,
          entry,
          reply.step,
          (patch, rerender) =>
            applyValidatedToolTreeVars(
              pluginId,
              live,
              this.slots,
              patch,
              rerender,
              () => this.triggerInstanceRerender(pluginId, live),
              () => this.publish(),
            ),
        );
      }).catch((error) => {
        if (this.toolTreeOps.get(invocationId) === entry) {
          retireToolTreeEntry(
            this.toolTreeOps,
            invocationId,
            error instanceof Error ? error : new Error(String(error)),
          );
        }
      });
    });
  }
  private completion(
    id: string,
    instance: Live,
    requestId: number,
    ok: boolean,
    value?: Json,
    error?: string,
    origin?: PluginContext,
    current?: () => boolean,
    terminal = true,
  ): void | Promise<void> {
    if (
      this.live.get(id) !== instance ||
      (current && !current()) ||
      (origin && !this.currentContext(instance, origin))
    )
      return;
    // Suppress terminal callbacks for tool-tree cleanup notifications so they
    // never leak into legacy onPhase("event-result", ...) without tool context.
    if (
      origin?.tool_invocation &&
      origin.tool_cleanup &&
      this.cleanupTools.get(origin.tool_invocation.invocation_id)?.isToolTree
    )
      return;
    const treeInvId =
      origin?.tool_invocation && !origin.tool_cleanup
        ? origin.tool_invocation.invocation_id
        : undefined;
    if (treeInvId && this.toolTreeOps.has(treeInvId)) {
      const entry = this.toolTreeOps.get(treeInvId)!;
      if (
        entry.pluginId !== id ||
        entry.instance !== instance ||
        entry.phase !== "running" ||
        !entry.pendingRequests.has(requestId)
      )
        return;
      if (terminal) entry.pendingRequests.delete(requestId);
      const event: ToolTreeHostEvent = {
        requestId,
        terminal,
        response: ok
          ? { tag: "ok", val: JSON.stringify(value ?? null) }
          : { tag: "err", val: error ?? "plugin host effect failed" },
      };
      const history = this.historyGeneration,
        session = this.sessionId;
      return this.enqueue(id, async (live) => {
        if (
          live !== instance ||
          this.toolTreeOps.get(treeInvId) !== entry ||
          entry.phase !== "running" ||
          (current && !current()) ||
          !this.currentContext(instance, entry.context) ||
          history !== this.historyGeneration ||
          session !== this.sessionId
        )
          throw new StalePluginCall("stale tool-tree event dropped");
        const callTimeout =
          entry.identity.deadline_ms > 0
            ? Math.min(
                LIMITS.callMs,
                Math.max(1, entry.identity.deadline_ms - Date.now()),
              )
            : LIMITS.callMs;
        const reply = await this.sendToolTree(
          live,
          {
            type: "toolTreeCall",
            method: "resume",
            event,
            context: entry.context,
          },
          callTimeout,
          current,
        );
        if (
          this.toolTreeOps.get(treeInvId) !== entry ||
          live !== instance ||
          !this.currentContext(live, entry.context) ||
          (current && !current())
        )
          return;
        if (reply.type !== "toolTreeStep")
          throw new Error("unexpected tool-tree resume response");
        settleToolTreeStep(
          this.toolTreeOps,
          entry,
          reply.step,
          (patch, rerender) =>
            applyValidatedToolTreeVars(
              id,
              live,
              this.slots,
              patch,
              rerender,
              () => this.triggerInstanceRerender(id, live),
              () => this.publish(),
            ),
        );
      }).catch((e) => {
        if (e instanceof StalePluginCall) return;
        if (this.toolTreeOps.get(treeInvId) === entry) {
          retireToolTreeEntry(
            this.toolTreeOps,
            treeInvId,
            e instanceof Error ? e : new Error(String(e)),
          );
        }
      });
    }
    const history = this.historyGeneration,
      session = this.sessionId;
    const originRevision = origin?.surface_generation;
    const payload: Json = {
      request_id: requestId,
      ok,
      ...(value !== undefined ? { value } : {}),
      ...(error ? { error } : {}),
    };
    try {
      assertJson(payload);
    } catch (cause) {
      this.fault(id, cause);
      return;
    }
    const completion = this.enqueue(id, async (live) => {
      if (
        live !== instance ||
        (current && !current()) ||
        (origin && !this.currentContext(instance, origin)) ||
        history !== this.historyGeneration ||
        session !== this.sessionId ||
        (origin?.surface &&
          (instance.surfaces.get(origin.surface.surface_id)?.revision !==
            originRevision ||
            !instance.surfaces.get(origin.surface.surface_id)?.visible))
      )
        throw new StalePluginCall("stale plugin completion dropped");
      const r = await this.invoke(
        id,
        live,
        "onPhase",
        [
          "event-result",
          JSON.stringify(payload),
          JSON.stringify(live.vars),
          JSON.stringify(this.context(live.generation, origin?.surface)),
        ],
        LIMITS.callMs,
        origin?.surface,
        origin?.tool_invocation ? origin : undefined,
        current,
      );
      // An async response inherits scope, not the original user gesture.
      if (!current || current())
        this.apply(id, live, r, undefined, origin && { ...origin, user_action: false });
    }).catch((e) => {
      if (!(e instanceof StalePluginCall) && this.live.get(id) === instance)
        this.fault(id, e);
    });
    return completion;
  }
  private effectContext(): PluginEffectContext {
    return {
      isLive: (pluginId, live) => this.live.get(pluginId) === live,
      currentContext: (live, context) => this.currentContext(live, context),
      require: (pluginId) => this.require(pluginId),
      getCleanupTool: (invocationId) => this.cleanupTools.get(invocationId),
      getTool: (invocationId) => this.tools.get(invocationId),
      getToolTree: (invocationId) => this.toolTreeOps.get(invocationId),
      registerToolTreeRequest: (invocationId, requestId) => {
        const entry = this.toolTreeOps.get(invocationId);
        if (entry && entry.phase === "running")
          entry.pendingRequests.add(requestId);
      },
      getHistoryGeneration: () => this.historyGeneration,
      getSessionId: () => this.sessionId,
      markCancelOnSurfaceHide: (controller) => {
        this.cancelOnSurfaceHide.add(controller);
      },
      readStorageKv: (pluginId) => this.store.kv(pluginId),
      writeStorageKv: (pluginId, key, value, signal) =>
        this.store.writeKV(pluginId, key, value, signal),
      getSessions: () => this.sessions,
      getProjects: () => this.projects,
      applyBlockSlots: (pluginId, live, slots, context) => {
        const result: PluginResult = { schema_version: 1, block_slots: slots };
        this.resultContexts.set(result, context);
        this.apply(pluginId, live, result);
      },
      getHandler: () => this.handler,
      completion: (
        pluginId,
        live,
        requestId,
        ok,
        value,
        error,
        origin,
        current,
        terminal,
      ) =>
        this.completion(
          pluginId,
          live,
          requestId,
          ok,
          value,
          error,
          origin,
          current,
          terminal,
        ),
    };
  }
  private effect(
    id: string,
    instance: Live,
    effect: PluginEffect,
    context: PluginContext,
  ): Promise<void> {
    return dispatchPluginEffect(
      this.effectContext(),
      id,
      instance,
      effect,
      context,
    );
  }
  dispose(): void {
    this.disposed = true;
    this.toolTreeState.retireAll();
    for (const id of this.live.keys()) this.stop(id);
    for (const entry of this.toolTreeOps.values()) clearToolTreeTimers(entry);
    this.toolTreeOps.clear();
    for (const p of this.pending.values()) {
      clearTimeout(p.timer);
      p.worker.terminate();
      p.reject(new Error("plugin registry disposed"));
    }
    this.pending.clear();
    this.listeners.clear();
    this.toolChangeListeners.clear();
    this.store.close();
  }
}
