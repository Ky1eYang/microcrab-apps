import type {
  ToolTreeDescriptor,
  ToolTreeResourceRef,
} from "../tool-tree-schema";
import { parseBoundedPluginJson } from "../schema";
import {
  LIMITS,
  type Json,
  type PluginToolIdentity,
  type ToolTreeSettledNotice,
} from "../types";
import { sha256Hex } from "./bundled";

export interface OrderPosition {
  turn_id: number;
  round_id: number;
}

export interface ToolTreeScope {
  serverOrigin: string;
  ownerId: string;
  sessionId: string;
  parentSessionId: string;
  leaseId: string;
  leaseGeneration: number;
  catalogDigest: string;
  epoch: number;
  historyGeneration: number;
}

export interface ActiveToolBinding {
  readonly scopeKey: string;
  readonly canonicalPath: string;
  readonly pluginId: string;
  readonly position: Readonly<OrderPosition>;
  readonly artifact: string;
  readonly abi: "0.4.0" | "0.4.1";
  readonly workerGeneration: number;
  readonly privateTargetKeyHex: string;
  readonly resources: readonly Readonly<ToolTreeResourceRef>[];
  readonly descriptorDigest: string;
  readonly establishedSeq: number;
}

export interface DescribeCandidate {
  pluginId: string;
  artifact: string;
  abi: "0.4.0" | "0.4.1";
  workerGeneration: number;
  privateTargetKeyHex: string;
  resources: ToolTreeResourceRef[];
  descriptorDigest: string;
  slotInvalidation: number;
}

export interface PublicListEntry {
  type: "directory" | "tool";
  path: string;
  description: string;
}

export interface RootCursorRecord {
  kind: "root";
  scopeKey: string;
  canonicalPath: "/";
  snapshotDigest: string;
  nextIndex: number;
  providerInvalidation: number;
}

export interface ProviderCursorRecord {
  kind: "provider";
  scopeKey: string;
  canonicalPath: string;
  pluginId: string;
  artifact: string;
  workerGeneration: number;
  providerInvalidation: number;
  providerCursor?: string;
  bufferedEntries: PublicListEntry[];
  seenKinds: Map<string, "directory" | "tool">;
}

export type ToolTreeCursorRecord = RootCursorRecord | ProviderCursorRecord;

interface PendingDescribe {
  invocationId: string;
  identity: PluginToolIdentity;
  scope: ToolTreeScope;
  scopeKey: string;
  canonicalPath: string;
  pluginId: string;
  position: OrderPosition;
  initialInvalidation: number;
  initialExternalInvalidation: number;
  phase: "in_flight" | "awaiting_settlement" | "settled";
  candidate?: DescribeCandidate;
}

interface PathSlot {
  scopeKey: string;
  canonicalPath: string;
  pluginId: string;
  invalidationCounter: number;
  externalInvalidationCounter: number;
  active: ActiveToolBinding | null;
  conflictPosition: OrderPosition | null;
  pendingDescribes: Map<string, PendingDescribe>;
}

export interface CapturedCallBinding {
  binding: ActiveToolBinding;
  invalidationCounter: number;
  release: () => void;
}

export function isSafeOrderPosition(
  turnId: number | null | undefined,
  roundId: number | null | undefined,
): turnId is number {
  return (
    typeof turnId === "number" &&
    Number.isSafeInteger(turnId) &&
    turnId >= 0 &&
    typeof roundId === "number" &&
    Number.isSafeInteger(roundId) &&
    roundId >= 0
  );
}

export function compareOrderPosition(
  a: OrderPosition,
  b: OrderPosition,
): -1 | 0 | 1 {
  if (a.turn_id !== b.turn_id) return a.turn_id < b.turn_id ? -1 : 1;
  if (a.round_id !== b.round_id) return a.round_id < b.round_id ? -1 : 1;
  return 0;
}

export function makeScopeKey(scope: ToolTreeScope): string {
  return JSON.stringify([
    scope.serverOrigin,
    scope.ownerId,
    scope.sessionId,
    scope.parentSessionId,
    scope.leaseId,
    scope.leaseGeneration,
    scope.catalogDigest,
    scope.epoch,
    scope.historyGeneration,
  ]);
}

function canonicalizeValue(value: Json): Json {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(canonicalizeValue);
  const sorted: Record<string, Json> = {};
  for (const key of Object.keys(value).sort()) {
    sorted[key] = canonicalizeValue(value[key]);
  }
  return sorted;
}

export function canonicalJsonStringify(value: Json): string {
  return JSON.stringify(canonicalizeValue(value));
}

export function bytesToHex(bytes: Uint8Array): string {
  let hex = "";
  for (const b of bytes) hex += b.toString(16).padStart(2, "0");
  return hex;
}

export async function canonicalDescriptorDigest(
  descriptor: ToolTreeDescriptor,
): Promise<string> {
  const inputSchema = parseBoundedPluginJson<Json>(descriptor.inputSchemaJson);
  const outputSchema =
    descriptor.outputSchemaJson !== undefined
      ? parseBoundedPluginJson<Json>(descriptor.outputSchemaJson)
      : null;
  const hints =
    descriptor.hintsJson !== undefined
      ? parseBoundedPluginJson<Json>(descriptor.hintsJson)
      : null;
  const canonical = canonicalJsonStringify({
    description: descriptor.description,
    input_schema: inputSchema,
    output_schema: outputSchema,
    hints,
  });
  return sha256Hex(canonical);
}

export function normalizeAndVerifyResources(
  refs: readonly ToolTreeResourceRef[],
  lookupRevision: (id: string) => string | null,
): ToolTreeResourceRef[] {
  const byId = new Map<string, string>();
  for (const ref of refs) {
    const liveRev = lookupRevision(ref.id);
    if (liveRev === null || liveRev !== ref.revision) {
      throw new Error(
        `Resource grant '${ref.id}' is missing, disabled, or its revision changed`,
      );
    }
    const existing = byId.get(ref.id);
    if (existing !== undefined && existing !== ref.revision) {
      throw new Error(
        `Descriptor references conflicting revisions for resource '${ref.id}'`,
      );
    }
    byId.set(ref.id, ref.revision);
  }
  return [...byId.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([id, revision]) => ({ id, revision }));
}

export function sameNormalizedResources(
  a: readonly ToolTreeResourceRef[],
  b: readonly ToolTreeResourceRef[],
): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].id !== b[i].id || a[i].revision !== b[i].revision) return false;
  }
  return true;
}

interface BindingComparable {
  pluginId: string;
  artifact: string;
  abi: "0.4.0" | "0.4.1";
  workerGeneration: number;
  privateTargetKeyHex: string;
  resources: readonly Readonly<ToolTreeResourceRef>[];
  descriptorDigest: string;
}

function sameCandidateIdentity(
  a: BindingComparable,
  b: BindingComparable,
): boolean {
  return (
    a.pluginId === b.pluginId &&
    a.artifact === b.artifact &&
    a.abi === b.abi &&
    a.workerGeneration === b.workerGeneration &&
    a.privateTargetKeyHex === b.privateTargetKeyHex &&
    a.descriptorDigest === b.descriptorDigest &&
    sameNormalizedResources(a.resources, b.resources)
  );
}

function identityMatchesSettlement(
  expected: PluginToolIdentity,
  settled: ToolTreeSettledNotice,
): boolean {
  return (
    expected.invocation_id === settled.invocation_id &&
    expected.call_id === settled.call_id &&
    expected.session_id === settled.session_id &&
    expected.parent_session_id === settled.parent_session_id &&
    expected.catalog_digest === settled.catalog_digest &&
    expected.epoch === settled.epoch &&
    expected.turn_id === settled.turn_id &&
    expected.round_id === settled.round_id &&
    (expected.history_anchor ?? null) === (settled.history_anchor ?? null)
  );
}

export class ToolTreeBindingState {
  private slots = new Map<string, PathSlot>();
  private pendingIndex = new Map<string, PathSlot>();
  private inFlightCalls = new WeakMap<ActiveToolBinding, number>();
  private cursors = new Map<string, Map<string, ToolTreeCursorRecord>>();
  private cursorOwner = new Map<string, string>();
  private providerInvalidation = new Map<string, number>();
  private globalInvalidation = 0;
  private scopeMeta = new Map<string, ToolTreeScope>();
  private seq = 0;

  private slotKey(scopeKey: string, canonicalPath: string): string {
    return `${scopeKey}\n${canonicalPath}`;
  }

  private getOrCreateSlot(
    scope: ToolTreeScope,
    scopeKey: string,
    canonicalPath: string,
    pluginId: string,
  ): PathSlot {
    const key = this.slotKey(scopeKey, canonicalPath);
    let slot = this.slots.get(key);
    if (!slot) {
      slot = {
        scopeKey,
        canonicalPath,
        pluginId,
        invalidationCounter: 0,
        externalInvalidationCounter: 0,
        active: null,
        conflictPosition: null,
        pendingDescribes: new Map(),
      };
      this.slots.set(key, slot);
      this.scopeMeta.set(scopeKey, scope);
    }
    return slot;
  }

  getProviderInvalidation(providerKey: string): number {
    return (
      (this.providerInvalidation.get(providerKey) ?? 0) +
      this.globalInvalidation
    );
  }

  private bumpProviderInvalidation(providerKey: string): void {
    this.providerInvalidation.set(
      providerKey,
      (this.providerInvalidation.get(providerKey) ?? 0) + 1,
    );
  }

  private dropCursorsForProvider(providerKey: string): void {
    const map = this.cursors.get(providerKey);
    if (!map) return;
    for (const token of map.keys()) this.cursorOwner.delete(token);
    this.cursors.delete(providerKey);
  }

  private dropProviderPathCursors(
    pluginId: string,
    canonicalPath?: string,
  ): void {
    const map = this.cursors.get(pluginId);
    if (!map) return;
    if (!canonicalPath) {
      this.dropCursorsForProvider(pluginId);
      return;
    }
    for (const [token, rec] of map) {
      if (
        rec.kind === "provider" &&
        (canonicalPath === rec.canonicalPath ||
          canonicalPath.startsWith(rec.canonicalPath))
      ) {
        map.delete(token);
        this.cursorOwner.delete(token);
      }
    }
  }

  issueCursor(providerKey: string, record: ToolTreeCursorRecord): string {
    let map = this.cursors.get(providerKey);
    if (!map) {
      map = new Map();
      this.cursors.set(providerKey, map);
    }
    while (map.size >= LIMITS.toolTreeCursors) {
      const oldest = map.keys().next().value;
      if (oldest === undefined) break;
      map.delete(oldest);
      this.cursorOwner.delete(oldest);
    }
    const token = crypto.randomUUID();
    map.set(token, record);
    this.cursorOwner.set(token, providerKey);
    return token;
  }

  takeCursor(
    token: string,
    scopeKey: string,
    canonicalPath: string,
    expected?: {
      pluginId?: string;
      artifact?: string;
      workerGeneration?: number;
      snapshotDigest?: string;
    },
  ): ToolTreeCursorRecord | null {
    const owner = this.cursorOwner.get(token);
    if (!owner) return null;
    this.cursorOwner.delete(token);
    const map = this.cursors.get(owner);
    if (!map) return null;
    const record = map.get(token);
    map.delete(token);
    if (!record) return null;
    if (record.scopeKey !== scopeKey || record.canonicalPath !== canonicalPath)
      return null;
    if (record.providerInvalidation !== this.getProviderInvalidation(owner))
      return null;
    if (record.kind === "root") {
      if (
        expected?.pluginId !== undefined ||
        (expected?.snapshotDigest !== undefined &&
          record.snapshotDigest !== expected.snapshotDigest)
      )
        return null;
      return record;
    }
    if (
      expected?.pluginId !== record.pluginId ||
      (expected.artifact !== undefined &&
        record.artifact !== expected.artifact) ||
      (expected.workerGeneration !== undefined &&
        record.workerGeneration !== expected.workerGeneration)
    )
      return null;
    return record;
  }

  beginDescribe(
    scope: ToolTreeScope,
    canonicalPath: string,
    pluginId: string,
    identity: PluginToolIdentity,
    position: OrderPosition,
  ): { scopeKey: string; initialInvalidation: number } {
    const scopeKey = makeScopeKey(scope);
    const slot = this.getOrCreateSlot(scope, scopeKey, canonicalPath, pluginId);
    const pending: PendingDescribe = {
      invocationId: identity.invocation_id,
      identity: structuredClone(identity),
      scope: { ...scope },
      scopeKey,
      canonicalPath,
      pluginId,
      position: { ...position },
      initialInvalidation: slot.invalidationCounter,
      initialExternalInvalidation: slot.externalInvalidationCounter,
      phase: "in_flight",
    };
    slot.pendingDescribes.set(identity.invocation_id, pending);
    this.pendingIndex.set(identity.invocation_id, slot);
    return { scopeKey, initialInvalidation: slot.invalidationCounter };
  }

  completeDescribe(
    invocationId: string,
    candidate: Omit<DescribeCandidate, "slotInvalidation">,
    guardsCurrent: () => boolean,
  ): { accepted: boolean; replaced: boolean; conflict: boolean } {
    const slot = this.pendingIndex.get(invocationId);
    if (!slot) return { accepted: false, replaced: false, conflict: false };
    const pending = slot.pendingDescribes.get(invocationId);
    if (!pending || pending.phase !== "in_flight")
      return { accepted: false, replaced: false, conflict: false };
    if (!guardsCurrent()) {
      this.abortDescribe(invocationId);
      return { accepted: false, replaced: false, conflict: false };
    }
    if (slot.externalInvalidationCounter !== pending.initialExternalInvalidation) {
      // An external invalidation (resource/provider change/conflict) happened mid-describe.
      this.abortDescribe(invocationId);
      return { accepted: false, replaced: false, conflict: false };
    }
    if (
      slot.conflictPosition &&
      compareOrderPosition(pending.position, slot.conflictPosition) <= 0
    ) {
      this.abortDescribe(invocationId);
      return { accepted: false, replaced: false, conflict: true };
    }

    let replaced = false;
    let slotInvalidation = slot.invalidationCounter;
    if (slot.active) {
      const cmp = compareOrderPosition(slot.active.position, pending.position);
      if (cmp > 0) {
        // Older describe finishing after a newer binding must not overwrite it.
        this.abortDescribe(invocationId);
        return { accepted: false, replaced: false, conflict: false };
      }
      if (cmp === 0) {
        if (!sameCandidateIdentity(slot.active, candidate)) {
          this.markConflict(slot, pending.position);
          return { accepted: false, replaced: false, conflict: true };
        }
      } else if (!sameCandidateIdentity(slot.active, candidate)) {
        // Explicit later describe discovered a changed target: retire old A and
        // allow this describe (and equal-position peers agreeing with it) to
        // establish B once durably settled.
        slot.active = null;
        slot.invalidationCounter++;
        slotInvalidation = slot.invalidationCounter;
        replaced = true;
        this.bumpProviderInvalidation(slot.pluginId);
        this.dropCursorsForProvider(slot.pluginId);
      }
    }

    pending.phase = "awaiting_settlement";
    pending.candidate = {
      ...candidate,
      resources: candidate.resources.map((r) => ({ ...r })),
      slotInvalidation,
    };
    return { accepted: true, replaced, conflict: false };
  }

  abortDescribe(
    invocationId: string,
    verifyLiveGuards?: (binding: DescribeCandidate) => boolean,
  ): void {
    const slot = this.pendingIndex.get(invocationId);
    if (!slot) return;
    this.pendingIndex.delete(invocationId);
    const pending = slot.pendingDescribes.get(invocationId);
    if (!pending) return;
    slot.pendingDescribes.delete(invocationId);
    if (verifyLiveGuards) {
      this.tryPromotePosition(slot, pending.position, verifyLiveGuards);
    }
    this.cleanupEmptySlot(slot);
  }

  settleInvocation(
    settled: ToolTreeSettledNotice,
    lease: { leaseId: string | null; leaseGeneration: number },
    verifyLiveGuards: (binding: DescribeCandidate) => boolean,
  ): void {
    const slot = this.pendingIndex.get(settled.invocation_id);
    if (!slot) return;
    const pending = slot.pendingDescribes.get(settled.invocation_id);
    if (!pending) {
      this.pendingIndex.delete(settled.invocation_id);
      return;
    }
    // Idempotent duplicate settlement guard.
    if (pending.phase === "settled") return;
    if (
      !identityMatchesSettlement(pending.identity, settled) ||
      !lease.leaseId ||
      pending.scope.leaseId !== lease.leaseId ||
      pending.scope.leaseGeneration !== lease.leaseGeneration
    ) {
      return;
    }
    if (
      settled.status !== "completed" ||
      (settled.error !== undefined && settled.error !== null)
    ) {
      this.abortDescribe(settled.invocation_id, verifyLiveGuards);
      return;
    }
    if (pending.phase !== "awaiting_settlement" || !pending.candidate) {
      // Settlement arrived without a valid completed candidate (e.g. cancelled/rejected locally).
      this.abortDescribe(settled.invocation_id, verifyLiveGuards);
      return;
    }
    pending.phase = "settled";
    this.tryPromotePosition(slot, pending.position, verifyLiveGuards);
    this.cleanupEmptySlot(slot);
  }

  private markConflict(slot: PathSlot, position: OrderPosition): void {
    slot.active = null;
    slot.invalidationCounter++;
    slot.externalInvalidationCounter++;
    if (
      !slot.conflictPosition ||
      compareOrderPosition(slot.conflictPosition, position) < 0
    ) {
      slot.conflictPosition = { ...position };
    }
    for (const [id, entry] of slot.pendingDescribes) {
      if (compareOrderPosition(entry.position, position) === 0) {
        slot.pendingDescribes.delete(id);
        this.pendingIndex.delete(id);
      }
    }
    this.bumpProviderInvalidation(slot.pluginId);
    this.dropCursorsForProvider(slot.pluginId);
  }

  private tryPromotePosition(
    slot: PathSlot,
    position: OrderPosition,
    verifyLiveGuards: (binding: DescribeCandidate) => boolean,
  ): void {
    const peers: PendingDescribe[] = [];
    for (const entry of slot.pendingDescribes.values()) {
      if (compareOrderPosition(entry.position, position) === 0) {
        peers.push(entry);
      }
    }
    if (peers.length === 0) return;
    // Skip promotion while any equal-position describe is still unsettled.
    if (peers.some((p) => p.phase !== "settled" || !p.candidate)) return;

    const first = peers[0].candidate!;
    for (let i = 1; i < peers.length; i++) {
      if (!sameCandidateIdentity(first, peers[i].candidate!)) {
        this.markConflict(slot, position);
        return;
      }
    }
    if (
      slot.conflictPosition &&
      compareOrderPosition(position, slot.conflictPosition) <= 0
    ) {
      this.clearPeers(slot, peers);
      return;
    }
    if (slot.active) {
      const cmp = compareOrderPosition(slot.active.position, position);
      if (cmp > 0) {
        this.clearPeers(slot, peers);
        return;
      }
      if (cmp === 0 && !sameCandidateIdentity(slot.active, first)) {
        this.markConflict(slot, position);
        return;
      }
    }
    // Check external invalidation counter and live guards before promoting.
    const validPeers = peers.filter(
      (p) => p.initialExternalInvalidation === slot.externalInvalidationCounter,
    );
    if (validPeers.length !== peers.length || !verifyLiveGuards(first)) {
      this.clearPeers(slot, peers);
      return;
    }

    const activeBinding: ActiveToolBinding = Object.freeze({
      scopeKey: slot.scopeKey,
      canonicalPath: slot.canonicalPath,
      pluginId: first.pluginId,
      position: Object.freeze({ ...position }),
      artifact: first.artifact,
      abi: first.abi,
      workerGeneration: first.workerGeneration,
      privateTargetKeyHex: first.privateTargetKeyHex,
      resources: Object.freeze(
        first.resources.map((r) => Object.freeze({ ...r })),
      ),
      descriptorDigest: first.descriptorDigest,
      establishedSeq: ++this.seq,
    });
    slot.active = activeBinding;
    this.clearPeers(slot, peers);
    this.enforceActiveCap(slot.pluginId);
  }

  private clearPeers(slot: PathSlot, peers: readonly PendingDescribe[]): void {
    for (const p of peers) {
      slot.pendingDescribes.delete(p.invocationId);
      this.pendingIndex.delete(p.invocationId);
    }
  }

  private enforceActiveCap(pluginId: string): void {
    const activeSlots: PathSlot[] = [];
    for (const slot of this.slots.values()) {
      if (slot.pluginId === pluginId && slot.active) {
        activeSlots.push(slot);
      }
    }
    if (activeSlots.length <= LIMITS.toolTreeBindings) return;
    // Evict oldest idle bindings only; never evict a running operation.
    activeSlots.sort(
      (a, b) => a.active!.establishedSeq - b.active!.establishedSeq,
    );
    let excess = activeSlots.length - LIMITS.toolTreeBindings;
    for (const slot of activeSlots) {
      if (excess <= 0) break;
      const binding = slot.active!;
      if ((this.inFlightCalls.get(binding) ?? 0) > 0) continue;
      slot.active = null;
      slot.invalidationCounter++;
      slot.externalInvalidationCounter++;
      this.cleanupEmptySlot(slot);
      excess--;
    }
  }

  private cleanupEmptySlot(slot: PathSlot): void {
    if (
      !slot.active &&
      !slot.conflictPosition &&
      slot.pendingDescribes.size === 0
    ) {
      this.slots.delete(this.slotKey(slot.scopeKey, slot.canonicalPath));
    }
  }

  captureBindingForCall(
    scope: ToolTreeScope,
    canonicalPath: string,
    position: OrderPosition,
    verifyLiveGuards: (binding: ActiveToolBinding) => boolean,
  ):
    | { ok: true; captured: CapturedCallBinding }
    | { ok: false; code: string; cause: string } {
    const scopeKey = makeScopeKey(scope);
    const slot = this.slots.get(this.slotKey(scopeKey, canonicalPath));
    if (!slot || !slot.active) {
      return {
        ok: false,
        code: "description_required",
        cause:
          "No settled description exists for this path in the current session scope",
      };
    }
    const active = slot.active;
    if (compareOrderPosition(active.position, position) >= 0) {
      return {
        ok: false,
        code: "description_required",
        cause:
          "A call requires a settled description from a strictly earlier turn/round",
      };
    }
    if (
      slot.conflictPosition &&
      compareOrderPosition(slot.conflictPosition, active.position) >= 0
    ) {
      return {
        ok: false,
        code: "description_required",
        cause:
          "Conflicting descriptions invalidated this path; describe it again in a later round",
      };
    }
    for (const pending of slot.pendingDescribes.values()) {
      if (compareOrderPosition(pending.position, position) < 0) {
        return {
          ok: false,
          code: "description_required",
          cause:
            "An earlier description for this path is still settling; retry after it settles",
        };
      }
    }
    if (!verifyLiveGuards(active)) {
      this.invalidateBindingIfExact(
        scopeKey,
        canonicalPath,
        active,
        slot.invalidationCounter,
      );
      return {
        ok: false,
        code: "target_changed",
        cause:
          "Bound plugin artifact, instance, or resource grant changed since it was described",
      };
    }
    const counter = slot.invalidationCounter;
    this.inFlightCalls.set(active, (this.inFlightCalls.get(active) ?? 0) + 1);
    let released = false;
    return {
      ok: true,
      captured: {
        binding: active,
        invalidationCounter: counter,
        release: () => {
          if (released) return;
          released = true;
          const next = (this.inFlightCalls.get(active) ?? 1) - 1;
          if (next <= 0) this.inFlightCalls.delete(active);
          else this.inFlightCalls.set(active, next);
          this.enforceActiveCap(active.pluginId);
        },
      },
    };
  }

  invalidateBindingIfExact(
    scopeKey: string,
    canonicalPath: string,
    expectedBinding: ActiveToolBinding,
    expectedCounter: number,
  ): boolean {
    const slot = this.slots.get(this.slotKey(scopeKey, canonicalPath));
    if (!slot) return false;
    if (
      slot.active !== expectedBinding ||
      slot.invalidationCounter !== expectedCounter
    ) {
      return false;
    }
    slot.active = null;
    slot.invalidationCounter++;
    slot.externalInvalidationCounter++;
    this.bumpProviderInvalidation(slot.pluginId);
    this.dropProviderPathCursors(slot.pluginId);
    this.cleanupEmptySlot(slot);
    return true;
  }

  invalidateProvider(pluginId: string, resourceId?: string): void {
    this.bumpProviderInvalidation(pluginId);
    this.dropCursorsForProvider(pluginId);
    for (const [key, slot] of [...this.slots.entries()]) {
      if (slot.pluginId !== pluginId) continue;
      if (resourceId !== undefined) {
        const activeUsesResource = slot.active?.resources.some(
          (r) => r.id === resourceId,
        );
        let removedPending = false;
        for (const [id, pending] of [...slot.pendingDescribes.entries()]) {
          // Retire any pending describe referencing this resource or still in-flight
          // (whose resource set is not yet known).
          const uses =
            pending.phase === "in_flight" ||
            pending.candidate?.resources.some((r) => r.id === resourceId);
          if (uses) {
            slot.pendingDescribes.delete(id);
            this.pendingIndex.delete(id);
            removedPending = true;
          }
        }
        if (activeUsesResource || removedPending) {
          if (activeUsesResource) slot.active = null;
          slot.invalidationCounter++;
          slot.externalInvalidationCounter++;
        }
      } else {
        slot.active = null;
        slot.invalidationCounter++;
        slot.externalInvalidationCounter++;
        for (const id of slot.pendingDescribes.keys()) {
          this.pendingIndex.delete(id);
        }
        slot.pendingDescribes.clear();
      }
      if (
        !slot.active &&
        !slot.conflictPosition &&
        slot.pendingDescribes.size === 0
      ) {
        this.slots.delete(key);
      }
    }
  }

  retireOlderEpochs(sessionId: string, currentEpoch: number): void {
    for (const [scopeKey, meta] of [...this.scopeMeta.entries()]) {
      if (meta.sessionId === sessionId && meta.epoch < currentEpoch) {
        this.retireScope(scopeKey);
      }
    }
  }

  retireForLeaseChange(activeLease: {
    role: string | null;
    leaseId: string | null;
    leaseGeneration: number;
    sessionId: string | null;
    catalogDigest: string | null;
  }): void {
    if (
      activeLease.role !== "executor" ||
      !activeLease.leaseId ||
      !activeLease.sessionId
    ) {
      this.retireAll();
      return;
    }
    for (const [scopeKey, meta] of [...this.scopeMeta.entries()]) {
      if (
        meta.leaseId !== activeLease.leaseId ||
        meta.leaseGeneration !== activeLease.leaseGeneration ||
        meta.sessionId !== activeLease.sessionId ||
        (activeLease.catalogDigest !== null &&
          meta.catalogDigest !== activeLease.catalogDigest)
      ) {
        this.retireScope(scopeKey);
      }
    }
  }

  private retireScope(scopeKey: string): void {
    this.scopeMeta.delete(scopeKey);
    for (const [key, slot] of [...this.slots.entries()]) {
      if (slot.scopeKey !== scopeKey) continue;
      for (const id of slot.pendingDescribes.keys()) {
        this.pendingIndex.delete(id);
      }
      this.slots.delete(key);
    }
    for (const [owner, map] of [...this.cursors.entries()]) {
      for (const [token, rec] of [...map.entries()]) {
        if (rec.scopeKey === scopeKey) {
          map.delete(token);
          this.cursorOwner.delete(token);
        }
      }
      if (map.size === 0) this.cursors.delete(owner);
    }
  }

  retireAll(): void {
    this.slots.clear();
    this.pendingIndex.clear();
    this.cursors.clear();
    this.cursorOwner.clear();
    this.scopeMeta.clear();
    this.globalInvalidation++;
  }

  // Test/diagnostics helper: count active bindings across all scopes.
  activeBindingCount(pluginId?: string): number {
    let count = 0;
    for (const slot of this.slots.values()) {
      if (slot.active && (!pluginId || slot.pluginId === pluginId)) count++;
    }
    return count;
  }
}
