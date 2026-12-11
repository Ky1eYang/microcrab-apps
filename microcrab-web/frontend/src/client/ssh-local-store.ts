export interface LocalSshHop {
  readonly host: string;
  readonly port?: number;
  readonly username?: string;
  readonly local_key_id?: string;
}

export interface LocalSshProfile {
  readonly id: string;
  readonly project_id?: string;
  readonly label: string;
  readonly host: string;
  readonly port?: number;
  readonly username?: string;
  readonly local_key_id?: string;
  readonly proxy_jump: readonly LocalSshHop[];
  readonly workspace_root?: string;
  readonly remote_state_dir?: string;
  readonly updated_at_ms: number;
}

export interface LocalSshKeyRecord {
  readonly key_id: string;
  readonly label: string;
  readonly encrypted_pem: string;
  readonly created_at_ms: number;
}

export interface LocalSshKeyMeta {
  readonly key_id: string;
  readonly label: string;
  readonly created_at_ms: number;
}

export interface PrivateKeyInspection {
  readonly valid: boolean;
  readonly encrypted: boolean;
  readonly reason?:
    | "empty"
    | "unrecognized_format"
    | "malformed_openssh_key"
    | "plaintext_key";
}

export const SSH_LOCAL_DB_NAME = "microcrab.ssh-local.v1";

function decodeUtf8(bytes: Uint8Array): string {
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

function readLengthPrefixedString(
  bytes: Uint8Array,
  offset: number,
): { readonly value: string; readonly next: number } | null {
  if (offset + 4 > bytes.length) return null;
  const len =
    ((bytes[offset]! << 24) |
      (bytes[offset + 1]! << 16) |
      (bytes[offset + 2]! << 8) |
      bytes[offset + 3]!) >>>
    0;
  const start = offset + 4;
  if (start + len > bytes.length) return null;
  try {
    return {
      value: decodeUtf8(bytes.subarray(start, start + len)),
      next: start + len,
    };
  } catch {
    return null;
  }
}

export function inspectOpenSshPrivateKey(pem: string): PrivateKeyInspection {
  const trimmed = pem.trim();
  if (!trimmed) {
    return { valid: false, encrypted: false, reason: "empty" };
  }

  const openSshMatch = trimmed.match(
    /-----BEGIN OPENSSH PRIVATE KEY-----([\s\S]+?)-----END OPENSSH PRIVATE KEY-----/,
  );
  if (openSshMatch) {
    const b64 = openSshMatch[1]!.replace(/\s+/g, "");
    let raw: Uint8Array;
    try {
      const bin = atob(b64);
      raw = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) {
        raw[i] = bin.charCodeAt(i);
      }
    } catch {
      return { valid: false, encrypted: false, reason: "malformed_openssh_key" };
    }

    const magic = "openssh-key-v1\0";
    if (raw.length < magic.length) {
      return { valid: false, encrypted: false, reason: "malformed_openssh_key" };
    }
    for (let i = 0; i < magic.length; i++) {
      if (raw[i] !== magic.charCodeAt(i)) {
        return {
          valid: false,
          encrypted: false,
          reason: "malformed_openssh_key",
        };
      }
    }

    const cipher = readLengthPrefixedString(raw, magic.length);
    if (!cipher) {
      return { valid: false, encrypted: false, reason: "malformed_openssh_key" };
    }
    const kdf = readLengthPrefixedString(raw, cipher.next);
    if (!kdf) {
      return { valid: false, encrypted: false, reason: "malformed_openssh_key" };
    }
    const encrypted = cipher.value !== "none" && kdf.value !== "none";
    return encrypted
      ? { valid: true, encrypted: true }
      : { valid: true, encrypted: false, reason: "plaintext_key" };
  }

  if (
    /-----BEGIN ENCRYPTED PRIVATE KEY-----/.test(trimmed) ||
    (/-----BEGIN (?:RSA|EC|DSA) PRIVATE KEY-----/.test(trimmed) &&
      /Proc-Type:\s*4,ENCRYPTED/i.test(trimmed))
  ) {
    return { valid: true, encrypted: true };
  }

  if (
    /-----BEGIN (?:RSA |EC |DSA )?PRIVATE KEY-----[\s\S]+-----END (?:RSA |EC |DSA )?PRIVATE KEY-----/.test(
      trimmed,
    )
  ) {
    return { valid: true, encrypted: false, reason: "plaintext_key" };
  }

  return { valid: false, encrypted: false, reason: "unrecognized_format" };
}

function withDb<T>(work: (db: IDBDatabase) => Promise<T>): Promise<T> {
  if (typeof indexedDB === "undefined") {
    return Promise.reject(new Error("IndexedDB is unavailable in this environment"));
  }
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(SSH_LOCAL_DB_NAME, 1);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains("profiles")) {
        db.createObjectStore("profiles", { keyPath: "id" });
      }
      if (!db.objectStoreNames.contains("keys")) {
        db.createObjectStore("keys", { keyPath: "key_id" });
      }
    };
    request.onerror = () => {
      reject(
        new Error(
          `Failed opening SSH local store: ${request.error?.message ?? "unknown error"}`,
        ),
      );
    };
    request.onsuccess = () => {
      const db = request.result;
      db.onversionchange = () => {
        db.close();
      };
      void work(db).then(
        (result) => {
          db.close();
          resolve(result);
        },
        (error) => {
          db.close();
          reject(error);
        },
      );
    };
  });
}

function transact<T>(
  db: IDBDatabase,
  storeName: "profiles" | "keys",
  mode: IDBTransactionMode,
  run: (store: IDBObjectStore) => IDBRequest<T>,
): Promise<T> {
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, mode);
    const req = run(tx.objectStore(storeName));
    let result: T;
    req.onsuccess = () => {
      result = req.result;
    };
    tx.oncomplete = () => resolve(result);
    tx.onerror = () =>
      reject(
        new Error(
          `SSH IndexedDB ${storeName}: ${tx.error?.message ?? req.error?.message}`,
        ),
      );
  });
}

export async function listLocalProfiles(): Promise<LocalSshProfile[]> {
  if (typeof indexedDB === "undefined") return [];
  const items = await withDb((db) =>
    transact<LocalSshProfile[]>(db, "profiles", "readonly", (s) => s.getAll()),
  );
  return items.sort((a, b) => b.updated_at_ms - a.updated_at_ms);
}

export async function getLocalProfileForProject(
  projectId: string,
): Promise<LocalSshProfile | null> {
  const profiles = await listLocalProfiles();
  return profiles.find((p) => p.project_id === projectId) ?? null;
}

export async function saveLocalProfile(
  profile: Omit<LocalSshProfile, "id" | "updated_at_ms"> & {
    readonly id?: string;
  },
): Promise<LocalSshProfile> {
  const id = profile.id?.trim() || `local_p_${crypto.randomUUID().slice(0, 12)}`;
  const next: LocalSshProfile = {
    ...profile,
    id,
    host: profile.host.trim(),
    label: profile.label.trim() || profile.host.trim(),
    updated_at_ms: Date.now(),
  };
  await withDb((db) =>
    transact(db, "profiles", "readwrite", (s) => s.put(next)),
  );
  return next;
}

export async function deleteLocalProfile(id: string): Promise<void> {
  await withDb((db) =>
    transact(db, "profiles", "readwrite", (s) => s.delete(id)),
  );
}

export async function deleteLocalProfilesForProject(
  projectId: string,
): Promise<void> {
  const target = projectId.trim();
  if (!target || typeof indexedDB === "undefined") return;
  const profiles = await listLocalProfiles();
  for (const profile of profiles) {
    if (profile.project_id === target) {
      await deleteLocalProfile(profile.id);
    }
  }
}

export async function listLocalKeys(): Promise<LocalSshKeyMeta[]> {
  if (typeof indexedDB === "undefined") return [];
  const records = await withDb((db) =>
    transact<LocalSshKeyRecord[]>(db, "keys", "readonly", (s) => s.getAll()),
  );
  return records
    .map((item) => ({
      key_id: item.key_id,
      label: item.label,
      created_at_ms: item.created_at_ms,
    }))
    .sort((a, b) => b.created_at_ms - a.created_at_ms);
}

export async function saveLocalEncryptedKey(
  label: string,
  pem: string,
): Promise<LocalSshKeyMeta> {
  const inspection = inspectOpenSshPrivateKey(pem);
  if (!inspection.valid) {
    throw new Error("invalid_private_key");
  }
  if (!inspection.encrypted) {
    throw new Error("plaintext_key_not_allowed");
  }
  const key_id = `local_k_${crypto.randomUUID().slice(0, 12)}`;
  const record: LocalSshKeyRecord = {
    key_id,
    label: label.trim() || "SSH Key",
    encrypted_pem: `${pem.trim()}\n`,
    created_at_ms: Date.now(),
  };
  await withDb((db) =>
    transact(db, "keys", "readwrite", (s) => s.put(record)),
  );
  return {
    key_id: record.key_id,
    label: record.label,
    created_at_ms: record.created_at_ms,
  };
}

export async function getLocalKeyPem(keyId: string): Promise<string | null> {
  if (typeof indexedDB === "undefined") return null;
  const record = await withDb((db) =>
    transact<LocalSshKeyRecord | undefined>(db, "keys", "readonly", (s) =>
      s.get(keyId),
    ),
  );
  return record?.encrypted_pem ?? null;
}

export async function deleteLocalKey(keyId: string): Promise<void> {
  await withDb((db) =>
    transact(db, "keys", "readwrite", (s) => s.delete(keyId)),
  );
}

export async function clearAllSshLocalCache(): Promise<void> {
  if (typeof indexedDB === "undefined") return;
  await withDb(async (db) => {
    await transact(db, "profiles", "readwrite", (s) => s.clear());
    await transact(db, "keys", "readwrite", (s) => s.clear());
  });
}

export async function getSshLocalCacheSummary(): Promise<{
  readonly profileCount: number;
  readonly keyCount: number;
}> {
  const [profiles, keys] = await Promise.all([
    listLocalProfiles(),
    listLocalKeys(),
  ]);
  return { profileCount: profiles.length, keyCount: keys.length };
}
