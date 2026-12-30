/**
 * Pure-TS RFC 5869 HKDF-SHA256, RFC 8439 ChaCha20-Poly1305, and `MCV1`
 * `VaultCipherBox` codec matching `microcrab-core/crates/session/src/state/vault.rs`.
 * Works identically on HTTPS and non-secure LAN HTTP origins (zero `crypto.subtle`).
 */
import { bytesToHex, sha256BytesSync } from "./crypto";

const BOX_MAGIC = new Uint8Array([0x4d, 0x43, 0x56, 0x31]); // "MCV1"
const KEK_KIND_PROCESS = 0x01;
const KEK_KIND_CALLER = 0x02;
const FINGERPRINT_LEN = 8;
const NONCE_LEN = 12;
const HEADER_LEN = 4 + 1 + FINGERPRINT_LEN + 2 + NONCE_LEN; // 27 bytes
const TAG_LEN = 16;
const SALT_LEN = 16;
const MAX_VAULT_ENTRIES = 512;
const MAX_VAULT_ENTRY_BYTES = 8192;
const MAX_VAULT_BOX_B64_BYTES = 1024 * 1024;

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: false });

const HKDF_INFO_PREFIX = encoder.encode("mc-vault-box-v1\0");
const AAD_PREFIX = encoder.encode("mc-vault-aad-v1\0");
const FP_MESSAGE = encoder.encode("mc-vault-kek-fp-v1\0");
const SURROGATE_DOMAIN = encoder.encode("mc-vault-surrogate-v1\0");
const SLOT_ID_DOMAIN = encoder.encode("mc-vault-slot-v1\0");

const SECRET_DESTINATION_PATTERN =
  /^secret:(?:\/\/)?(mc_vault_[a-z][a-z0-9]{1,7}_[0-9a-f]{8}|\{\{secret:[A-Za-z0-9_.-]{1,128}\}\})$/;

export const BARE_SECRET_TOKEN_PATTERN =
  /mc_vault_[a-z][a-z0-9]{1,7}_[0-9a-f]{8}|\{\{secret:[A-Za-z0-9_.-]{1,128}\}\}/g;

export type VaultUnlockStatus =
  | "unlocked"
  | "awaiting_caller_key"
  | "caller_key_mismatch"
  | "expired_process_incarnation"
  | "scope_or_integrity_mismatch";

export interface PublicVaultSurrogate {
  surrogate: string;
  kind: string;
  raw_bytes: number;
  label?: string;
}

export interface VaultCipherEntry {
  slot_id: string;
  kind: string;
  origin: "client" | "agent" | "vault";
  surrogate: string;
  label?: string;
  raw_bytes: number[];
}

export interface DecryptedVaultEntry {
  slotId: string;
  kind: string;
  origin: "client" | "agent" | "vault";
  surrogate: string;
  label?: string;
  rawBytes: Uint8Array;
  rawText: string;
}

interface OpenVaultBoxResult {
  status: VaultUnlockStatus;
  salt: Uint8Array | null;
  entries: DecryptedVaultEntry[];
  bySurrogate: Map<string, DecryptedVaultEntry>;
  bySlotId: Map<string, DecryptedVaultEntry>;
}

function concatBytes(...chunks: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const chunk of chunks) total += chunk.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.length;
  }
  return out;
}

export function hexToBytes(hex: string): Uint8Array | null {
  if (hex.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(hex)) return null;
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function parseNonZeroKek(hex: string): Uint8Array | null {
  const kek = hexToBytes(hex);
  return kek?.length === 32 && kek.some((b) => b !== 0) ? kek : null;
}

function base64UrlEncode(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function base64UrlDecode(b64url: string): Uint8Array | null {
  if (!/^[A-Za-z0-9_-]*$/.test(b64url) || b64url.length % 4 === 1) return null;
  const padded = b64url.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (b64url.length % 4)) % 4);
  try {
    const binary = atob(padded);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}

function hmacSha256(key: Uint8Array, message: Uint8Array): Uint8Array {
  const blockSize = 64;
  const k = key.length > blockSize ? sha256BytesSync(key) : key;
  const ipad = new Uint8Array(blockSize);
  const opad = new Uint8Array(blockSize);
  ipad.fill(0x36);
  opad.fill(0x5c);
  for (let i = 0; i < k.length; i++) {
    ipad[i] ^= k[i];
    opad[i] ^= k[i];
  }
  const inner = sha256BytesSync(concatBytes(ipad, message));
  return sha256BytesSync(concatBytes(opad, inner));
}

function hkdfSha256(
  ikm: Uint8Array,
  salt: Uint8Array,
  info: Uint8Array,
  length: number,
): Uint8Array {
  const actualSalt = salt.length > 0 ? salt : new Uint8Array(32);
  const prk = hmacSha256(actualSalt, ikm);
  const out = new Uint8Array(length);
  let prev: Uint8Array = new Uint8Array(0);
  let offset = 0;
  let counter = 1;
  while (offset < length) {
    prev = hmacSha256(prk, concatBytes(prev, info, new Uint8Array([counter])));
    const take = Math.min(prev.length, length - offset);
    out.set(prev.subarray(0, take), offset);
    offset += take;
    counter += 1;
  }
  return out;
}

function rotl32(v: number, n: number): number {
  return ((v << n) | (v >>> (32 - n))) >>> 0;
}

function quarterRound(s: Uint32Array, a: number, b: number, c: number, d: number): void {
  s[a] = (s[a] + s[b]) >>> 0;
  s[d] = rotl32(s[d] ^ s[a], 16);
  s[c] = (s[c] + s[d]) >>> 0;
  s[b] = rotl32(s[b] ^ s[c], 12);
  s[a] = (s[a] + s[b]) >>> 0;
  s[d] = rotl32(s[d] ^ s[a], 8);
  s[c] = (s[c] + s[d]) >>> 0;
  s[b] = rotl32(s[b] ^ s[c], 7);
}

function readU32LE(bytes: Uint8Array, offset: number): number {
  return (
    (bytes[offset] |
      (bytes[offset + 1] << 8) |
      (bytes[offset + 2] << 16) |
      (bytes[offset + 3] << 24)) >>>
    0
  );
}

function chacha20Block(key: Uint8Array, counter: number, nonce: Uint8Array): Uint8Array {
  const init = new Uint32Array(16);
  init[0] = 0x61707865;
  init[1] = 0x3320646e;
  init[2] = 0x79622d32;
  init[3] = 0x6b206574;
  for (let i = 0; i < 8; i++) init[4 + i] = readU32LE(key, i * 4);
  init[12] = counter >>> 0;
  init[13] = readU32LE(nonce, 0);
  init[14] = readU32LE(nonce, 4);
  init[15] = readU32LE(nonce, 8);

  const work = new Uint32Array(init);
  for (let i = 0; i < 10; i++) {
    quarterRound(work, 0, 4, 8, 12);
    quarterRound(work, 1, 5, 9, 13);
    quarterRound(work, 2, 6, 10, 14);
    quarterRound(work, 3, 7, 11, 15);
    quarterRound(work, 0, 5, 10, 15);
    quarterRound(work, 1, 6, 11, 12);
    quarterRound(work, 2, 7, 8, 13);
    quarterRound(work, 3, 4, 9, 14);
  }
  const out = new Uint8Array(64);
  const view = new DataView(out.buffer);
  for (let i = 0; i < 16; i++) {
    view.setUint32(i * 4, (work[i] + init[i]) >>> 0, true);
  }
  return out;
}

function chacha20Xor(
  key: Uint8Array,
  initialCounter: number,
  nonce: Uint8Array,
  input: Uint8Array,
): Uint8Array {
  const out = new Uint8Array(input.length);
  for (let offset = 0, blockIdx = 0; offset < input.length; offset += 64, blockIdx++) {
    const stream = chacha20Block(key, (initialCounter + blockIdx) >>> 0, nonce);
    const take = Math.min(64, input.length - offset);
    for (let i = 0; i < take; i++) {
      out[offset + i] = input[offset + i] ^ stream[i];
    }
  }
  return out;
}

const POLY1305_P = (1n << 130n) - 5n;
const POLY1305_MASK128 = (1n << 128n) - 1n;

function leBytesToBigInt(bytes: Uint8Array): bigint {
  let out = 0n;
  for (let i = bytes.length - 1; i >= 0; i--) {
    out = (out << 8n) | BigInt(bytes[i]);
  }
  return out;
}

function poly1305Mac(key32: Uint8Array, msg: Uint8Array): Uint8Array {
  const rBytes = key32.subarray(0, 16).slice();
  rBytes[3] &= 15;
  rBytes[7] &= 15;
  rBytes[11] &= 15;
  rBytes[15] &= 15;
  rBytes[4] &= 252;
  rBytes[8] &= 252;
  rBytes[12] &= 252;
  const r = leBytesToBigInt(rBytes);
  const s = leBytesToBigInt(key32.subarray(16, 32));

  let acc = 0n;
  for (let offset = 0; offset < msg.length; offset += 16) {
    const chunk = msg.subarray(offset, Math.min(offset + 16, msg.length));
    const n = leBytesToBigInt(chunk) | (1n << BigInt(chunk.length * 8));
    acc = ((acc + n) * r) % POLY1305_P;
  }
  let tagBig = (acc + s) & POLY1305_MASK128;
  const tag = new Uint8Array(16);
  for (let i = 0; i < 16; i++) {
    tag[i] = Number(tagBig & 0xffn);
    tagBig >>= 8n;
  }
  return tag;
}

function buildPoly1305Input(aad: Uint8Array, ciphertext: Uint8Array): Uint8Array {
  const aadPad = (16 - (aad.length % 16)) % 16;
  const ctPad = (16 - (ciphertext.length % 16)) % 16;
  const lens = new Uint8Array(16);
  const view = new DataView(lens.buffer);
  view.setUint32(0, aad.length >>> 0, true);
  view.setUint32(4, Math.floor(aad.length / 0x100000000) >>> 0, true);
  view.setUint32(8, ciphertext.length >>> 0, true);
  view.setUint32(12, Math.floor(ciphertext.length / 0x100000000) >>> 0, true);
  return concatBytes(
    aad,
    new Uint8Array(aadPad),
    ciphertext,
    new Uint8Array(ctPad),
    lens,
  );
}

function constantTimeEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

export function chacha20Poly1305Seal(
  key32: Uint8Array,
  nonce12: Uint8Array,
  aad: Uint8Array,
  plaintext: Uint8Array,
): Uint8Array {
  const polyKey = chacha20Block(key32, 0, nonce12).subarray(0, 32);
  const ciphertext = chacha20Xor(key32, 1, nonce12, plaintext);
  const tag = poly1305Mac(polyKey, buildPoly1305Input(aad, ciphertext));
  return concatBytes(ciphertext, tag);
}

export function chacha20Poly1305Open(
  key32: Uint8Array,
  nonce12: Uint8Array,
  aad: Uint8Array,
  ciphertextAndTag: Uint8Array,
): Uint8Array | null {
  if (ciphertextAndTag.length < TAG_LEN) return null;
  const ctLen = ciphertextAndTag.length - TAG_LEN;
  const ciphertext = ciphertextAndTag.subarray(0, ctLen);
  const tag = ciphertextAndTag.subarray(ctLen);
  const polyKey = chacha20Block(key32, 0, nonce12).subarray(0, 32);
  const expected = poly1305Mac(polyKey, buildPoly1305Input(aad, ciphertext));
  if (!constantTimeEqual(expected, tag)) return null;
  return chacha20Xor(key32, 1, nonce12, ciphertext);
}

function kekFingerprint(kek: Uint8Array, kindByte: number): Uint8Array {
  return hmacSha256(kek, concatBytes(FP_MESSAGE, new Uint8Array([kindByte]))).subarray(
    0,
    FINGERPRINT_LEN,
  );
}

function u16be(n: number): Uint8Array {
  return new Uint8Array([(n >>> 8) & 0xff, n & 0xff]);
}

function deriveBoxKey(
  kek: Uint8Array,
  kindByte: number,
  nonce: Uint8Array,
  ownerDigest: Uint8Array,
  sessionIdBytes: Uint8Array,
): Uint8Array {
  const info = concatBytes(
    HKDF_INFO_PREFIX,
    new Uint8Array([kindByte]),
    u16be(ownerDigest.length),
    ownerDigest,
    sessionIdBytes,
  );
  return hkdfSha256(kek, nonce, info, 32);
}

function buildAad(
  header: Uint8Array,
  ownerDigest: Uint8Array,
  sessionIdBytes: Uint8Array,
): Uint8Array {
  return concatBytes(AAD_PREFIX, header, u16be(ownerDigest.length), ownerDigest, sessionIdBytes);
}

export function validateSecretLabel(label: string): string | null {
  const trimmed = label.trim();
  if (!trimmed) return null;
  const bytes = encoder.encode(trimmed);
  if (bytes.length < 1 || bytes.length > 64) {
    throw Error("Secret label must be 1..=64 bytes");
  }
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    if (b < 0x20 || b === 0x7f || b === 0x5b || b === 0x5d || b === 0x28 || b === 0x29) {
      throw Error("Secret label cannot contain control characters or brackets");
    }
  }
  return trimmed;
}

export function parseSecretDestination(href: string): string | null {
  const match = SECRET_DESTINATION_PATTERN.exec(href.trim());
  return match ? match[1] : null;
}

function randomBytes(length: number): Uint8Array {
  const out = new Uint8Array(length);
  globalThis.crypto.getRandomValues(out);
  return out;
}

export function encodeSecretValueBytes(rawText: string): Uint8Array {
  const rawBytes = encoder.encode(rawText);
  if (rawBytes.length < 1 || rawBytes.length > MAX_VAULT_ENTRY_BYTES) {
    throw Error("Secret value must be 1..=8192 UTF-8 bytes");
  }
  return rawBytes;
}

function allocateDeterministicId(
  salt: Uint8Array,
  domain: Uint8Array,
  kindBytes: Uint8Array,
  payload: Uint8Array,
  byteLen: number,
  prefix: string,
  existing: Set<string> | undefined,
  errMsg: string,
): string {
  const sep = new Uint8Array([0]);
  for (let step = 0; step < 1024; step++) {
    const stepBytes =
      step === 0
        ? new Uint8Array(0)
        : new Uint8Array([
            (step >>> 24) & 0xff,
            (step >>> 16) & 0xff,
            (step >>> 8) & 0xff,
            step & 0xff,
          ]);
    const digest = hmacSha256(
      salt,
      concatBytes(domain, kindBytes, sep, payload, stepBytes),
    );
    const candidate = `${prefix}${bytesToHex(digest.subarray(0, byteLen))}`;
    if (!existing?.has(candidate)) {
      return candidate;
    }
  }
  throw Error(errMsg);
}

export function createClientSecretEntry(options: {
  label?: string;
  rawText: string;
  salt?: Uint8Array;
  existingSurrogates?: Set<string>;
  existingSlotIds?: Set<string>;
}): VaultCipherEntry {
  const rawBytes = encodeSecretValueBytes(options.rawText);
  const label = options.label !== undefined ? validateSecretLabel(options.label) ?? undefined : undefined;
  const salt = options.salt && options.salt.length === SALT_LEN ? options.salt : randomBytes(SALT_LEN);
  const kind = "sec";
  const kindBytes = encoder.encode(kind);

  const slotId = allocateDeterministicId(
    salt,
    SLOT_ID_DOMAIN,
    kindBytes,
    rawBytes,
    8,
    `mc_${kind}_`,
    options.existingSlotIds,
    "Unable to allocate unique secret slot ID",
  );
  const surrogate = allocateDeterministicId(
    salt,
    SURROGATE_DOMAIN,
    kindBytes,
    encoder.encode(slotId),
    4,
    `mc_vault_${kind}_`,
    options.existingSurrogates,
    "Unable to allocate unique secret surrogate",
  );

  return {
    slot_id: slotId,
    kind,
    origin: "client",
    surrogate,
    ...(label ? { label } : {}),
    raw_bytes: Array.from(rawBytes),
  };
}

export function sealVaultDeltaBox(options: {
  entries: VaultCipherEntry[];
  salt?: Uint8Array;
  callerKeyHex: string;
  ownerId: string;
  sessionId: string;
}): string {
  const kek = parseNonZeroKek(options.callerKeyHex);
  if (!kek) {
    throw Error("Invalid caller composite vault key");
  }
  if (options.entries.length === 0 || options.entries.length > MAX_VAULT_ENTRIES) {
    throw Error("Vault delta entry count out of bounds");
  }
  const salt = options.salt && options.salt.length === SALT_LEN ? options.salt : randomBytes(SALT_LEN);
  const nonce = randomBytes(NONCE_LEN);
  const ownerDigest = sha256BytesSync(encoder.encode(options.ownerId));
  const sessionIdBytes = encoder.encode(options.sessionId);
  const fp = kekFingerprint(kek, KEK_KIND_CALLER);

  const header = concatBytes(
    BOX_MAGIC,
    new Uint8Array([KEK_KIND_CALLER]),
    fp,
    u16be(options.entries.length),
    nonce,
  );
  const payloadJson = encoder.encode(
    JSON.stringify({
      v: 1,
      salt: Array.from(salt),
      entries: options.entries,
    }),
  );
  const boxKey = deriveBoxKey(kek, KEK_KIND_CALLER, nonce, ownerDigest, sessionIdBytes);
  const aad = buildAad(header, ownerDigest, sessionIdBytes);
  const sealed = chacha20Poly1305Seal(boxKey, nonce, aad, payloadJson);
  const wire = concatBytes(header, sealed);
  return base64UrlEncode(wire);
}

export function openVaultCipherBox(options: {
  sealedVaultB64: string;
  callerKeyHex: string;
  ownerId: string;
  sessionId: string;
}): OpenVaultBoxResult {
  const empty = (status: VaultUnlockStatus): OpenVaultBoxResult => ({
    status,
    salt: null,
    entries: [],
    bySurrogate: new Map(),
    bySlotId: new Map(),
  });
  if (!options.sealedVaultB64) return empty("unlocked");
  if (options.sealedVaultB64.length > MAX_VAULT_BOX_B64_BYTES) {
    return empty("scope_or_integrity_mismatch");
  }
  const raw = base64UrlDecode(options.sealedVaultB64);
  if (!raw || raw.length < HEADER_LEN + TAG_LEN) {
    return empty("scope_or_integrity_mismatch");
  }
  for (let i = 0; i < 4; i++) {
    if (raw[i] !== BOX_MAGIC[i]) return empty("scope_or_integrity_mismatch");
  }
  const kekKind = raw[4];
  if (kekKind === KEK_KIND_PROCESS) return empty("expired_process_incarnation");
  if (kekKind !== KEK_KIND_CALLER) return empty("scope_or_integrity_mismatch");

  const kek = parseNonZeroKek(options.callerKeyHex);
  if (!kek) {
    return empty("awaiting_caller_key");
  }
  const boxFp = raw.subarray(5, 5 + FINGERPRINT_LEN);
  const expectedFp = kekFingerprint(kek, KEK_KIND_CALLER);
  if (!constantTimeEqual(boxFp, expectedFp)) {
    return empty("caller_key_mismatch");
  }
  const countOffset = 5 + FINGERPRINT_LEN;
  const entryCount = (raw[countOffset] << 8) | raw[countOffset + 1];
  if (entryCount > MAX_VAULT_ENTRIES) {
    return empty("scope_or_integrity_mismatch");
  }
  const nonceOffset = countOffset + 2;
  const nonce = raw.subarray(nonceOffset, nonceOffset + NONCE_LEN);
  const header = raw.subarray(0, HEADER_LEN);
  const ciphertext = raw.subarray(HEADER_LEN);

  const ownerDigest = sha256BytesSync(encoder.encode(options.ownerId));
  const sessionIdBytes = encoder.encode(options.sessionId);
  const boxKey = deriveBoxKey(kek, KEK_KIND_CALLER, nonce, ownerDigest, sessionIdBytes);
  const aad = buildAad(header, ownerDigest, sessionIdBytes);
  const plaintext = chacha20Poly1305Open(boxKey, nonce, aad, ciphertext);
  if (!plaintext) return empty("scope_or_integrity_mismatch");

  let parsed: { v?: unknown; salt?: unknown; entries?: unknown };
  try {
    parsed = JSON.parse(decoder.decode(plaintext));
  } catch {
    return empty("scope_or_integrity_mismatch");
  }
  if (
    parsed.v !== 1 ||
    !Array.isArray(parsed.salt) ||
    parsed.salt.length !== SALT_LEN ||
    !Array.isArray(parsed.entries) ||
    parsed.entries.length !== entryCount
  ) {
    return empty("scope_or_integrity_mismatch");
  }
  const salt = Uint8Array.from(parsed.salt as number[]);
  const entries: DecryptedVaultEntry[] = [];
  const bySurrogate = new Map<string, DecryptedVaultEntry>();
  const bySlotId = new Map<string, DecryptedVaultEntry>();
  for (const item of parsed.entries as VaultCipherEntry[]) {
    if (
      !item ||
      typeof item.slot_id !== "string" ||
      typeof item.kind !== "string" ||
      typeof item.surrogate !== "string" ||
      !Array.isArray(item.raw_bytes)
    ) {
      return empty("scope_or_integrity_mismatch");
    }
    const rawBytes = Uint8Array.from(item.raw_bytes);
    const entry: DecryptedVaultEntry = {
      slotId: item.slot_id,
      kind: item.kind,
      origin:
        item.origin === "client" || item.origin === "agent"
          ? item.origin
          : "vault",
      surrogate: item.surrogate,
      label: typeof item.label === "string" ? item.label : undefined,
      rawBytes,
      rawText: decoder.decode(rawBytes),
    };
    entries.push(entry);
    bySurrogate.set(entry.surrogate, entry);
    bySlotId.set(entry.slotId, entry);
  }
  return { status: "unlocked", salt, entries, bySurrogate, bySlotId };
}
