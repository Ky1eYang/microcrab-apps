import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { bytesToHex } from "../src/client/crypto.ts";
import {
  clearLocalVaultSeedsForScope,
  getOrCreateCallerVaultKeyHex,
} from "../src/client/vault-key.ts";
import {
  BARE_SECRET_TOKEN_PATTERN,
  chacha20Poly1305Open,
  chacha20Poly1305Seal,
  createClientSecretEntry,
  hexToBytes,
  openVaultCipherBox,
  parseSecretDestination,
  sealVaultDeltaBox,
  validateSecretLabel,
} from "../src/client/vault-cipher-box.ts";
import {
  buildSealedVaultDeltaForText,
  clearAllSessionVaults,
  getSessionVaultStatus,
  listSecretMentionOptions,
  promoteDraftPendingSecrets,
  registerPendingSecret,
  resolveSecretToken,
  syncSessionVaultFromWire,
  updatePendingSecret,
} from "../src/client/session-vault.ts";

describe("vault-cipher-box pure-TS MCV1 codec", () => {
  it("derives a stable 64-hex non-zero caller key scoped by apiBase and owner (even without crypto.subtle)", async () => {
    const originalCrypto = globalThis.crypto;
    const stubCrypto = {
      getRandomValues: (arr: Uint8Array) => originalCrypto.getRandomValues(arr),
      randomUUID: () => originalCrypto.randomUUID(),
      // Deliberately omit `subtle` to simulate non-secure LAN HTTP origin.
      subtle: undefined,
    } as unknown as Crypto;
    Object.defineProperty(globalThis, "crypto", {
      value: stubCrypto,
      configurable: true,
    });
    try {
      const baseA = "http://192.168.1.10:4096/";
      const baseB = "http://192.168.1.11:4096/";

      const key1 = await getOrCreateCallerVaultKeyHex(baseA, "alice");
      const key2 = await getOrCreateCallerVaultKeyHex(baseA, "alice");
      assert.match(key1, /^[0-9a-f]{64}$/);
      assert.notEqual(key1, "0".repeat(64));
      assert.equal(key1, key2);

      const keyBob = await getOrCreateCallerVaultKeyHex(baseA, "bob");
      const keyBaseB = await getOrCreateCallerVaultKeyHex(baseB, "alice");
      assert.notEqual(keyBob, key1);
      assert.notEqual(keyBaseB, key1);

      await clearLocalVaultSeedsForScope(baseA, "alice");
      const keyAliceAfterClear = await getOrCreateCallerVaultKeyHex(baseA, "alice");
      const keyBobAfterClear = await getOrCreateCallerVaultKeyHex(baseA, "bob");
      assert.notEqual(keyAliceAfterClear, key1);
      assert.equal(keyBobAfterClear, keyBob);

      await clearLocalVaultSeedsForScope(baseA);
      await clearLocalVaultSeedsForScope(baseB);
    } finally {
      Object.defineProperty(globalThis, "crypto", {
        value: originalCrypto,
        configurable: true,
      });
    }
  });

  it("matches RFC 8439 section 2.8.2 ChaCha20-Poly1305 AEAD vector", () => {
    const key = hexToBytes(
      "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f",
    )!;
    const nonce = hexToBytes("070000004041424344454647")!;
    const aad = hexToBytes("50515253c0c1c2c3c4c5c6c7")!;
    const plaintext = new TextEncoder().encode(
      "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.",
    );
    const expectedCt =
      "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116";
    const expectedTag = "1ae10b594f09e26a7e902ecbd0600691";

    const sealed = chacha20Poly1305Seal(key, nonce, aad, plaintext);
    assert.equal(bytesToHex(sealed), expectedCt + expectedTag);

    const opened = chacha20Poly1305Open(key, nonce, aad, sealed);
    assert.notEqual(opened, null);
    assert.equal(bytesToHex(opened!), bytesToHex(plaintext));

    const tampered = sealed.slice();
    tampered[tampered.length - 1] ^= 1;
    assert.equal(chacha20Poly1305Open(key, nonce, aad, tampered), null);
  });

  it("seals and opens MCV1 delta box and enforces key/scope/integrity checks", () => {
    const keyHex = "55".repeat(32);
    const wrongKeyHex = "66".repeat(32);
    const entry = createClientSecretEntry({
      label: "GEMINI_API_KEY",
      rawText: "AIzaSyTestExampleSecretValue123456",
    });
    assert.match(entry.surrogate, /^mc_vault_sec_[0-9a-f]{8}$/);
    const sealed = sealVaultDeltaBox({
      entries: [entry],
      callerKeyHex: keyHex,
      ownerId: "owner-1",
      sessionId: "sess-1",
    });

    const ok = openVaultCipherBox({
      sealedVaultB64: sealed,
      callerKeyHex: keyHex,
      ownerId: "owner-1",
      sessionId: "sess-1",
    });
    assert.equal(ok.status, "unlocked");
    assert.equal(
      ok.bySurrogate.get(entry.surrogate)?.rawText,
      "AIzaSyTestExampleSecretValue123456",
    );
    assert.equal(ok.bySlotId.get(entry.slot_id)?.label, "GEMINI_API_KEY");

    assert.equal(
      openVaultCipherBox({
        sealedVaultB64: sealed,
        callerKeyHex: wrongKeyHex,
        ownerId: "owner-1",
        sessionId: "sess-1",
      }).status,
      "caller_key_mismatch",
    );

    assert.equal(
      openVaultCipherBox({
        sealedVaultB64: sealed,
        callerKeyHex: keyHex,
        ownerId: "owner-2",
        sessionId: "sess-1",
      }).status,
      "scope_or_integrity_mismatch",
    );

    assert.equal(
      openVaultCipherBox({
        sealedVaultB64: sealed,
        callerKeyHex: keyHex,
        ownerId: "owner-1",
        sessionId: "sess-2",
      }).status,
      "scope_or_integrity_mismatch",
    );
  });

  it("rejects process-incarnation MCV1 boxes without crashing", () => {
    const entry = createClientSecretEntry({
      rawText: "process-incarnation-test-secret",
    });
    const sealed = sealVaultDeltaBox({
      entries: [entry],
      callerKeyHex: "11".repeat(32),
      ownerId: "owner-1",
      sessionId: "sess-1",
    });
    // Rewrite header byte 4 (kek_kind) from 0x02 (caller) to 0x01 (process).
    const raw = Buffer.from(
      sealed.replace(/-/g, "+").replace(/_/g, "/") +
        "=".repeat((4 - (sealed.length % 4)) % 4),
      "base64",
    );
    raw[4] = 0x01;
    const processB64 = raw
      .toString("base64")
      .replace(/\+/g, "-")
      .replace(/\//g, "_")
      .replace(/=+$/g, "");
    assert.equal(
      openVaultCipherBox({
        sealedVaultB64: processB64,
        callerKeyHex: "11".repeat(32),
        ownerId: "owner-1",
        sessionId: "sess-1",
      }).status,
      "expired_process_incarnation",
    );
  });

  it("validates secret labels and secret: destinations without colliding", () => {
    assert.equal(validateSecretLabel("  API_KEY  "), "API_KEY");
    assert.equal(validateSecretLabel("   "), null);
    assert.throws(() => validateSecretLabel("bad[label]"));
    assert.throws(() => validateSecretLabel("bad(label)"));
    assert.throws(() => validateSecretLabel("a".repeat(65)));

    assert.equal(
      parseSecretDestination("secret:mc_vault_sec_0123abcd"),
      "mc_vault_sec_0123abcd",
    );
    assert.equal(
      parseSecretDestination("  secret://mc_vault_key_deadbeef  "),
      "mc_vault_key_deadbeef",
    );
    assert.equal(
      parseSecretDestination("secret:{{secret:mc_sec_0123456789abcdef}}"),
      "{{secret:mc_sec_0123456789abcdef}}",
    );
    assert.equal(parseSecretDestination("ref:ref_0123456789abcdef"), null);
    assert.equal(
      parseSecretDestination("https://example.com/secret:mc_vault_key_deadbeef"),
      null,
    );

    const hits = Array.from(
      "Use mc_vault_sec_0123abcd and {{secret:mc_sec_0123456789abcdef}}".matchAll(
        new RegExp(BARE_SECRET_TOKEN_PATTERN.source, "g"),
      ),
      (m) => m[0],
    );
    assert.deepEqual(hits, [
      "mc_vault_sec_0123abcd",
      "{{secret:mc_sec_0123456789abcdef}}",
    ]);
  });

  it("scopes pending @ secrets per session and never scans raw plaintext automatically", async () => {
    clearAllSessionVaults();
    const staged = registerPendingSecret({
      ownerId: "owner-a",
      sessionId: "sess-a",
      label: "DB_PASS",
      rawText: "super-secret-db-password-999",
    });

    assert.ok(
      listSecretMentionOptions("owner-a", "sess-a")
        .map((o) => o.surrogate)
        .includes(staged.surrogate),
    );
    assert.deepEqual(listSecretMentionOptions("owner-a", "sess-b"), []);
    assert.equal(
      resolveSecretToken(staged.surrogate, "owner-a", "sess-b").canReveal,
      false,
    );
    assert.equal(
      resolveSecretToken(staged.surrogate, "owner-a", "sess-a").rawText,
      "super-secret-db-password-999",
    );

    const noDelta = await buildSealedVaultDeltaForText({
      apiBase: "http://127.0.0.1:4096",
      ownerId: "owner-a",
      sessionId: "sess-a",
      draftText: "sk-proj-fakeunregisteredrawtext1234567890",
    });
    assert.equal(noDelta, undefined);

    const delta = await buildSealedVaultDeltaForText({
      apiBase: "http://127.0.0.1:4096",
      ownerId: "owner-a",
      sessionId: "sess-a",
      draftText: `[DB_PASS](secret:${staged.surrogate})`,
    });
    assert.equal(typeof delta, "string");
    assert.ok(delta!.length > 32);

    const leaked = await buildSealedVaultDeltaForText({
      apiBase: "http://127.0.0.1:4096",
      ownerId: "owner-a",
      sessionId: "sess-b",
      draftText: `[DB_PASS](secret:${staged.surrogate})`,
    });
    assert.equal(leaked, undefined);
    clearAllSessionVaults();
  });

  it("promotes Home pre-creation draft secrets to the new session (2e00fb00 regression)", async () => {
    clearAllSessionVaults();
    const draft = registerPendingSecret({
      ownerId: "owner-home",
      sessionId: null,
      label: "API_TOKEN",
      rawText: "tok-home-new-session-secret-42",
    });
    assert.equal(listSecretMentionOptions("owner-home", "sess-new").length, 0);
    assert.equal(
      listSecretMentionOptions("owner-home", "sess-new", true).length,
      1,
    );

    promoteDraftPendingSecrets("owner-home", "sess-new");
    assert.equal(listSecretMentionOptions("owner-home", null).length, 0);
    assert.deepEqual(
      listSecretMentionOptions("owner-home", "sess-new").map((o) => o.surrogate),
      [draft.surrogate],
    );

    const delta = await buildSealedVaultDeltaForText({
      apiBase: "http://127.0.0.1:4096",
      ownerId: "owner-home",
      sessionId: "sess-new",
      draftText: `[API_TOKEN](secret:${draft.surrogate})`,
      allowDraftFallback: false,
    });
    assert.equal(typeof delta, "string");
    assert.ok(delta!.length > 32);

    // Updating label on a pending secret keeps surrogate stable; updating value updates rawText.
    const relabeled = updatePendingSecret({
      ownerId: "owner-home",
      sessionId: "sess-new",
      surrogate: draft.surrogate,
      label: "PRIMARY_TOKEN",
    });
    assert.equal(relabeled.surrogate, draft.surrogate);
    assert.equal(relabeled.label, "PRIMARY_TOKEN");
    assert.equal(
      resolveSecretToken(draft.surrogate, "owner-home", "sess-new").rawText,
      "tok-home-new-session-secret-42",
    );

    const revalued = updatePendingSecret({
      ownerId: "owner-home",
      sessionId: "sess-new",
      surrogate: draft.surrogate,
      label: "PRIMARY_TOKEN",
      rawText: "tok-home-updated-secret-99",
    });
    assert.equal(revalued.surrogate, draft.surrogate);
    assert.equal(
      resolveSecretToken(draft.surrogate, "owner-home", "sess-new").rawText,
      "tok-home-updated-secret-99",
    );

    // Verify status tracking and resolution for locked wire boxes.
    assert.equal(getSessionVaultStatus("owner-home", "sess-other"), "empty");
    syncSessionVaultFromWire({
      apiBase: "http://127.0.0.1:4096",
      ownerId: "owner-home",
      sessionId: "sess-other",
      vault: {
        status: "caller_key_mismatch",
        sealed_vault: null,
        surrogates: [
          {
            surrogate: "mc_vault_key_deadbeef",
            kind: "key",
            raw_bytes: 20,
            label: "FILE_KEY",
          },
        ],
      },
    });
    assert.equal(
      getSessionVaultStatus("owner-home", "sess-other"),
      "caller_key_mismatch",
    );
    const locked = resolveSecretToken(
      "mc_vault_key_deadbeef",
      "owner-home",
      "sess-other",
    );
    assert.equal(locked.canReveal, false);
    assert.equal(locked.label, "FILE_KEY");
    clearAllSessionVaults();
  });

  it("preserves origin 'agent' entries in MCV1 boxes for both bySlotId and bySurrogate lookups", () => {
    const keyHex = "77".repeat(32);
    const agentSecretRaw = "k9X2pQ7";
    const agentEntry = {
      slot_id: "SECRET_TXT",
      kind: "sec",
      origin: "agent" as const,
      surrogate: "mc_vault_sec_0123abcd",
      label: "SECRET_TXT",
      raw_bytes: Array.from(new TextEncoder().encode(agentSecretRaw)),
    };
    const sealed = sealVaultDeltaBox({
      entries: [agentEntry],
      callerKeyHex: keyHex,
      ownerId: "owner-1",
      sessionId: "sess-agent",
    });
    const opened = openVaultCipherBox({
      sealedVaultB64: sealed,
      callerKeyHex: keyHex,
      ownerId: "owner-1",
      sessionId: "sess-agent",
    });
    assert.equal(opened.status, "unlocked");
    assert.equal(opened.bySlotId.get("SECRET_TXT")?.origin, "agent");
    assert.equal(opened.bySlotId.get("SECRET_TXT")?.rawText, agentSecretRaw);
    assert.equal(opened.bySurrogate.get("mc_vault_sec_0123abcd")?.origin, "agent");
    assert.equal(opened.bySurrogate.get("mc_vault_sec_0123abcd")?.rawText, agentSecretRaw);
  });
});
