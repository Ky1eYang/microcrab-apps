import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  activeSecretTokenForSelection,
  applyAtomicTokenKeyDown,
  detectAtMention,
  expandComposerSecretTokens,
  findComposerSecretTokens,
  formatComposerSecretToken,
  snapSelectionToSecretToken,
} from "../src/client/composer-secret-tokens.ts";
import {
  clearAllSessionVaults,
  listSecretMentionOptions,
  registerPendingSecret,
} from "../src/client/session-vault.ts";

describe("composer @ mentions and atomic secret tokens", () => {
  it("triggers @ anywhere except immediately after double-quote or pill open", () => {
    assert.deepEqual(detectAtMention("@", 1), { start: 0, end: 1, query: "" });
    assert.deepEqual(detectAtMention("对比密钥@", 5), {
      start: 4,
      end: 5,
      query: "",
    });
    assert.deepEqual(detectAtMention("检查@api", 6), {
      start: 2,
      end: 6,
      query: "api",
    });
    assert.deepEqual(detectAtMention("hello @tok", 10), {
      start: 6,
      end: 10,
      query: "tok",
    });
    assert.deepEqual(detectAtMention("key=@db", 7), {
      start: 4,
      end: 7,
      query: "db",
    });
    assert.deepEqual(detectAtMention("foo@bar", 7), {
      start: 3,
      end: 7,
      query: "bar",
    });

    // Rule 1B-variant: silent immediately after ASCII double quote `"` or `⟦`.
    assert.equal(detectAtMention('"@', 2), null);
    assert.equal(detectAtMention('"@foo', 5), null);
    assert.equal(detectAtMention('say "@"', 6), null);
    assert.equal(detectAtMention("⟦@API_TOKEN", 11), null);
    assert.equal(detectAtMention("⟦@API_TOKEN⟧", 12), null);
    // Allowed again after whitespace following a quoted "@".
    assert.deepEqual(detectAtMention('"@" @x', 6), {
      start: 4,
      end: 6,
      query: "x",
    });
  });

  it("formats collision-safe atomic tokens and expands only recognized tokens", () => {
    clearAllSessionVaults();
    const first = registerPendingSecret({
      ownerId: "owner-1",
      sessionId: "sess-1",
      label: "API_TOKEN",
      rawText: "secret-one-value",
    });
    const second = registerPendingSecret({
      ownerId: "owner-1",
      sessionId: "sess-1",
      label: "API_TOKEN",
      rawText: "secret-two-value",
    });
    const unlabeled = registerPendingSecret({
      ownerId: "owner-1",
      sessionId: "sess-1",
      rawText: "secret-three-value",
    });
    const opts = listSecretMentionOptions("owner-1", "sess-1");

    const t1 = formatComposerSecretToken(first.surrogate, first.label, opts);
    const t2 = formatComposerSecretToken(second.surrogate, second.label, opts);
    const t3 = formatComposerSecretToken(
      unlabeled.surrogate,
      unlabeled.label,
      opts,
    );
    assert.equal(t1, `⟦@API_TOKEN#${first.surrogate.slice(-4)}⟧`);
    assert.equal(t2, `⟦@API_TOKEN#${second.surrogate.slice(-4)}⟧`);
    assert.equal(t3, `⟦@${unlabeled.surrogate.slice("mc_vault_".length)}⟧`);

    const collided = formatComposerSecretToken("mc_vault_sec_1111abcd", "API_TOKEN", [
      {
        surrogate: "mc_vault_sec_1111abcd",
        label: "API_TOKEN",
        kind: "sec",
        rawBytes: 16,
        pending: true,
      },
      {
        surrogate: "mc_vault_sec_2222abcd",
        label: "API_TOKEN",
        kind: "sec",
        rawBytes: 16,
        pending: true,
      },
    ]);
    assert.equal(collided, "⟦@API_TOKEN#1111abcd⟧");

    // Bare duplicate label must NOT silently re-bind to a pending secret.
    assert.equal(findComposerSecretTokens("⟦@API_TOKEN⟧", opts).length, 0);
    // Bare unique label still resolves cleanly for convenience.
    const cjk = registerPendingSecret({
      ownerId: "owner-1",
      sessionId: "sess-1",
      label: "生产密钥",
      rawText: "secret-cjk-value",
    });
    const spaced = registerPendingSecret({
      ownerId: "owner-1",
      sessionId: "sess-1",
      label: "API Key",
      rawText: "secret-spaced-value",
    });
    const allOpts = listSecretMentionOptions("owner-1", "sess-1");
    const tCjk = formatComposerSecretToken(cjk.surrogate, cjk.label, allOpts);
    const tSpaced = formatComposerSecretToken(
      spaced.surrogate,
      spaced.label,
      allOpts,
    );
    assert.equal(tCjk, `⟦@生产密钥#${cjk.surrogate.slice(-4)}⟧`);
    assert.equal(tSpaced, `⟦@API Key#${spaced.surrogate.slice(-4)}⟧`);

    const draft = `Compare ${t1} vs ${t2}, ${t3}, ${tCjk}, ${tSpaced}, keep ⟦@UNKNOWN⟧ and [Raw](secret:mc_vault_key_deadbeef)`;
    const expanded = expandComposerSecretTokens(draft, "owner-1", "sess-1");
    assert.equal(
      expanded,
      `Compare [API_TOKEN](secret:${first.surrogate}) vs [API_TOKEN](secret:${second.surrogate}), [${unlabeled.surrogate}](secret:${unlabeled.surrogate}), [生产密钥](secret:${cjk.surrogate}), [API Key](secret:${spaced.surrogate}), keep ⟦@UNKNOWN⟧ and [Raw](secret:mc_vault_key_deadbeef)`,
    );
    // Ensure a bare duplicate token in draft is never silently rewritten to wrong secret.
    assert.equal(
      expandComposerSecretTokens("⟦@API_TOKEN⟧", "owner-1", "sess-1"),
      "⟦@API_TOKEN⟧",
    );
    clearAllSessionVaults();
  });

  it("enforces atomic selection snapping, backspace, delete, and arrow stepping", () => {
    clearAllSessionVaults();
    const s = registerPendingSecret({
      ownerId: "owner-1",
      sessionId: "sess-1",
      label: "DB_PASSWORD",
      rawText: "pw-atomic-test",
    });
    const opts = listSecretMentionOptions("owner-1", "sess-1");
    const tokenText = formatComposerSecretToken(s.surrogate, s.label, opts);
    const draft = `hi ${tokenText} ok`;
    const tokens = findComposerSecretTokens(draft, opts);
    assert.equal(tokens.length, 1);
    const tok = tokens[0];
    assert.equal(tok.start, 3);
    assert.equal(tok.end, 3 + tokenText.length);

    // Click inside snaps to full token.
    const snapped = snapSelectionToSecretToken(tok.start + 4, tok.start + 4, tokens);
    assert.deepEqual(
      snapped && { start: snapped.start, end: snapped.end },
      { start: tok.start, end: tok.end },
    );
    assert.equal(activeSecretTokenForSelection(tok.start, tok.end, tokens)?.surrogate, s.surrogate);
    assert.equal(activeSecretTokenForSelection(tok.end, tok.end, tokens)?.surrogate, s.surrogate);
    assert.equal(activeSecretTokenForSelection(0, 0, tokens), null);

    // Backspace at token.end deletes entire token in one keystroke.
    const bs = applyAtomicTokenKeyDown(draft, tok.end, tok.end, "Backspace", false, tokens);
    assert.deepEqual(bs, {
      handled: true,
      nextText: "hi  ok",
      nextStart: tok.start,
      nextEnd: tok.start,
    });

    // Delete at token.start deletes entire token in one keystroke.
    const del = applyAtomicTokenKeyDown(draft, tok.start, tok.start, "Delete", false, tokens);
    assert.deepEqual(del, {
      handled: true,
      nextText: "hi  ok",
      nextStart: tok.start,
      nextEnd: tok.start,
    });

    // ArrowLeft/ArrowRight jump cleanly across the token.
    assert.deepEqual(
      applyAtomicTokenKeyDown(draft, tok.end, tok.end, "ArrowLeft", false, tokens),
      { handled: true, nextStart: tok.start, nextEnd: tok.start },
    );
    assert.deepEqual(
      applyAtomicTokenKeyDown(draft, tok.start, tok.start, "ArrowRight", false, tokens),
      { handled: true, nextStart: tok.end, nextEnd: tok.end },
    );
    assert.deepEqual(
      applyAtomicTokenKeyDown(draft, 0, 0, "ArrowRight", false, tokens),
      { handled: false },
    );
    clearAllSessionVaults();
  });
});
