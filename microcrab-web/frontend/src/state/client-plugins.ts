import {
  isDesktopPluginInspectorOpen,
} from "../plugins/desktop-inspector";
import { sha256Hex } from "../client/crypto";
import { CommandError } from "../client/errors";
import { failureText } from "../client/failure";
import { parseStateInspection } from "../client/state-inspection";
import { isPluginSettingsLocation } from "../client/plugin-settings-location";
import { isPluginDrawerViewport } from "../client/viewport";
import {
  isTreePluginToolSchema,
  parseToolRequest,
  PLUGIN_META_TOOL_DEFINITION,
  PLUGIN_TREE_TOOL_DEFINITION,
  supportsShortPluginArtifacts,
} from "../plugins/tool-hub";
import { ToolTreePublicError } from "../plugins/tool-tree-path";
import type { PluginInventoryEntry } from "../plugins/inventory";
import { PluginsStatePublisher } from "./plugins-state-publisher";
import type { ClientToolDefinition } from "../client/client-tools";
import type { ClientInvocation } from "../client/client-tool-controller";
import type {
  HostEffect,
  Json,
  PluginRegistryAPI,
  ToolTreeLeaseNotice,
} from "../plugins/types";
import type { AppState, NativePart } from "../client/types";
import type { VariablesChange } from "../plugins/types";
export interface PluginInput {
  parts: NativePart[];
  variables?: VariablesChange;
}
import type { ApiClient } from "../client/api";

/** One browser owner scope. Runtime generations own cancellation; this bridge also
 * fences HTTP completions before exposing private owner data to a component. */
export class ClientPlugins {
  registry: PluginRegistryAPI | null = null;
  private scope = "";
  private session: string | null | undefined;
  private environment = "";
  private visibilityState?: AppState;
  private summaries = "";
  private shortArtifactReferences = true;
  private executionLease: ToolTreeLeaseNotice = {
    role: null,
    leaseId: null,
    leaseGeneration: 0,
    sessionId: null,
    catalogDigest: null,
  };
  private settledPending = new Map<string, Json>();
  private settledQueued = false;
  private decorationGeneration = 0;
  get historyRevision() {
    return this.decorationGeneration;
  }
  private generation = 0;
  private revision = 0;
  private listeners = new Set<() => void>();
  private unsubscribe?: () => void;
  private unsubscribeToolChanges?: () => void;
  private ready: Promise<void> = Promise.resolve();
  private seen = new Map<string, string>();
  legacyToolUpgradeNotice: string | null = null;
  private readonly statePublisher = new PluginsStatePublisher({
    getApi: () => this.api(),
    getSessionId: () => this.session ?? null,
    getLease: () => this.executionLease,
    getScopeGeneration: () => this.generation,
    buildInventory: (hints) => this.currentInventoryEntries(hints),
    onStatePublished: (values, sessionId) =>
      this.onStateRead?.(values, sessionId),
  });
  initializing = false;
  syncedSession: string | null | undefined;
  private syncRevision = 0;
  isReadyFor(sessionId: string | null) {
    return (
      !this.initializing &&
      (this.session === undefined || this.syncedSession === sessionId)
    );
  }
  retrySynchronization(state: AppState) {
    if (this.initializing || this.isReadyFor(state.sessionId)) return;
    this.dispose();
    this.sync(state);
  }
  bypass = false;
  error: string | null = null;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  getSnapshot = () => this.revision;
  private publish = () => {
    this.revision++;
    for (const listener of this.listeners) listener();
  };
  constructor(
    private api: () => ApiClient,
    private onStateRead?: (value: unknown, sessionId: string) => void,
    private onRequestError?: (message: string) => void,
  ) {}
  sync(state: AppState) {
    const owner =
      state.authSession?.authenticated && !state.authRequired
        ? state.authSession.principal?.owner
        : null;
    const scope = owner ? JSON.stringify([state.apiBase, owner]) : "";
    if (scope !== this.scope) {
      this.dispose();
      this.scope = scope;
      if (owner) {
        const generation = this.generation;
        const origin = new URL(state.apiBase, location.origin).origin;
        this.initializing = true;
        this.ready = import("../plugins/registry")
          .then(async ({ PluginRegistry }) => {
            if (generation !== this.generation) return;
            const registry = new PluginRegistry({
              serverOrigin: origin,
              ownerId: owner,
              effectHandler: (effect) => this.effect(effect, generation),
            });
            this.registry = registry;
            this.unsubscribe = registry.subscribe(() => {
              this.statePublisher.onInventoryOrLeaseChanged();
              this.publish();
            });
            this.unsubscribeToolChanges = registry.subscribeToolChanges(
              (event) => {
                this.statePublisher.recordSemanticChange(
                  event.pluginId,
                  event.resourceId,
                );
              },
            );
            await registry.initialize();
            if (generation === this.generation) {
              registry.syncToolTreeLease(this.executionLease);
              this.statePublisher.onInventoryOrLeaseChanged();
              this.publish();
              if (this.visibilityState) this.sync(this.visibilityState);
            }
          })
          .then(
            () => {},
            (error) => {
              if (generation === this.generation) {
                this.initializing = false;
                this.error = String(error);
                this.publish();
              }
              throw error;
            },
          );
        void this.ready.catch(() => {});
      }
      this.publish();
    }
    // Only exact known bound schemas prove short support, including prior short16.
    // Unknown/legacy64 schemas retain full references; drafts use short.
    this.shortArtifactReferences =
      !state.sessionId ||
      !!state.clientTools?.definitions.some(
        (definition: ClientToolDefinition) =>
          definition.name === "plugin" &&
          supportsShortPluginArtifacts(definition.parameters),
      );
    this.visibilityState = state;
    const summaries = JSON.stringify([
      state.sessions.map((session) => ({
        id: session.id,
        title: session.title,
        project_id: session.projectID ?? null,
      })),
      state.projects.map((project) => ({ id: project.id, name: project.name })),
    ]);
    if (
      this.registry &&
      (state.sessionId !== this.session || summaries !== this.summaries)
    ) {
      if (state.sessionId !== this.session) {
        this.decorationGeneration++;
        this.settledPending.clear();
        this.seen.clear();
        this.statePublisher.reset();
        this.bypass = false;
        this.error = null;
      }
      const sessionChanged = state.sessionId !== this.session;
      if (sessionChanged || this.syncedSession === undefined) {
        this.initializing = true;
        this.syncedSession = undefined;
      }
      const ticket = ++this.syncRevision;
      this.session = state.sessionId;
      this.summaries = summaries;
      const registry = this.registry;
      this.ready = this.ready.then(() =>
        registry === this.registry && ticket === this.syncRevision
          ? registry.setSession(state.sessionId, {
              sessions: state.sessions.map((session) => ({
                id: session.id,
                title: session.title,
                project_id: session.projectID ?? null,
              })),
              projects: state.projects.map((project) => ({
                id: project.id,
                name: project.name,
              })),
            })
          : undefined,
      );
      void this.ready.then(
        () => {
          if (registry === this.registry && ticket === this.syncRevision) {
            this.syncedSession = state.sessionId;
            this.initializing = false;
            if (this.visibilityState) this.syncVisibility(this.visibilityState);
            this.publish();
          }
        },
        (error) => {
          if (registry === this.registry && ticket === this.syncRevision) {
            this.syncedSession = undefined;
            this.initializing = false;
            this.error = String(error);
            this.publish();
          }
        },
      );
    }
    this.syncVisibility(state);
  }
  refreshVisibility() {
    if (this.visibilityState) this.syncVisibility(this.visibilityState);
  }

  private syncVisibility(state: AppState) {
    const selectedTab = state.sessionPluginTab;
    const tabVisible =
      state.page === "conversation" &&
      !!selectedTab &&
      selectedTab.sessionId === state.sessionId &&
      !(
        state.popup.type === "subagentDetail" &&
        state.popup.parentId === state.sessionId
      ) &&
      !!this.registry
        ?.getSnapshot()
        .some(
          (entry) =>
            entry.manifest.id === selectedTab.pluginId &&
            entry.manifest.targets.includes("session-tab") &&
            this.registry?.isEnabled(entry.manifest.id, state.sessionId),
        );
    const rightRailActive =
      state.page === "conversation" &&
      Boolean(state.sessionId) &&
      !!this.registry
        ?.getSnapshot()
        .some(
          (entry) =>
            entry.manifest.targets.includes("sidebar") &&
            this.registry?.isEnabled(entry.manifest.id, state.sessionId) &&
            entry.status !== "disabled",
        );
    const targetVisible =
      tabVisible ||
      state.pluginWorkspace?.type === "view" ||
      state.page === "plugin" ||
      (isPluginSettingsLocation(state) && this.isReadyFor(state.sessionId)) ||
      (state.page === "conversation" && isDesktopPluginInspectorOpen()) ||
      (rightRailActive &&
        (isPluginDrawerViewport()
          ? state.rightOverlayOpen
          : !state.rightRailCollapsed));
    const environment = JSON.stringify([
      state.resolvedLocale,
      state.resolvedTheme,
      targetVisible,
    ]);
    if (this.registry && this.environment !== environment) {
      this.environment = environment;
      this.registry.setEnvironment({
        locale: state.resolvedLocale,
        theme: state.resolvedTheme,
        target_visible: targetVisible,
      });
      this.registry.observe("visibility-change", {
        visible: targetVisible,
      });
    }
  }
  private async effect(effect: HostEffect, generation: number): Promise<Json> {
    if (generation !== this.generation || effect.signal.aborted)
      throw Error("Plugin owner scope expired");
    // Authority comes exclusively from the broker's captured context, never payload.
    const sessionId = effect.context.session_id;
    const history = this.decorationGeneration;
    if (
      !sessionId ||
      sessionId !== this.session ||
      effect.sessionId !== sessionId
    )
      throw Error("Plugin request requires the current Session");
    const current = () =>
      generation === this.generation &&
      !effect.signal.aborted &&
      sessionId === this.session &&
      history === this.decorationGeneration;
    const notify = (
      error: unknown,
      operationId?: string,
      outcome: "rejected" | "unknown" = "rejected",
    ) => {
      if (!current() || effect.context.tool_invocation) return;
      if (operationId) {
        const key = `${outcome}:${operationId}`;
        if (this.reportedRequests.has(key)) return;
        this.reportedRequests.add(key);
        if (this.reportedRequests.size > 512)
          this.reportedRequests.delete(
            this.reportedRequests.values().next().value!,
          );
      }
      this.onRequestError?.(failureText(error));
    };
    const request = async (
      method: string,
      payload: Record<string, unknown> = {},
    ) => {
      try {
        const result = await this.api().request(
          method,
          payload,
          sessionId,
          undefined,
          undefined,
          effect.signal,
        );
        // Queue admission is not completion. Observation reports the exact outcome
        // while leaving its receipt and explicit-save contract intact.
        if (
          result &&
          typeof result === "object" &&
          "status" in result &&
          (result.status === "rejected" || result.status === "unknown") &&
          "operation_id" in result &&
          typeof result.operation_id === "string" &&
          "reason" in result
        )
          notify(result.reason, result.operation_id, result.status);
        return result;
      } catch (error) {
        notify(
          error,
          typeof payload.operation_id === "string"
            ? payload.operation_id
            : undefined,
          error instanceof CommandError &&
            (error.outcomeUnknown ||
              (effect.kind === "state-change" &&
                error.details?.operation_id !== payload.operation_id))
            ? "unknown"
            : "rejected",
        );
        throw error;
      }
    };
    let result: unknown;
    if (effect.kind === "state-values" || effect.kind === "state.get") {
      result = await request("state.get");
    } else if (
      effect.kind === "state-metadata" ||
      effect.kind === "state.metadata"
    ) {
      result = await request("state.metadata");
    } else if (effect.kind === "state-inspection") {
      result = await request("state.inspection");
    } else if (
      effect.kind === "state-change" ||
      effect.kind === "state-operation"
    ) {
      const payload = effect.payload;
      if (!payload || typeof payload !== "object" || Array.isArray(payload))
        throw Error("State operation requires an object payload");
      const fields =
        effect.kind === "state-change"
          ? ["operation_id", "expected", "change"]
          : ["operation_id"];
      if (
        Object.keys(payload).some((key) => !fields.includes(key)) ||
        fields.some((key) => !(key in payload)) ||
        typeof payload.operation_id !== "string" ||
        !payload.operation_id
      )
        throw Error("State operation requires exact checked fields");
      // Errors retain their typed unknown/rejected distinction. Never replay writes.
      try {
        result = await request(
          effect.kind === "state-change"
            ? "session.variables.patch"
            : "session.variables.operation",
          payload,
        );
      } catch (error) {
        if (effect.kind !== "state-change" || !(error instanceof CommandError))
          throw error;
        const certified =
          !error.outcomeUnknown &&
          error.details?.operation_id === payload.operation_id;
        result = {
          operation_id: payload.operation_id,
          status: certified ? "rejected" : "unknown",
          reason: { code: error.code, message: error.message },
        };
      }
    } else throw Error(`Unsupported client plugin Host effect: ${effect.kind}`);
    if (
      generation !== this.generation ||
      effect.signal.aborted ||
      sessionId !== this.session ||
      history !== this.decorationGeneration
    )
      throw Error("Plugin request scope expired");
    if (effect.kind === "state-values" || effect.kind === "state.get")
      this.onStateRead?.(result, sessionId);
    if (effect.kind === "state-inspection") {
      // Keep the existing plugin ABI JSON-only. Validate before publishing any
      // ordinary values so a malformed overlapping Bytes row cannot leak there.
      const { ordinary } = parseStateInspection(result);
      if ("runtime_instance_id" in ordinary.witness)
        this.onStateRead?.(ordinary.values, sessionId);
      return ordinary as Json;
    }
    return result as Json;
  }
  private async awaitReady(generation: number): Promise<void> {
    while (generation === this.generation) {
      const pending = this.ready;
      await pending;
      if (this.ready === pending) return;
    }
  }
  settle(
    block: import("../features/shared").FeatureBlock,
    historyRevision: string,
  ) {
    const expectedSession =
      this.registry !== null ? this.session : this.visibilityState?.sessionId;
    if (
      (!this.registry && !this.initializing) ||
      block.sessionId !== expectedSession ||
      block.temporary ||
      block.displayBindingPending ||
      block.stream !== "complete"
    )
      return;
    const key = JSON.stringify([historyRevision, block.id]);
    const signature = JSON.stringify([
      block.messageId,
      block.partId,
      block.kind,
      block.role,
      block.payload.text,
    ]);
    if (this.seen.get(key) === signature) return;
    this.seen.set(key, signature);
    if (this.seen.size > 4096) this.seen.delete(this.seen.keys().next().value!);
    this.settledPending.set(key, {
      block_id: block.id,
      message_id: block.messageId,
      part_id: block.partId ?? null,
      history_revision: historyRevision,
      kind: block.kind,
      role: block.role,
      text: block.payload.text.slice(0, 64 * 1024),
      text_truncated: block.payload.text.length > 64 * 1024,
    });
    if (this.settledPending.size > 512)
      this.settledPending.delete(this.settledPending.keys().next().value!);
    if (this.settledQueued) return;
    this.settledQueued = true;
    queueMicrotask(() => {
      this.settledQueued = false;
      const generation = this.generation;
      const decoration = this.decorationGeneration;
      if (!this.registry && !this.initializing) return;
      const pending = [...this.settledPending.entries()].map(
        ([key, payload]) => ({ key, payload, signature: this.seen.get(key) }),
      );
      this.settledPending.clear();
      void this.awaitReady(generation)
        .then(async () => {
          const registry = this.registry;
          if (
            !registry ||
            generation !== this.generation ||
            decoration !== this.decorationGeneration
          )
            return;
          const prepared: {
            key: string;
            signature: string | undefined;
            payload: Json;
          }[] = [];
          for (const entry of pending) {
            const payload = entry.payload;
            if (
              !payload ||
              typeof payload !== "object" ||
              Array.isArray(payload) ||
              typeof payload.text !== "string"
            )
              continue;
            const sourceDigest = await sha256Hex(payload.text);
            prepared.push({
              ...entry,
              payload: {
                ...payload,
                source_digest: sourceDigest,
              },
            });
          }
          if (
            registry !== this.registry ||
            generation !== this.generation ||
            decoration !== this.decorationGeneration
          )
            return;
          let blocks: Json[] = [],
            bytes = 0;
          for (const entry of prepared) {
            if (this.seen.get(entry.key) !== entry.signature) continue;
            const payload = entry.payload;
            const size = new TextEncoder().encode(
              JSON.stringify(payload),
            ).byteLength;
            if (bytes + size > 768 * 1024 && blocks.length) {
              registry.observe("settled-blocks", { blocks });
              blocks = [];
              bytes = 0;
            }
            blocks.push(payload);
            bytes += size;
          }
          if (blocks.length) registry.observe("settled-blocks", { blocks });
        })
        .catch(() => {});
    });
  }
  resetHistory() {
    this.decorationGeneration++;
    this.settledPending.clear();
    this.seen.clear();
    this.registry?.observe("history-reset", {
      session_id: this.session ?? null,
    });
  }
  allowBypassOnce() {
    this.bypass = true;
    this.publish();
  }
  onToolLeaseChanged(lease: ToolTreeLeaseNotice) {
    this.executionLease = { ...lease };
    this.registry?.syncToolTreeLease(lease);
    this.statePublisher.onInventoryOrLeaseChanged();
  }
  onObservedState(values: unknown, sessionId: string) {
    if (!values || typeof values !== "object" || Array.isArray(values)) return;
    if (!Object.hasOwn(values, "plugins")) return;
    this.statePublisher.onObservedStatePlugins(
      (values as Record<string, unknown>).plugins,
      sessionId,
    );
  }
  /** Selects the `plugin` catalog definition strictly at `session.create`. */
  selectPluginToolDefinition(): {
    definition: ClientToolDefinition;
    mode: "tree" | "legacy";
    legacyOnlyProviderIds: string[];
  } {
    const legacyOnlyProviderIds = (this.registry?.getSnapshot() ?? [])
      .filter(
        (p) =>
          p.enabledByDefault &&
          Boolean(p.providesLegacyTools ?? p.providesTools) &&
          !p.providesToolTree,
      )
      .map((p) => p.manifest.id)
      .sort();
    if (legacyOnlyProviderIds.length > 0) {
      this.legacyToolUpgradeNotice = `Legacy plugin catalog retained because enabled tool provider(s) lack tool-tree@0.4.1 support: ${legacyOnlyProviderIds.join(", ")}. Upgrade them to enable the path-tree catalog.`;
      return {
        definition: PLUGIN_META_TOOL_DEFINITION,
        mode: "legacy",
        legacyOnlyProviderIds,
      };
    }
    this.legacyToolUpgradeNotice = null;
    return {
      definition: PLUGIN_TREE_TOOL_DEFINITION,
      mode: "tree",
      legacyOnlyProviderIds: [],
    };
  }
  private activeInventoryMode(): "tree" | "legacy" {
    const state = this.visibilityState;
    if (state?.sessionId && state.clientTools?.definitions) {
      const pluginDef = state.clientTools.definitions.find(
        (definition) => definition.name === "plugin",
      );
      return isTreePluginToolSchema(pluginDef?.parameters) ? "tree" : "legacy";
    }
    return this.selectPluginToolDefinition().mode;
  }
  private currentInventoryEntries(
    hints: ReadonlyMap<string, { count: number; scopePath?: string }>,
  ): PluginInventoryEntry[] {
    if (!this.registry) return [];
    return this.registry.buildToolInventory({
      mode: this.activeInventoryMode(),
      shortArtifacts: this.shortArtifactReferences,
      hints,
    }) as unknown as PluginInventoryEntry[];
  }
  onToolInvocationSettled(
    call: Readonly<ClientInvocation>,
    lease: { leaseId: string | null; leaseGeneration: number },
  ) {
    if (call.tool !== "plugin") return;
    this.registry?.settleToolTreeInvocation(call, lease);
  }
  async execute(
    name: string,
    args: unknown,
    signal: AbortSignal,
    invocation: Readonly<ClientInvocation>,
    meta?: {
      leaseId: string;
      leaseGeneration: number;
      definitions: readonly ClientToolDefinition[];
    },
  ): Promise<Json> {
    if (name !== "plugin") throw Error(`Unknown client tool: ${name}`);
    const definitions =
      meta?.definitions ?? this.visibilityState?.clientTools?.definitions ?? [];
    const pluginDef = definitions.find(
      (definition) => definition.name === "plugin",
    );
    const useTree = isTreePluginToolSchema(pluginDef?.parameters);
    const generation = this.generation;
    await this.awaitReady(generation);
    const registry = this.registry;
    if (!registry || generation !== this.generation || signal.aborted) {
      if (useTree) {
        throw new ToolTreePublicError({
          code: signal.aborted ? "cancelled" : "scope_expired",
          outcome: "not_dispatched",
          cause: signal.aborted
            ? "Tool invocation was cancelled before dispatch"
            : "Plugin owner scope expired",
        });
      }
      throw Error("Plugin owner scope expired");
    }
    const identity = {
      invocation_id: invocation.invocation_id,
      session_id: invocation.session_id,
      parent_session_id: invocation.parent_session_id,
      call_id: invocation.call_id,
      catalog_digest: invocation.catalog_digest,
      epoch: invocation.epoch,
      turn_id: invocation.turn_id,
      round_id: invocation.round_id,
      history_anchor: invocation.history_anchor,
      deadline_ms: invocation.deadline_ms,
    };
    if (useTree) {
      const leaseId = meta?.leaseId ?? this.executionLease.leaseId;
      const leaseGeneration =
        meta?.leaseGeneration ?? this.executionLease.leaseGeneration;
      if (!leaseId) {
        throw new ToolTreePublicError({
          code: "lease_required",
          outcome: "not_dispatched",
          cause: "An active executor lease is required for tool-tree dispatch",
        });
      }
      try {
        return await registry.executeTreeTool(
          args,
          identity,
          { leaseId, leaseGeneration },
          signal,
        );
      } catch (error) {
        if (error instanceof ToolTreePublicError) throw error;
        throw new ToolTreePublicError({
          code: "dispatch_failed",
          outcome: "not_dispatched",
          cause: error instanceof Error ? error.message : String(error),
        });
      }
    }
    return registry.executeTool(parseToolRequest(args), identity, signal);
  }
  private inventory(variables?: VariablesChange): VariablesChange {
    const inventory = this.currentInventoryEntries(
      this.statePublisher.getHints(),
    );
    return mergeVariables(variables, {
      scoped_set: [
        {
          name: "plugins",
          value: inventory as unknown as Json[],
          visibility: "visible",
          persistence: "persisted",
          editors: ["client"],
        },
      ],
    })!;
  }
  private freezeInput(input: PluginInput, operationId: string): PluginInput {
    if (this.prepared.size >= 128 && !this.prepared.has(operationId))
      throw Error("Too many unresolved plugin input operations");
    const frozen = structuredClone(input);
    this.prepared.set(operationId, frozen);
    return structuredClone(frozen);
  }
  async preprocess(
    input: PluginInput,
    operationId: string,
    sessionId: string,
    current: () => boolean,
  ): Promise<PluginInput | null> {
    const cached = this.prepared.get(operationId);
    if (cached) return current() ? structuredClone(cached) : null;
    const registry = this.registry;
    const generation = this.generation;
    if (!current()) return null;
    if (this.bypass) {
      this.bypass = false;
      this.error = null;
      const frozen = this.freezeInput(
        { ...input, variables: this.inventory(input.variables) },
        operationId,
      );
      this.publish();
      return frozen;
    }
    if (!registry && !this.initializing)
      return this.freezeInput(
        { ...input, variables: this.inventory(input.variables) },
        operationId,
      );
    try {
      await this.awaitReady(generation);
      if (!current() || generation !== this.generation) return null;
      const activeRegistry = this.registry;
      if (!activeRegistry)
        return this.freezeInput(
          { ...input, variables: this.inventory(input.variables) },
          operationId,
        );
      if (this.prepared.size >= 128)
        throw Error("Too many unresolved plugin input operations");
      const text = input.parts
        .filter((part) => part.type === "text")
        .map((part) => part.text)
        .join("\n");
      const result = await activeRegistry.beforeSubmit(text, { sessionId });
      if (!current() || generation !== this.generation) return null;
      let replaced = false;
      const parts = input.parts.flatMap((part) => {
        if (part.type !== "text") return [part];
        if (replaced) return [];
        replaced = true;
        return [{ ...part, text: result.input }];
      });
      if (!replaced && result.input)
        parts.unshift({ type: "text", text: result.input });
      const frozen = this.freezeInput(
        {
          ...input,
          parts,
          variables: this.inventory(
            mergeVariables(input.variables, result.variables),
          ),
        },
        operationId,
      );
      this.error = null;
      this.publish();
      return frozen;
    } catch (error) {
      if (current() && generation === this.generation) {
        this.error = error instanceof Error ? error.message : String(error);
        this.publish();
      }
      throw error;
    }
  }
  // Retain exact transformed bytes under the admission identity; unknown receipts
  // are observation only and never call preprocessing again.
  private reportedRequests = new Set<string>();
  private prepared = new Map<string, PluginInput>();
  forget(operationId: string) {
    this.prepared.delete(operationId);
  }
  dispose() {
    this.generation++;
    this.unsubscribe?.();
    this.unsubscribe = undefined;
    this.unsubscribeToolChanges?.();
    this.unsubscribeToolChanges = undefined;
    this.statePublisher.reset();
    this.executionLease = {
      role: null,
      leaseId: null,
      leaseGeneration: 0,
      sessionId: null,
      catalogDigest: null,
    };
    this.legacyToolUpgradeNotice = null;
    this.registry?.dispose();
    this.registry = null;
    this.scope = "";
    this.session = undefined;
    this.syncedSession = undefined;
    this.syncRevision++;
    this.environment = "";
    this.visibilityState = undefined;
    this.summaries = "";
    this.shortArtifactReferences = true;
    this.decorationGeneration++;
    this.settledPending.clear();
    this.ready = Promise.resolve();
    this.seen.clear();
    this.prepared.clear();
    this.reportedRequests.clear();
    this.initializing = false;
    this.bypass = false;
    this.error = null;
    this.publish();
  }
}
function mergeVariables(
  left: PluginInput["variables"],
  right: PluginInput["variables"],
): PluginInput["variables"] {
  if (!left && !right) return undefined;
  const writes = new Map<
    string,
    {
      kind: "set" | "scoped" | "remove";
      value?: Json;
      scoped?: NonNullable<VariablesChange["scoped_set"]>[number];
    }
  >();
  for (const changes of [left, right]) {
    for (const [name, value] of Object.entries(changes?.set ?? {}))
      writes.set(name, { kind: "set", value });
    for (const scoped of changes?.scoped_set ?? [])
      writes.set(scoped.name, { kind: "scoped", scoped });
    for (const name of changes?.remove ?? [])
      writes.set(name, { kind: "remove" });
  }
  const result: VariablesChange = { set: {}, scoped_set: [], remove: [] };
  for (const [name, write] of writes) {
    if (write.kind === "set") result.set![name] = write.value!;
    else if (write.kind === "scoped") result.scoped_set!.push(write.scoped!);
    else result.remove!.push(name);
  }
  return result;
}
