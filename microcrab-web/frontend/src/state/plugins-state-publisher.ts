import type { ApiClient } from "../client/api";
import { CommandError } from "../client/errors";
import { parseStateInspection } from "../client/state-inspection";
import {
  extractChangeCounter,
  extractChangeScopePath,
  safeChangeScopePath,
  samePluginsInventory,
  type PluginChangeHint,
  type PluginInventoryEntry,
} from "../plugins/inventory";
import type { ToolTreeLeaseNotice } from "../plugins/types";

export interface PluginsStatePublisherDeps {
  getApi: () => ApiClient;
  getSessionId: () => string | null;
  getLease: () => ToolTreeLeaseNotice;
  getScopeGeneration: () => number;
  buildInventory: (
    hints: ReadonlyMap<string, PluginChangeHint>,
  ) => PluginInventoryEntry[];
  onStatePublished?: (values: Record<string, unknown>, sessionId: string) => void;
}

interface PendingOperation {
  operationId: string;
  sessionId: string;
  leaseGeneration: number;
  scopeGeneration: number;
  stagedHints: Map<string, PluginChangeHint>;
  consumedVersions: Map<string, number>;
  desired: PluginInventoryEntry[];
  ordinaryValues: Record<string, unknown>;
}

const MAX_CONFLICT_RETRIES = 3;
const MAX_RECONCILES_PER_LEASE = 6;

function isExpectedPluginsMetadata(metadata: Record<string, unknown>): boolean {
  const row = metadata.plugins;
  if (!row || typeof row !== "object" || Array.isArray(row)) return false;
  const rec = row as Record<string, unknown>;
  if (rec.visibility !== "visible" || rec.persistence !== "persisted") {
    return false;
  }
  if (rec.editors !== undefined) {
    if (
      !Array.isArray(rec.editors) ||
      rec.editors.length !== 1 ||
      rec.editors[0] !== "client"
    ) {
      return false;
    }
  }
  return true;
}

/**
 * Publishes scoped `plugins` State replacements exclusively from the active
 * Web executor using existing `state.inspection` witness, `session.variables.patch`,
 * and `session.variables.operation` reconciliation (no blind replays or loops).
 */
export class PluginsStatePublisher {
  private hints = new Map<string, PluginChangeHint>();
  private pendingChanges = new Map<
    string,
    { resourceIds: Set<string | undefined>; version: number }
  >();
  private changeSeq = 0;
  private pendingOperation: PendingOperation | null = null;
  private lastPublishedDigest: string | null = null;
  private scheduled = false;
  private running = false;
  private dirty = false;
  private activePromise: Promise<void> | null = null;
  private lastLeaseGeneration = -1;
  private reconcilesThisLease = 0;

  constructor(private readonly deps: PluginsStatePublisherDeps) {}

  reset(): void {
    this.hints.clear();
    this.pendingChanges.clear();
    this.pendingOperation = null;
    this.lastPublishedDigest = null;
    this.scheduled = false;
    this.dirty = false;
    this.lastLeaseGeneration = -1;
    this.reconcilesThisLease = 0;
  }

  getHints(): ReadonlyMap<string, PluginChangeHint> {
    return this.hints;
  }

  recordSemanticChange(pluginId: string, resourceId?: string): void {
    let entry = this.pendingChanges.get(pluginId);
    if (!entry) {
      entry = { resourceIds: new Set(), version: 0 };
      this.pendingChanges.set(pluginId, entry);
    }
    entry.resourceIds.add(resourceId);
    entry.version = ++this.changeSeq;
    this.schedule();
  }

  onInventoryOrLeaseChanged(): void {
    const lease = this.deps.getLease();
    if (lease.leaseGeneration !== this.lastLeaseGeneration) {
      this.lastLeaseGeneration = lease.leaseGeneration;
      this.reconcilesThisLease = 0;
      this.lastPublishedDigest = null;
    }
    this.schedule();
  }

  onObservedStatePlugins(pluginsValue: unknown, sessionId: string): void {
    const activeSession = this.deps.getSessionId();
    if (!activeSession || activeSession !== sessionId) return;
    if (Array.isArray(pluginsValue)) {
      this.recoverCountersFromObserved(pluginsValue);
      const desired = this.deps.buildInventory(this.hints);
      const observedDigest = JSON.stringify(pluginsValue);
      if (
        this.lastPublishedDigest !== null &&
        observedDigest === this.lastPublishedDigest &&
        samePluginsInventory(pluginsValue, desired) &&
        this.pendingChanges.size === 0
      ) {
        return;
      }
      if (samePluginsInventory(pluginsValue, desired) && this.pendingChanges.size === 0) {
        this.lastPublishedDigest = observedDigest;
        return;
      }
      const lease = this.deps.getLease();
      if (
        lease.role === "executor" &&
        lease.leaseId &&
        lease.sessionId === sessionId &&
        this.reconcilesThisLease < MAX_RECONCILES_PER_LEASE
      ) {
        this.reconcilesThisLease++;
        this.schedule();
      }
    }
  }

  private recoverCountersFromObserved(entries: unknown[]): void {
    const current = this.deps.buildInventory(this.hints);
    const byId = new Map(current.map((e) => [e.id, e]));
    for (const raw of entries) {
      if (!raw || typeof raw !== "object" || Array.isArray(raw)) continue;
      const rec = raw as Record<string, unknown>;
      if (typeof rec.id !== "string") continue;
      const desired = byId.get(rec.id);
      if (!desired) continue;
      if (
        rec.artifact !== desired.artifact ||
        rec.version !== desired.version ||
        rec.name !== desired.name
      ) {
        continue;
      }
      const prevCount = extractChangeCounter(rec.description);
      const existing = this.hints.get(rec.id);
      if (prevCount > 0 && (!existing || prevCount > existing.count)) {
        this.hints.set(rec.id, {
          count: prevCount,
          scopePath: extractChangeScopePath(rec.description),
        });
      }
    }
  }

  private isActiveExecutorFor(
    sessionId: string,
    leaseGeneration: number,
    scopeGeneration: number,
  ): boolean {
    const lease = this.deps.getLease();
    return (
      this.deps.getScopeGeneration() === scopeGeneration &&
      this.deps.getSessionId() === sessionId &&
      lease.role === "executor" &&
      Boolean(lease.leaseId) &&
      lease.sessionId === sessionId &&
      lease.leaseGeneration === leaseGeneration
    );
  }

  private schedule(): void {
    if (this.scheduled) return;
    const lease = this.deps.getLease();
    const sessionId = this.deps.getSessionId();
    if (
      !sessionId ||
      lease.role !== "executor" ||
      !lease.leaseId ||
      lease.sessionId !== sessionId
    ) {
      return;
    }
    this.scheduled = true;
    queueMicrotask(() => {
      this.scheduled = false;
      void this.flush().catch(() => {});
    });
  }

  flush(): Promise<void> {
    if (this.running) {
      this.dirty = true;
      return this.activePromise ?? Promise.resolve();
    }
    this.running = true;
    const work = this.runLoop().finally(() => {
      this.running = false;
      this.activePromise = null;
      if (this.dirty) {
        this.dirty = false;
        this.schedule();
      }
    });
    this.activePromise = work;
    return work;
  }

  private async runLoop(): Promise<void> {
    const sessionId = this.deps.getSessionId();
    const lease = this.deps.getLease();
    const scopeGeneration = this.deps.getScopeGeneration();
    if (
      !sessionId ||
      lease.role !== "executor" ||
      !lease.leaseId ||
      lease.sessionId !== sessionId
    ) {
      return;
    }
    const leaseGeneration = lease.leaseGeneration;

    // 1. Reconcile any uncertain prior operation before issuing a new patch.
    if (this.pendingOperation) {
      const pending = this.pendingOperation;
      if (
        pending.sessionId !== sessionId ||
        pending.leaseGeneration !== leaseGeneration ||
        pending.scopeGeneration !== scopeGeneration
      ) {
        this.pendingOperation = null;
      } else {
        try {
          const receipt = (await this.deps.getApi().request(
            "session.variables.operation",
            { operation_id: pending.operationId },
            sessionId,
          )) as { status?: string } | null;
          if (!this.isActiveExecutorFor(sessionId, leaseGeneration, scopeGeneration)) {
            return;
          }
          if (receipt?.status === "queued") {
            return;
          }
          if (receipt?.status === "applied") {
            this.hints = pending.stagedHints;
            this.clearConsumedChanges(pending.consumedVersions);
            this.lastPublishedDigest = JSON.stringify(pending.desired);
            this.deps.onStatePublished?.(
              { ...pending.ordinaryValues, plugins: pending.desired },
              sessionId,
            );
          }
          if (this.pendingOperation?.operationId === pending.operationId) {
            this.pendingOperation = null;
          }
        } catch {
          // Keep pendingOperation so we never blindly replay an uncertain write.
          return;
        }
      }
    }

    for (let attempt = 0; attempt < MAX_CONFLICT_RETRIES; attempt++) {
      if (!this.isActiveExecutorFor(sessionId, leaseGeneration, scopeGeneration)) {
        return;
      }

      // 2. Inspect fresh State and witness.
      let ordinary: ReturnType<typeof parseStateInspection>["ordinary"];
      try {
        const raw = await this.deps
          .getApi()
          .request("state.inspection", {}, sessionId);
        ({ ordinary } = parseStateInspection(raw));
      } catch {
        return;
      }
      if (!this.isActiveExecutorFor(sessionId, leaseGeneration, scopeGeneration)) {
        return;
      }

      const existingPlugins = Array.isArray(ordinary.values.plugins)
        ? ordinary.values.plugins
        : undefined;
      if (existingPlugins) {
        this.recoverCountersFromObserved(existingPlugins);
      }

      // 3. Apply coalesced pending semantic changes into per-provider hints.
      const stagedHints = new Map<string, PluginChangeHint>(this.hints);
      const consumedVersions = new Map<string, number>();
      const currentInventory = this.deps.buildInventory(stagedHints);
      const existingById = new Map<string, Record<string, unknown>>();
      if (existingPlugins) {
        for (const raw of existingPlugins) {
          if (raw && typeof raw === "object" && !Array.isArray(raw)) {
            const rec = raw as Record<string, unknown>;
            if (typeof rec.id === "string") existingById.set(rec.id, rec);
          }
        }
      }
      for (const [pluginId, change] of this.pendingChanges) {
        consumedVersions.set(pluginId, change.version);
        const resourceIds = change.resourceIds;
        const desiredEntry = currentInventory.find((e) => e.id === pluginId);
        const existingEntry = existingById.get(pluginId);
        const sameVisibleIdentity =
          Boolean(desiredEntry) &&
          Boolean(existingEntry) &&
          existingEntry!.artifact === desiredEntry!.artifact &&
          existingEntry!.version === desiredEntry!.version &&
          existingEntry!.name === desiredEntry!.name;
        if (sameVisibleIdentity) {
          const prevCount = extractChangeCounter(existingEntry!.description);
          const nextCount =
            Math.max(stagedHints.get(pluginId)?.count ?? 0, prevCount) + 1;
          const definedIds = [...resourceIds].filter(
            (id): id is string => typeof id === "string" && id.length > 0,
          );
          const hasAll = resourceIds.has(undefined);
          const scopePath =
            !hasAll && definedIds.length === 1
              ? safeChangeScopePath(pluginId, definedIds[0])
              : safeChangeScopePath(pluginId);
          stagedHints.set(pluginId, { count: nextCount, scopePath });
        }
      }

      const desired = this.deps.buildInventory(stagedHints);
      // Drop hints for providers no longer in the desired inventory.
      const desiredIds = new Set(desired.map((e) => e.id));
      for (const id of [...stagedHints.keys()]) {
        if (!desiredIds.has(id)) stagedHints.delete(id);
      }

      // 4. Suppress no-op writes when value and metadata already match.
      if (
        existingPlugins &&
        isExpectedPluginsMetadata(ordinary.metadata) &&
        samePluginsInventory(existingPlugins, desired)
      ) {
        this.hints = stagedHints;
        this.clearConsumedChanges(consumedVersions);
        this.lastPublishedDigest = JSON.stringify(desired);
        return;
      }

      const operationId = crypto.randomUUID();
      if (!this.isActiveExecutorFor(sessionId, leaseGeneration, scopeGeneration)) {
        return;
      }
      try {
        const result = (await this.deps.getApi().request(
          "session.variables.patch",
          {
            operation_id: operationId,
            expected: ordinary.witness,
            change: {
              scoped_set: [
                {
                  name: "plugins",
                  value: desired,
                  visibility: "visible",
                  persistence: "persisted",
                  editors: ["client"],
                },
              ],
            },
          },
          sessionId,
        )) as { status?: string; reason?: { code?: string } } | null;

        if (!this.isActiveExecutorFor(sessionId, leaseGeneration, scopeGeneration)) {
          return;
        }
        if (result?.status === "rejected") {
          const code = result.reason?.code ?? "";
          if (
            code === "variable_conflict" ||
            code === "conflict" ||
            code === "stale_witness"
          ) {
            continue;
          }
          return;
        }
        if (result?.status === "unknown") {
          this.pendingOperation = {
            operationId,
            sessionId,
            leaseGeneration,
            scopeGeneration,
            stagedHints,
            consumedVersions,
            desired,
            ordinaryValues: ordinary.values,
          };
          return;
        }
        this.hints = stagedHints;
        this.clearConsumedChanges(consumedVersions);
        const publishedDigest = JSON.stringify(desired);
        this.lastPublishedDigest = publishedDigest;
        this.deps.onStatePublished?.(
          { ...ordinary.values, plugins: desired },
          sessionId,
        );
        return;
      } catch (error) {
        if (!this.isActiveExecutorFor(sessionId, leaseGeneration, scopeGeneration)) {
          return;
        }
        if (error instanceof CommandError) {
          const certified =
            !error.outcomeUnknown &&
            error.details?.operation_id === operationId;
          if (!certified) {
            this.pendingOperation = {
              operationId,
              sessionId,
              leaseGeneration,
              scopeGeneration,
              stagedHints,
              consumedVersions,
              desired,
              ordinaryValues: ordinary.values,
            };
            // Observe once without replaying.
            try {
              const receipt = (await this.deps.getApi().request(
                "session.variables.operation",
                { operation_id: operationId },
                sessionId,
              )) as { status?: string } | null;
              if (
                !this.isActiveExecutorFor(
                  sessionId,
                  leaseGeneration,
                  scopeGeneration,
                ) ||
                this.pendingOperation?.operationId !== operationId
              ) {
                return;
              }
              if (receipt?.status && receipt.status !== "queued") {
                if (receipt.status === "applied") {
                  this.hints = stagedHints;
                  this.clearConsumedChanges(consumedVersions);
                  this.lastPublishedDigest = JSON.stringify(desired);
                  this.deps.onStatePublished?.(
                    { ...ordinary.values, plugins: desired },
                    sessionId,
                  );
                }
                this.pendingOperation = null;
              }
            } catch {
              // Retain pendingOperation until next flush/reconciliation.
            }
            return;
          }
          if (
            error.code === "variable_conflict" ||
            error.code === "conflict" ||
            error.code === "stale_witness"
          ) {
            continue;
          }
          return;
        }
        this.pendingOperation = {
          operationId,
          sessionId,
          leaseGeneration,
          scopeGeneration,
          stagedHints,
          consumedVersions,
          desired,
          ordinaryValues: ordinary.values,
        };
        return;
      }
    }
  }

  private clearConsumedChanges(consumed: ReadonlyMap<string, number>): void {
    for (const [pluginId, version] of consumed) {
      const current = this.pendingChanges.get(pluginId);
      if (current && current.version <= version) {
        this.pendingChanges.delete(pluginId);
      }
    }
  }
}
