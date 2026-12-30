import { normalizeBaseUrl } from "./api/routes";
import { sha256Hex } from "./crypto";

const DB_NAME = "microcrab.vault-local.v1";
const STORE_NAME = "seeds";
const DB_VERSION = 1;
const KEY_DOMAIN = "mc-caller-composite-v1\0";

interface SeedRecord {
  scopeKey: string;
  seedBytes: Uint8Array;
  createdAt: number;
}

const encoder = new TextEncoder();
const memorySeeds = new Map<string, Uint8Array>();
const inflightDerivations = new Map<string, Promise<string>>();

function makeScopeKey(normalizedBase: string, owner: string): string {
  return `${normalizedBase}\0${owner}`;
}

function generateNonZeroSeed(): Uint8Array {
  const seed = new Uint8Array(32);
  for (let attempt = 0; attempt < 8; attempt++) {
    globalThis.crypto.getRandomValues(seed);
    if (seed.some((b) => b !== 0)) {
      return seed;
    }
  }
  seed[0] = 1;
  return seed;
}

function openVaultDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") {
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    try {
      const request = indexedDB.open(DB_NAME, DB_VERSION);
      request.onupgradeneeded = () => {
        const db = request.result;
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          db.createObjectStore(STORE_NAME, { keyPath: "scopeKey" });
        }
      };
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => resolve(null);
      request.onblocked = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function readStoredSeed(scopeKey: string): Promise<Uint8Array | null> {
  const db = await openVaultDb();
  if (!db) {
    return memorySeeds.get(scopeKey) ?? null;
  }
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readonly");
      const req = tx.objectStore(STORE_NAME).get(scopeKey);
      req.onsuccess = () => {
        const rec = req.result as SeedRecord | undefined;
        db.close();
        if (rec?.seedBytes instanceof Uint8Array && rec.seedBytes.length === 32) {
          resolve(rec.seedBytes);
        } else {
          resolve(memorySeeds.get(scopeKey) ?? null);
        }
      };
      req.onerror = () => {
        db.close();
        resolve(memorySeeds.get(scopeKey) ?? null);
      };
    } catch {
      db.close();
      resolve(memorySeeds.get(scopeKey) ?? null);
    }
  });
}

async function writeStoredSeed(scopeKey: string, seedBytes: Uint8Array): Promise<void> {
  memorySeeds.set(scopeKey, seedBytes);
  const db = await openVaultDb();
  if (!db) {
    return;
  }
  await new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readwrite");
      const record: SeedRecord = {
        scopeKey,
        seedBytes,
        createdAt: Date.now(),
      };
      tx.objectStore(STORE_NAME).put(record);
      tx.oncomplete = () => {
        db.close();
        resolve();
      };
      tx.onerror = () => {
        db.close();
        resolve();
      };
      tx.onabort = () => {
        db.close();
        resolve();
      };
    } catch {
      db.close();
      resolve();
    }
  });
}

async function deriveCompositeKeyHex(
  normalizedBase: string,
  owner: string,
  seed32: Uint8Array,
): Promise<string> {
  const prefix = encoder.encode(`${KEY_DOMAIN}${normalizedBase}\0${owner}\0`);
  const combined = new Uint8Array(prefix.length + seed32.length);
  combined.set(prefix, 0);
  combined.set(seed32, prefix.length);
  const hex = await sha256Hex(combined);
  // Defensive non-zero guard for VaultKekSource::CallerComposite.
  if (/^0+$/.test(hex)) {
    return `01${hex.slice(2)}`;
  }
  return hex;
}

const scopeGenerations = new Map<string, number>();

function currentGeneration(scopeKey: string): number {
  return scopeGenerations.get(scopeKey) ?? 0;
}

function bumpGeneration(scopeKey: string): void {
  scopeGenerations.set(scopeKey, currentGeneration(scopeKey) + 1);
}

/**
 * Derive a persistent, origin+owner-scoped 64-hex caller composite key (`VaultKekSource::CallerComposite`).
 * Safe on non-secure LAN HTTP origins (falls back to pure-JS SHA-256 via `sha256Hex`).
 */
export function getOrCreateCallerVaultKeyHex(
  apiBase: string,
  owner: string,
): Promise<string> {
  const normalizedBase = normalizeBaseUrl(apiBase);
  const scopeKey = makeScopeKey(normalizedBase, owner);
  const existing = inflightDerivations.get(scopeKey);
  if (existing) {
    return existing;
  }
  const gen = currentGeneration(scopeKey);
  const promise = (async () => {
    let seed = await readStoredSeed(scopeKey);
    if (seed?.length !== 32 || !seed.some((b) => b !== 0)) {
      seed = generateNonZeroSeed();
      if (currentGeneration(scopeKey) === gen) {
        await writeStoredSeed(scopeKey, seed);
      }
    }
    return deriveCompositeKeyHex(normalizedBase, owner, seed);
  })().finally(() => {
    if (inflightDerivations.get(scopeKey) === promise) {
      inflightDerivations.delete(scopeKey);
    }
  });
  inflightDerivations.set(scopeKey, promise);
  return promise;
}

/**
 * Remove locally persisted vault seed(s) for an API base and optional owner.
 */
export async function clearLocalVaultSeedsForScope(
  apiBase: string,
  owner?: string,
): Promise<void> {
  const normalizedBase = normalizeBaseUrl(apiBase);
  const exactKey = owner === undefined ? null : makeScopeKey(normalizedBase, owner);
  const prefix = `${normalizedBase}\0`;

  if (exactKey !== null) {
    bumpGeneration(exactKey);
  } else {
    for (const key of new Set([
      ...memorySeeds.keys(),
      ...inflightDerivations.keys(),
      ...scopeGenerations.keys(),
    ])) {
      if (key.startsWith(prefix)) {
        bumpGeneration(key);
      }
    }
  }
  for (const key of Array.from(memorySeeds.keys())) {
    if (exactKey !== null ? key === exactKey : key.startsWith(prefix)) {
      memorySeeds.delete(key);
    }
  }
  for (const key of Array.from(inflightDerivations.keys())) {
    if (exactKey !== null ? key === exactKey : key.startsWith(prefix)) {
      inflightDerivations.delete(key);
    }
  }

  const db = await openVaultDb();
  if (!db) {
    return;
  }
  await new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(STORE_NAME, "readwrite");
      const store = tx.objectStore(STORE_NAME);
      if (exactKey !== null) {
        store.delete(exactKey);
      } else {
        const req = store.openCursor();
        req.onsuccess = () => {
          const cursor = req.result;
          if (!cursor) return;
          if (typeof cursor.key === "string" && cursor.key.startsWith(prefix)) {
            cursor.delete();
          }
          cursor.continue();
        };
      }
      tx.oncomplete = () => {
        db.close();
        resolve();
      };
      tx.onerror = () => {
        db.close();
        resolve();
      };
      tx.onabort = () => {
        db.close();
        resolve();
      };
    } catch {
      db.close();
      resolve();
    }
  });
}
