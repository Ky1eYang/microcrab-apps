/**
 * Ephemeral in-memory session Vault runtime for local `MCV1` decryption and
 * `@` Secret Var delta staging. Plaintext secrets never enter Redux state,
 * `localStorage`, `sessionStorage`, or IndexedDB.
 */
import {
  createClientSecretEntry,
  encodeSecretValueBytes,
  openVaultCipherBox,
  sealVaultDeltaBox,
  type DecryptedVaultEntry,
  type PublicVaultSurrogate,
  type VaultCipherEntry,
  type VaultUnlockStatus,
} from "./vault-cipher-box";
import { getOrCreateCallerVaultKeyHex } from "./vault-key";

export interface SessionVaultWireState {
  status: VaultUnlockStatus;
  sealed_vault: string | null;
  surrogates: PublicVaultSurrogate[];
}

interface SessionVaultCache {
  sealedVaultB64: string | null;
  status: VaultUnlockStatus;
  surrogates: PublicVaultSurrogate[];
  salt: Uint8Array | null;
  bySurrogate: Map<string, DecryptedVaultEntry>;
  bySlotId: Map<string, DecryptedVaultEntry>;
  decryptTicket: number;
}

interface PendingClientEntry {
  entry: VaultCipherEntry;
  rawText: string;
  ownerId: string;
  sessionId: string; // "" for pre-creation Home draft
}

function pendingKey(ownerId: string, sessionId: string, surrogate: string): string {
  return `${ownerId}\0${sessionId}\0${surrogate}`;
}

function matchesPendingScope(
  pending: PendingClientEntry,
  ownerId: string | undefined,
  sessionId: string | null | undefined,
  allowDraftFallback = false,
): boolean {
  const normOwner = ownerId ?? "";
  const normSession = sessionId ?? "";
  if (pending.ownerId !== normOwner) return false;
  if (pending.sessionId === normSession) return true;
  if (allowDraftFallback && pending.sessionId === "") return true;
  return false;
}

export interface SecretMentionOption {
  surrogate: string;
  label?: string;
  kind: string;
  rawBytes: number;
  pending: boolean;
}

export interface ResolvedSecretView {
  surrogate: string;
  slotId?: string;
  label?: string;
  rawText?: string;
  rawBytes?: number;
  canReveal: boolean;
}

const listeners = new Set<() => void>();
const sessionCaches = new Map<string, SessionVaultCache>();
const pendingEntries = new Map<string, PendingClientEntry>(); // keyed by owner\0session\0surrogate
let revision = 0;

function notify(): void {
  revision += 1;
  for (const listener of listeners) listener();
}

function sessionKey(ownerId: string, sessionId: string): string {
  return `${ownerId}\0${sessionId}`;
}

export function subscribeSessionVault(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function getSessionVaultRevision(): number {
  return revision;
}

export function clearAllSessionVaults(): void {
  sessionCaches.clear();
  pendingEntries.clear();
  notify();
}

export function syncSessionVaultFromWire(options: {
  apiBase: string;
  ownerId: string | undefined;
  sessionId: string | undefined;
  vault: SessionVaultWireState | undefined;
}): void {
  const { apiBase, ownerId, sessionId, vault } = options;
  if (!ownerId || !sessionId || !vault) return;
  const key = sessionKey(ownerId, sessionId);
  const existing = sessionCaches.get(key);
  const nextSealed = vault.sealed_vault ?? null;
  const nextSurrogates = Array.isArray(vault.surrogates) ? vault.surrogates : [];

  const surrogatesChanged =
    !existing ||
    JSON.stringify(existing.surrogates) !== JSON.stringify(nextSurrogates) ||
    existing.status !== vault.status;
  const sealedChanged = !existing || existing.sealedVaultB64 !== nextSealed;

  if (!surrogatesChanged && !sealedChanged) return;

  const ticket = (existing?.decryptTicket ?? 0) + 1;
  const cache: SessionVaultCache = existing
    ? {
        ...existing,
        sealedVaultB64: nextSealed,
        status: vault.status,
        surrogates: nextSurrogates,
        decryptTicket: sealedChanged ? ticket : existing.decryptTicket,
      }
    : {
        sealedVaultB64: nextSealed,
        status: vault.status,
        surrogates: nextSurrogates,
        salt: null,
        bySurrogate: new Map(),
        bySlotId: new Map(),
        decryptTicket: ticket,
      };
  if (!nextSealed) {
    cache.salt = null;
    cache.bySurrogate = new Map();
    cache.bySlotId = new Map();
  }
  sessionCaches.set(key, cache);
  notify();

  if (!sealedChanged || !nextSealed) return;
  const activeTicket = cache.decryptTicket;
  void getOrCreateCallerVaultKeyHex(apiBase, ownerId)
    .then((callerKeyHex) => {
      const current = sessionCaches.get(key);
      if (!current || current.decryptTicket !== activeTicket) return;
      const opened = openVaultCipherBox({
        sealedVaultB64: nextSealed,
        callerKeyHex,
        ownerId,
        sessionId,
      });
      if (opened.status === "unlocked") {
        current.salt = opened.salt;
        current.bySurrogate = opened.bySurrogate;
        current.bySlotId = opened.bySlotId;
        // Reconcile any pending client entries that are now confirmed in the server box.
        for (const sur of opened.bySurrogate.keys()) {
          pendingEntries.delete(pendingKey(ownerId, sessionId, sur));
        }
        notify();
      } else {
        if (
          opened.status === "expired_process_incarnation" &&
          current.status === "unlocked"
        ) {
          // A live ProcessIncarnation box stays unlocked on the server; browser
          // simply cannot decrypt it locally with the caller composite key.
          current.bySurrogate = new Map();
          current.bySlotId = new Map();
        } else {
          current.status = opened.status;
          current.bySurrogate = new Map();
          current.bySlotId = new Map();
        }
        notify();
      }
    })
    .catch(() => {
      // Allow a subsequent sync with the same sealed_vault to retry decryption
      // once the caller key becomes available.
      const current = sessionCaches.get(key);
      if (current && current.decryptTicket === activeTicket) {
        current.sealedVaultB64 = null;
      }
    });
}

export function registerPendingSecret(options: {
  ownerId?: string;
  sessionId?: string | null;
  label?: string;
  rawText: string;
}): { surrogate: string; label?: string; reused: boolean } {
  const { ownerId, sessionId, label, rawText } = options;
  encodeSecretValueBytes(rawText);
  const cache = ownerId && sessionId ? sessionCaches.get(sessionKey(ownerId, sessionId)) : undefined;
  if (cache) {
    for (const entry of cache.bySurrogate.values()) {
      if (entry.rawText === rawText) {
        return { surrogate: entry.surrogate, label: entry.label ?? label, reused: true };
      }
    }
  }
  for (const pending of pendingEntries.values()) {
    if (!matchesPendingScope(pending, ownerId, sessionId)) continue;
    if (pending.rawText === rawText) {
      return {
        surrogate: pending.entry.surrogate,
        label: pending.entry.label ?? label,
        reused: true,
      };
    }
  }
  const existingSurrogates = new Set<string>([
    ...Array.from(pendingEntries.values())
      .filter((p) => matchesPendingScope(p, ownerId, sessionId))
      .map((p) => p.entry.surrogate),
    ...(cache ? Array.from(cache.bySurrogate.keys()) : []),
    ...(cache ? cache.surrogates.map((s) => s.surrogate) : []),
  ]);
  const existingSlotIds = new Set<string>([
    ...Array.from(pendingEntries.values())
      .filter((p) => matchesPendingScope(p, ownerId, sessionId))
      .map((p) => p.entry.slot_id),
    ...(cache ? Array.from(cache.bySlotId.keys()) : []),
  ]);
  const entry = createClientSecretEntry({
    label,
    rawText,
    salt: cache?.salt ?? undefined,
    existingSurrogates,
    existingSlotIds,
  });
  pendingEntries.set(
    pendingKey(ownerId ?? "", sessionId ?? "", entry.surrogate),
    {
      entry,
      rawText,
      ownerId: ownerId ?? "",
      sessionId: sessionId ?? "",
    },
  );
  notify();
  return { surrogate: entry.surrogate, label: entry.label, reused: false };
}

export function getSessionVaultStatus(
  ownerId: string | undefined,
  sessionId: string | undefined,
): VaultUnlockStatus | "empty" {
  if (!ownerId || !sessionId) return "empty";
  return sessionCaches.get(sessionKey(ownerId, sessionId))?.status ?? "empty";
}

/**
 * Promote Home pre-creation draft secrets (`sessionId === ""`) to the newly
 * created Session ID immediately after `session.create` returns so later
 * resolution, editing, and `sealed_vault_delta` construction stay scoped.
 */
export function promoteDraftPendingSecrets(
  ownerId: string | undefined,
  newSessionId: string,
): void {
  if (!newSessionId) return;
  const normOwner = ownerId ?? "";
  const cache = ownerId ? sessionCaches.get(sessionKey(ownerId, newSessionId)) : undefined;
  let moved = false;
  for (const [key, pending] of Array.from(pendingEntries.entries())) {
    if (pending.ownerId !== normOwner || pending.sessionId !== "") continue;
    pendingEntries.delete(key);
    moved = true;
    const sur = pending.entry.surrogate;
    if (cache?.bySurrogate.has(sur)) continue;
    pending.sessionId = newSessionId;
    pendingEntries.set(pendingKey(normOwner, newSessionId, sur), pending);
  }
  if (moved) notify();
}

export function updatePendingSecret(options: {
  ownerId?: string;
  sessionId?: string | null;
  surrogate: string;
  label?: string;
  rawText?: string;
}): { surrogate: string; label?: string } {
  const { ownerId, sessionId, surrogate, label, rawText } = options;
  const normOwner = ownerId ?? "";
  const normSession = sessionId ?? "";
  const key = pendingKey(normOwner, normSession, surrogate);
  const existingPending = pendingEntries.get(key);
  const cleanLabel = label?.trim() || undefined;

  if (existingPending) {
    const valueChanged = rawText !== undefined && rawText !== existingPending.rawText;
    if (!valueChanged) {
      existingPending.entry = {
        ...existingPending.entry,
        label: cleanLabel,
      };
      notify();
      return { surrogate: existingPending.entry.surrogate, label: cleanLabel };
    }
    const rawBytes = encodeSecretValueBytes(rawText);
    // Check if the updated value already exists under another entry; reuse it if so.
    const cache = ownerId && sessionId ? sessionCaches.get(sessionKey(ownerId, sessionId)) : undefined;
    if (cache) {
      for (const entry of cache.bySurrogate.values()) {
        if (entry.rawText === rawText) {
          pendingEntries.delete(key);
          notify();
          return { surrogate: entry.surrogate, label: cleanLabel ?? entry.label };
        }
      }
    }
    for (const [otherKey, other] of pendingEntries.entries()) {
      if (otherKey === key || !matchesPendingScope(other, ownerId, sessionId)) continue;
      if (other.rawText === rawText) {
        pendingEntries.delete(key);
        other.entry = { ...other.entry, label: cleanLabel ?? other.entry.label };
        notify();
        return { surrogate: other.entry.surrogate, label: other.entry.label };
      }
    }
    existingPending.entry = {
      ...existingPending.entry,
      label: cleanLabel,
      raw_bytes: Array.from(rawBytes),
    };
    existingPending.rawText = rawText;
    notify();
    return { surrogate: existingPending.entry.surrogate, label: cleanLabel };
  }

  // Editing an already-committed session surrogate requires a replacement value
  // (or keeps the same surrogate when the entered value matches locally).
  if (rawText === undefined) {
    throw Error("Secret value must be 1..=8192 UTF-8 bytes");
  }
  const created = registerPendingSecret({
    ownerId,
    sessionId,
    label: cleanLabel,
    rawText,
  });
  return { surrogate: created.surrogate, label: created.label };
}

export function listSecretMentionOptions(
  ownerId: string | undefined,
  sessionId: string | null | undefined,
  allowDraftFallback = false,
): SecretMentionOption[] {
  const bySurrogate = new Map<string, SecretMentionOption>();
  const cache = ownerId && sessionId ? sessionCaches.get(sessionKey(ownerId, sessionId)) : undefined;
  if (cache) {
    for (const s of cache.surrogates) {
      bySurrogate.set(s.surrogate, {
        surrogate: s.surrogate,
        label: s.label,
        kind: s.kind,
        rawBytes: s.raw_bytes,
        pending: false,
      });
    }
    for (const e of cache.bySurrogate.values()) {
      if (!bySurrogate.has(e.surrogate)) {
        bySurrogate.set(e.surrogate, {
          surrogate: e.surrogate,
          label: e.label,
          kind: e.kind,
          rawBytes: e.rawBytes.length,
          pending: false,
        });
      }
    }
  }
  for (const p of pendingEntries.values()) {
    if (!matchesPendingScope(p, ownerId, sessionId, allowDraftFallback)) continue;
    bySurrogate.set(p.entry.surrogate, {
      surrogate: p.entry.surrogate,
      label: p.entry.label,
      kind: p.entry.kind,
      rawBytes: p.entry.raw_bytes.length,
      pending: true,
    });
  }
  return Array.from(bySurrogate.values()).sort((a, b) =>
    (a.label ?? a.surrogate).localeCompare(b.label ?? b.surrogate),
  );
}

/**
 * Build a caller-sealed `MCV1` delta envelope ONLY for pending `@` Secret Vars
 * actually referenced in `draftText`. Does NOT run automatic regex scanning.
 */
export async function buildSealedVaultDeltaForText(options: {
  apiBase: string;
  ownerId: string | undefined;
  sessionId: string;
  draftText: string;
  allowDraftFallback?: boolean;
}): Promise<string | undefined> {
  const { apiBase, ownerId, sessionId, draftText, allowDraftFallback = false } = options;
  if (!ownerId || pendingEntries.size === 0) return undefined;
  const matched: VaultCipherEntry[] = [];
  const seenSurrogates = new Set<string>();
  for (const pending of pendingEntries.values()) {
    if (!matchesPendingScope(pending, ownerId, sessionId, allowDraftFallback)) continue;
    const sur = pending.entry.surrogate;
    if (!seenSurrogates.has(sur) && draftText.includes(sur)) {
      seenSurrogates.add(sur);
      matched.push(pending.entry);
    }
  }
  if (matched.length === 0) return undefined;
  const callerKeyHex = await getOrCreateCallerVaultKeyHex(apiBase, ownerId);
  const cache = sessionCaches.get(sessionKey(ownerId, sessionId));
  return sealVaultDeltaBox({
    entries: matched,
    salt: cache?.salt ?? undefined,
    callerKeyHex,
    ownerId,
    sessionId,
  });
}

export function resolveSecretToken(
  token: string,
  ownerId: string | undefined,
  sessionId: string | undefined,
  allowDraftFallback = false,
): ResolvedSecretView {
  const placeholderMatch = /^\{\{secret:([A-Za-z0-9_.-]{1,128})\}\}$/.exec(token);
  const slotId = placeholderMatch?.[1];
  const cache = ownerId && sessionId ? sessionCaches.get(sessionKey(ownerId, sessionId)) : undefined;
  if (cache) {
    const entry = slotId ? cache.bySlotId.get(slotId) : cache.bySurrogate.get(token);
    if (entry) {
      return {
        surrogate: entry.surrogate,
        slotId: entry.slotId,
        label: entry.label,
        rawText: entry.rawText,
        rawBytes: entry.rawBytes.length,
        canReveal: true,
      };
    }
    const pub = !slotId
      ? cache.surrogates.find((item) => item.surrogate === token)
      : undefined;
    if (pub) {
      return {
        surrogate: pub.surrogate,
        label: pub.label,
        rawBytes: pub.raw_bytes,
        canReveal: false,
      };
    }
  }
  if (!slotId) {
    const pending =
      pendingEntries.get(pendingKey(ownerId ?? "", sessionId ?? "", token)) ??
      (allowDraftFallback
        ? pendingEntries.get(pendingKey(ownerId ?? "", "", token))
        : undefined);
    if (pending && matchesPendingScope(pending, ownerId, sessionId, allowDraftFallback)) {
      return {
        surrogate: pending.entry.surrogate,
        slotId: pending.entry.slot_id,
        label: pending.entry.label,
        rawText: pending.rawText,
        rawBytes: pending.entry.raw_bytes.length,
        canReveal: true,
      };
    }
  }
  return {
    surrogate: token,
    slotId,
    canReveal: false,
  };
}
