/**
 * Pure atomic composer token helpers for inline `@` Secret Var placeholders
 * (`⟦@...⟧`). Lives under `src/client/` so both `src/state/` and `src/features/`
 * share one authority without cross-layer or circular imports.
 */
import { listSecretMentionOptions, type SecretMentionOption } from "./session-vault";

const COMPOSER_SECRET_TOKEN_OPEN = "⟦@";
const COMPOSER_SECRET_TOKEN_CLOSE = "⟧";
const COMPOSER_SECRET_TOKEN_RE = /⟦@([^⟦⟧\r\n]{1,120})⟧/g;

interface AtMentionMatch {
  start: number;
  end: number;
  query: string;
}

export interface ComposerSecretTokenSpan {
  start: number;
  end: number;
  raw: string;
  inner: string;
  surrogate: string;
  label?: string;
  pending: boolean;
}

type AtomicKeyDownResult =
  | { handled: false }
  | { handled: true; nextText?: string; nextStart: number; nextEnd: number };

/**
 * Detect an active `@<query>` mention at `caret`.
 * Rule 1B-variant: triggers at any caret position except immediately after `"`
 * (so typing `"@"` stays silent) or immediately after `⟦` (inside an existing pill).
 */
export function detectAtMention(
  value: string,
  caret: number | null,
): AtMentionMatch | null {
  if (caret == null || caret < 1) return null;
  const before = value.slice(0, caret);
  const match = /@([^\s@"⟦⟧]*)$/.exec(before);
  if (!match) return null;
  const start = match.index;
  if (start > 0 && (before[start - 1] === '"' || before[start - 1] === "⟦")) {
    return null;
  }
  return { start, end: caret, query: match[1] };
}

/**
 * Format a compact atomic composer token that maps bijectively back to `surrogate`.
 * Labeled secrets include `#<4hex>` (or `#<8hex>` if another secret collides on
 * both label and 4-hex suffix) so adding a duplicate label later never re-binds
 * an earlier token in the draft.
 */
export function formatComposerSecretToken(
  surrogate: string,
  label: string | undefined,
  existingOptions: readonly SecretMentionOption[],
): string {
  const shortId = surrogate.startsWith("mc_vault_")
    ? surrogate.slice("mc_vault_".length)
    : surrogate;
  const hex8 = surrogate.slice(-8);
  const hex4 = surrogate.slice(-4);
  const cleanLabel = label?.trim();
  if (cleanLabel) {
    const collidesHex4 = existingOptions.some(
      (opt) =>
        opt.surrogate !== surrogate &&
        opt.label?.trim() === cleanLabel &&
        opt.surrogate.endsWith(hex4),
    );
    const suffix = collidesHex4 ? hex8 : hex4;
    return `${COMPOSER_SECRET_TOKEN_OPEN}${cleanLabel}#${suffix}${COMPOSER_SECRET_TOKEN_CLOSE}`;
  }
  return `${COMPOSER_SECRET_TOKEN_OPEN}${shortId}${COMPOSER_SECRET_TOKEN_CLOSE}`;
}

function resolveComposerSecretInner(
  inner: string,
  options: readonly SecretMentionOption[],
): SecretMentionOption | undefined {
  // 1. Exact short or full vault surrogate (`sec_94526a58` or `mc_vault_sec_94526a58`).
  if (/^(?:mc_vault_)?[a-z0-9]{1,8}_[0-9a-f]{8}$/.test(inner)) {
    const target = inner.startsWith("mc_vault_") ? inner : `mc_vault_${inner}`;
    const exact = options.find((opt) => opt.surrogate === target);
    if (exact) return exact;
  }
  // 2. Disambiguated label (`API_TOKEN#6a58` or `API_TOKEN#94526a58`).
  const hashIdx = inner.lastIndexOf("#");
  if (hashIdx > 0) {
    const suffix = inner.slice(hashIdx + 1);
    if (/^[0-9a-f]{4}$/.test(suffix) || /^[0-9a-f]{8}$/.test(suffix)) {
      const baseLabel = inner.slice(0, hashIdx);
      const hits = options.filter(
        (opt) => opt.label?.trim() === baseLabel && opt.surrogate.endsWith(suffix),
      );
      if (hits.length === 1) return hits[0];
      if (hits.length > 1) return undefined;
    }
  }
  // 3. Bare label only when uniquely unambiguous (never silently re-bind duplicates).
  const matches = options.filter((opt) => opt.label?.trim() === inner);
  return matches.length === 1 ? matches[0] : undefined;
}

export function findComposerSecretTokens(
  text: string,
  options: readonly SecretMentionOption[],
): ComposerSecretTokenSpan[] {
  if (!text.includes(COMPOSER_SECRET_TOKEN_OPEN) || options.length === 0) {
    return [];
  }
  const spans: ComposerSecretTokenSpan[] = [];
  for (const match of text.matchAll(COMPOSER_SECRET_TOKEN_RE)) {
    const raw = match[0];
    const inner = match[1];
    const start = match.index ?? -1;
    if (start < 0) continue;
    const resolved = resolveComposerSecretInner(inner, options);
    if (!resolved) continue;
    spans.push({
      start,
      end: start + raw.length,
      raw,
      inner,
      surrogate: resolved.surrogate,
      label: resolved.label,
      pending: resolved.pending,
    });
  }
  return spans;
}

/**
 * Expand recognized `⟦@...⟧` atomic composer tokens to canonical Markdown
 * `[<label>](secret:<surrogate>)` links before budgeting/sending.
 * Unrecognized tokens and already-canonical links remain unchanged.
 */
export function expandComposerSecretTokens(
  text: string,
  ownerId: string | undefined,
  sessionId: string | null | undefined,
  allowDraftFallback = false,
): string {
  if (!text.includes(COMPOSER_SECRET_TOKEN_OPEN)) return text;
  const options = listSecretMentionOptions(ownerId, sessionId, allowDraftFallback);
  const tokens = findComposerSecretTokens(text, options);
  if (tokens.length === 0) return text;
  let out = "";
  let cursor = 0;
  for (const token of tokens) {
    out += text.slice(cursor, token.start);
    const display = token.label?.trim() || token.surrogate;
    out += `[${display}](secret:${token.surrogate})`;
    cursor = token.end;
  }
  out += text.slice(cursor);
  return out;
}

export function snapSelectionToSecretToken(
  selectionStart: number,
  selectionEnd: number,
  tokens: readonly ComposerSecretTokenSpan[],
): { start: number; end: number; token: ComposerSecretTokenSpan } | null {
  if (selectionStart !== selectionEnd) return null;
  for (const token of tokens) {
    if (token.start < selectionStart && selectionStart < token.end) {
      return { start: token.start, end: token.end, token };
    }
  }
  return null;
}

export function activeSecretTokenForSelection(
  selectionStart: number,
  selectionEnd: number,
  tokens: readonly ComposerSecretTokenSpan[],
): ComposerSecretTokenSpan | null {
  for (const token of tokens) {
    if (selectionStart === selectionEnd) {
      if (selectionStart > token.start && selectionStart < token.end) return token;
      if (selectionStart === token.end) return token;
    } else if (selectionStart === token.start && selectionEnd === token.end) {
      return token;
    }
  }
  return null;
}

export function applyAtomicTokenKeyDown(
  text: string,
  selectionStart: number,
  selectionEnd: number,
  key: string,
  shiftKey: boolean,
  tokens: readonly ComposerSecretTokenSpan[],
): AtomicKeyDownResult {
  if (tokens.length === 0) return { handled: false };
  const collapsed = selectionStart === selectionEnd;

  if (key === "Backspace" && collapsed) {
    for (const token of tokens) {
      if (selectionStart > token.start && selectionStart <= token.end) {
        const nextText = text.slice(0, token.start) + text.slice(token.end);
        return {
          handled: true,
          nextText,
          nextStart: token.start,
          nextEnd: token.start,
        };
      }
    }
  }

  if (key === "Delete" && collapsed) {
    for (const token of tokens) {
      if (selectionStart >= token.start && selectionStart < token.end) {
        const nextText = text.slice(0, token.start) + text.slice(token.end);
        return {
          handled: true,
          nextText,
          nextStart: token.start,
          nextEnd: token.start,
        };
      }
    }
  }

  if (key === "ArrowLeft" && !shiftKey) {
    if (collapsed) {
      for (const token of tokens) {
        if (selectionStart > token.start && selectionStart <= token.end) {
          return {
            handled: true,
            nextStart: token.start,
            nextEnd: token.start,
          };
        }
      }
    } else {
      for (const token of tokens) {
        if (selectionStart === token.start && selectionEnd === token.end) {
          return {
            handled: true,
            nextStart: token.start,
            nextEnd: token.start,
          };
        }
      }
    }
  }

  if (key === "ArrowRight" && !shiftKey) {
    if (collapsed) {
      for (const token of tokens) {
        if (selectionStart >= token.start && selectionStart < token.end) {
          return {
            handled: true,
            nextStart: token.end,
            nextEnd: token.end,
          };
        }
      }
    } else {
      for (const token of tokens) {
        if (selectionStart === token.start && selectionEnd === token.end) {
          return {
            handled: true,
            nextStart: token.end,
            nextEnd: token.end,
          };
        }
      }
    }
  }

  return { handled: false };
}
