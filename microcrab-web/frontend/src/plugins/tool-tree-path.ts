import { assertJson } from "./schema";
import { LIMITS, type Json } from "./types";

const PLUGIN_ID_RE = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const encoder = new TextEncoder();
const fatalUtf8 = new TextDecoder("utf-8", { fatal: true });
const HEX_UPPER = "0123456789ABCDEF";
const MAX_PUBLIC_ERROR_UNITS = 4000;
const MAX_REQUEST_BYTES = 64 * 1024;
const MAX_CURSOR_BYTES = 4096;

export interface ParsedTreePath {
  canonical: string;
  isDirectory: boolean;
  pluginId: string | null;
  relativeSegments: string[];
}

export type ParsedTreeToolRequest =
  | {
      action: "list";
      path: ParsedTreePath;
      cursor?: string;
      limit: number;
    }
  | {
      action: "describe";
      path: ParsedTreePath;
    }
  | {
      action: "call";
      path: ParsedTreePath;
      arguments: Record<string, Json>;
    };

export type ToolTreePublicOutcome =
  | "not_dispatched"
  | "rejected"
  | "failed"
  | "succeeded"
  | "unknown";

export interface ToolTreePublicErrorPayload {
  code: string;
  path?: string;
  outcome: ToolTreePublicOutcome;
  cause: string;
  next_action?: string;
  detail?: string;
}

/** Clips a JS string to at most `maxUnits` UTF-16 code units without splitting a surrogate pair. */
export function clipUtf16Safe(text: string, maxUnits: number): string {
  if (maxUnits <= 0) return "";
  if (text.length <= maxUnits) return text;
  let end = maxUnits;
  const code = text.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) {
    end -= 1;
  }
  return text.slice(0, end);
}

/** Serializes a bounded structured error string that stays valid JSON within 4,000 UTF-16 code units. */
export function serializeToolTreeError(
  payload: ToolTreePublicErrorPayload,
): string {
  const build = (
    code: string,
    path: string | undefined,
    outcome: ToolTreePublicOutcome,
    cause: string,
    nextAction: string | undefined,
    detail: string | undefined,
  ): string => {
    const obj: Record<string, string> = { code };
    if (path !== undefined) obj.path = path;
    obj.outcome = outcome;
    obj.cause = cause;
    if (nextAction !== undefined) obj.next_action = nextAction;
    if (detail !== undefined && detail.length > 0) obj.detail = detail;
    return JSON.stringify(obj);
  };

  const full = build(
    payload.code,
    payload.path,
    payload.outcome,
    payload.cause,
    payload.next_action,
    payload.detail,
  );
  if (full.length <= MAX_PUBLIC_ERROR_UNITS) return full;

  if (payload.detail !== undefined && payload.detail.length > 0) {
    const withoutDetail = build(
      payload.code,
      payload.path,
      payload.outcome,
      payload.cause,
      payload.next_action,
      undefined,
    );
    if (withoutDetail.length <= MAX_PUBLIC_ERROR_UNITS) {
      let lo = 0;
      let hi = payload.detail.length;
      let best = withoutDetail;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const candidate = build(
          payload.code,
          payload.path,
          payload.outcome,
          payload.cause,
          payload.next_action,
          clipUtf16Safe(payload.detail, mid),
        );
        if (candidate.length <= MAX_PUBLIC_ERROR_UNITS) {
          best = candidate;
          lo = mid + 1;
        } else {
          hi = mid - 1;
        }
      }
      return best;
    }
  }

  // Fallback when even non-detail fields exceed 4,000 UTF-16 units.
  const code = clipUtf16Safe(payload.code, 128);
  const nextAction =
    payload.next_action !== undefined
      ? clipUtf16Safe(payload.next_action, 512)
      : undefined;
  let path =
    payload.path !== undefined ? clipUtf16Safe(payload.path, 512) : undefined;
  let cause = clipUtf16Safe(payload.cause, 2048);
  let out = build(code, path, payload.outcome, cause, nextAction, undefined);
  if (out.length <= MAX_PUBLIC_ERROR_UNITS) return out;

  // Binary search cause first, preserving code, outcome, path, and next_action.
  let lo = 0;
  let hi = cause.length;
  let best = build(code, path, payload.outcome, "", nextAction, undefined);
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const candidate = build(
      code,
      path,
      payload.outcome,
      clipUtf16Safe(cause, mid),
      nextAction,
      undefined,
    );
    if (candidate.length <= MAX_PUBLIC_ERROR_UNITS) {
      best = candidate;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  if (best.length <= MAX_PUBLIC_ERROR_UNITS) return best;

  // Last resort: drop path/next_action clipping as needed.
  cause = "";
  path = path !== undefined ? clipUtf16Safe(path, 256) : undefined;
  out = build(
    code,
    path,
    payload.outcome,
    cause,
    nextAction !== undefined ? clipUtf16Safe(nextAction, 256) : undefined,
    undefined,
  );
  return out.length <= MAX_PUBLIC_ERROR_UNITS
    ? out
    : JSON.stringify({ code: "error_truncated", outcome: payload.outcome, cause: "Error details exceeded output limit" });
}

export class ToolTreePublicError extends Error {
  readonly payload: ToolTreePublicErrorPayload;
  constructor(payload: ToolTreePublicErrorPayload) {
    super(serializeToolTreeError(payload));
    this.name = "ToolTreePublicError";
    this.payload = payload;
  }
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return (
    !!value &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    Object.getPrototypeOf(value) === Object.prototype
  );
}

function isUnreservedAscii(byte: number): boolean {
  return (
    (byte >= 0x41 && byte <= 0x5a) || // A-Z
    (byte >= 0x61 && byte <= 0x7a) || // a-z
    (byte >= 0x30 && byte <= 0x39) || // 0-9
    byte === 0x2d || // -
    byte === 0x2e || // .
    byte === 0x5f || // _
    byte === 0x7e // ~
  );
}

function isUpperHex(code: number): boolean {
  return (code >= 0x30 && code <= 0x39) || (code >= 0x41 && code <= 0x46);
}

function upperHexValue(code: number): number {
  return code <= 0x39 ? code - 0x30 : code - 0x41 + 10;
}

export function hasControlOrLoneSurrogate(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (
      code <= 0x1f ||
      code === 0x7f ||
      (code >= 0x80 && code <= 0x9f)
    ) {
      return true;
    }
    if (code >= 0xd800 && code <= 0xdbff) {
      if (i + 1 >= text.length) return true;
      const next = text.charCodeAt(i + 1);
      if (next < 0xdc00 || next > 0xdfff) return true;
      i++;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return true;
    }
  }
  return false;
}

export function encodeTreeSegment(segment: string): string {
  if (typeof segment !== "string" || segment.length === 0) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: "Path segment must be a nonempty string",
    });
  }
  if (hasControlOrLoneSurrogate(segment)) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: "Path segment contains control characters or invalid Unicode",
    });
  }
  const bytes = encoder.encode(segment);
  if (bytes.byteLength > LIMITS.toolTreeSegmentBytes) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: `Path segment exceeds ${LIMITS.toolTreeSegmentBytes} UTF-8 bytes`,
    });
  }
  if (segment === ".") return "%2E";
  if (segment === "..") return "%2E%2E";
  let out = "";
  for (const byte of bytes) {
    if (isUnreservedAscii(byte)) {
      out += String.fromCharCode(byte);
    } else {
      out += `%${HEX_UPPER[(byte >> 4) & 0xf]}${HEX_UPPER[byte & 0xf]}`;
    }
  }
  return out;
}

export function encodeTreePath(
  pluginId: string | null,
  relativeSegments: readonly string[],
  isDirectory: boolean,
): string {
  if (pluginId === null) {
    if (relativeSegments.length !== 0 || !isDirectory) {
      throw new ToolTreePublicError({
        code: "invalid_path",
        outcome: "not_dispatched",
        cause: "Root path must be '/'",
      });
    }
    return "/";
  }
  if (!PLUGIN_ID_RE.test(pluginId)) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: "Mount segment must be a valid plugin ID",
    });
  }
  if (relativeSegments.length > LIMITS.toolTreeDepth) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: `Relative path depth exceeds ${LIMITS.toolTreeDepth}`,
    });
  }
  const parts = [encodeTreeSegment(pluginId)];
  for (const seg of relativeSegments) parts.push(encodeTreeSegment(seg));
  const path = `/${parts.join("/")}${isDirectory ? "/" : ""}`;
  if (encoder.encode(path).byteLength > LIMITS.toolTreePathBytes) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: `Path exceeds ${LIMITS.toolTreePathBytes} UTF-8 bytes`,
    });
  }
  return path;
}

/**
 * Strictly parses a canonical absolute tool-tree path without using URL or
 * filesystem path resolution. Splits before decoding so `%2F` stays within its
 * segment and `%2E` / `%2E%2E` represent literal dot names canonically.
 */
export function parseAbsoluteTreePath(raw: string): ParsedTreePath {
  if (typeof raw !== "string" || raw.length === 0) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: "Path must be a nonempty canonical absolute string",
    });
  }
  if (encoder.encode(raw).byteLength > LIMITS.toolTreePathBytes) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      path: clipUtf16Safe(raw, 256),
      outcome: "not_dispatched",
      cause: `Path exceeds ${LIMITS.toolTreePathBytes} UTF-8 bytes`,
    });
  }
  if (hasControlOrLoneSurrogate(raw)) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: "Path contains control characters or invalid Unicode",
    });
  }
  if (!raw.startsWith("/")) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      path: raw,
      outcome: "not_dispatched",
      cause: "Path must be absolute and start with '/'",
    });
  }
  if (raw === "/") {
    return {
      canonical: "/",
      isDirectory: true,
      pluginId: null,
      relativeSegments: [],
    };
  }
  const isDirectory = raw.endsWith("/");
  const body = isDirectory ? raw.slice(1, -1) : raw.slice(1);
  if (body.length === 0) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      path: raw,
      outcome: "not_dispatched",
      cause: "Path contains empty segments",
    });
  }
  const rawSegments = body.split("/");
  if (rawSegments.length - 1 > LIMITS.toolTreeDepth) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      path: raw,
      outcome: "not_dispatched",
      cause: `Relative path depth exceeds ${LIMITS.toolTreeDepth}`,
    });
  }
  const decodedSegments: string[] = [];
  for (const rawSeg of rawSegments) {
    if (rawSeg.length === 0) {
      throw new ToolTreePublicError({
        code: "invalid_path",
        path: raw,
        outcome: "not_dispatched",
        cause: "Path contains an empty interior segment",
      });
    }
    const bytes: number[] = [];
    for (let i = 0; i < rawSeg.length; i++) {
      const code = rawSeg.charCodeAt(i);
      if (code === 0x25) {
        if (i + 2 >= rawSeg.length) {
          throw new ToolTreePublicError({
            code: "invalid_path",
            path: raw,
            outcome: "not_dispatched",
            cause: "Path contains a truncated percent escape",
          });
        }
        const hi = rawSeg.charCodeAt(i + 1);
        const lo = rawSeg.charCodeAt(i + 2);
        if (!isUpperHex(hi) || !isUpperHex(lo)) {
          throw new ToolTreePublicError({
            code: "invalid_path",
            path: raw,
            outcome: "not_dispatched",
            cause: "Percent escapes must use two uppercase hexadecimal digits",
          });
        }
        bytes.push((upperHexValue(hi) << 4) | upperHexValue(lo));
        i += 2;
      } else if (code <= 0x7f && isUnreservedAscii(code)) {
        bytes.push(code);
      } else {
        throw new ToolTreePublicError({
          code: "invalid_path",
          path: raw,
          outcome: "not_dispatched",
          cause:
            "Path segment contains noncanonical or unencoded characters; use uppercase percent encoding",
        });
      }
    }
    if (bytes.length > LIMITS.toolTreeSegmentBytes) {
      throw new ToolTreePublicError({
        code: "invalid_path",
        path: raw,
        outcome: "not_dispatched",
        cause: `Path segment exceeds ${LIMITS.toolTreeSegmentBytes} UTF-8 bytes`,
      });
    }
    let decoded: string;
    try {
      decoded = fatalUtf8.decode(Uint8Array.from(bytes));
    } catch {
      throw new ToolTreePublicError({
        code: "invalid_path",
        path: raw,
        outcome: "not_dispatched",
        cause: "Path segment contains invalid UTF-8 bytes",
      });
    }
    if (decoded.length === 0 || hasControlOrLoneSurrogate(decoded)) {
      throw new ToolTreePublicError({
        code: "invalid_path",
        path: raw,
        outcome: "not_dispatched",
        cause: "Decoded path segment is empty or contains control characters",
      });
    }
    // Canonical round-trip check rejects raw `.`/`..`, over-encoded unreserved
    // bytes, and any noncanonical escape spelling while allowing `%2E`, `%2E%2E`, `%2F`.
    if (encodeTreeSegment(decoded) !== rawSeg) {
      throw new ToolTreePublicError({
        code: "invalid_path",
        path: raw,
        outcome: "not_dispatched",
        cause:
          "Path segment is not canonically encoded (use %2E for '.' and %2E%2E for '..', and leave ASCII unreserved bytes literal)",
      });
    }
    decodedSegments.push(decoded);
  }
  const pluginId = decodedSegments[0];
  if (!PLUGIN_ID_RE.test(pluginId)) {
    throw new ToolTreePublicError({
      code: "invalid_path",
      path: raw,
      outcome: "not_dispatched",
      cause: "First path segment must be an exact plugin ID",
    });
  }
  return {
    canonical: raw,
    isDirectory,
    pluginId,
    relativeSegments: decodedSegments.slice(1),
  };
}

const ALLOWED_KEYS = new Set(["action", "path", "cursor", "limit", "arguments"]);

export function parseTreeToolRequest(value: unknown): ParsedTreeToolRequest {
  if (!isPlainObject(value)) {
    throw new ToolTreePublicError({
      code: "invalid_request",
      outcome: "not_dispatched",
      cause: "Plugin request must be a plain JSON object",
    });
  }
  try {
    assertJson(value);
  } catch (error) {
    throw new ToolTreePublicError({
      code: "invalid_request",
      outcome: "not_dispatched",
      cause: error instanceof Error ? error.message : "Request is not valid JSON",
    });
  }
  const encoded = JSON.stringify(value);
  if (encoder.encode(encoded).byteLength > MAX_REQUEST_BYTES) {
    throw new ToolTreePublicError({
      code: "invalid_request",
      outcome: "not_dispatched",
      cause: "Plugin request exceeds 64 KiB",
    });
  }
  for (const key of Object.keys(value)) {
    if (!ALLOWED_KEYS.has(key)) {
      throw new ToolTreePublicError({
        code: "invalid_request",
        outcome: "not_dispatched",
        cause: `Unsupported field '${key}'. Only action, path, cursor, limit, and arguments are allowed`,
        next_action: "Remove unsupported fields and use canonical paths only.",
      });
    }
    if (value[key] === null) {
      throw new ToolTreePublicError({
        code: "invalid_request",
        outcome: "not_dispatched",
        cause: `Top-level field '${key}' cannot be null; omit unused optional fields`,
      });
    }
  }
  const action = value.action;
  if (action !== "list" && action !== "describe" && action !== "call") {
    throw new ToolTreePublicError({
      code: "invalid_request",
      outcome: "not_dispatched",
      cause: "Required action must be 'list', 'describe', or 'call'",
    });
  }
  if (typeof value.path !== "string") {
    throw new ToolTreePublicError({
      code: "invalid_path",
      outcome: "not_dispatched",
      cause: "Required path must be a canonical absolute string",
    });
  }
  const path = parseAbsoluteTreePath(value.path);

  if (action === "list") {
    if (value.arguments !== undefined) {
      throw new ToolTreePublicError({
        code: "invalid_request",
        path: path.canonical,
        outcome: "not_dispatched",
        cause: "Action 'list' does not accept 'arguments'",
      });
    }
    if (!path.isDirectory) {
      throw new ToolTreePublicError({
        code: "kind_mismatch",
        path: path.canonical,
        outcome: "not_dispatched",
        cause: "Directory paths for 'list' must end with '/'",
        next_action: "Append '/' to list a directory or use 'describe'/'call' for a tool leaf.",
      });
    }
    let cursor: string | undefined;
    if (value.cursor !== undefined) {
      if (
        typeof value.cursor !== "string" ||
        value.cursor.length === 0 ||
        encoder.encode(value.cursor).byteLength > MAX_CURSOR_BYTES
      ) {
        throw new ToolTreePublicError({
          code: "invalid_request",
          path: path.canonical,
          outcome: "not_dispatched",
          cause: "Cursor must be a nonempty string of at most 4096 UTF-8 bytes",
        });
      }
      cursor = value.cursor;
    }
    let limit = 20;
    if (value.limit !== undefined) {
      if (
        typeof value.limit !== "number" ||
        !Number.isSafeInteger(value.limit) ||
        value.limit < 1 ||
        value.limit > 32
      ) {
        throw new ToolTreePublicError({
          code: "invalid_request",
          path: path.canonical,
          outcome: "not_dispatched",
          cause: "Limit must be an integer between 1 and 32",
        });
      }
      limit = value.limit;
    }
    return {
      action: "list",
      path,
      ...(cursor !== undefined ? { cursor } : {}),
      limit,
    };
  }

  if (value.cursor !== undefined || value.limit !== undefined) {
    throw new ToolTreePublicError({
      code: "invalid_request",
      path: path.canonical,
      outcome: "not_dispatched",
      cause: `Action '${action}' does not accept 'cursor' or 'limit'`,
    });
  }
  if (path.isDirectory || path.pluginId === null || path.relativeSegments.length === 0) {
    throw new ToolTreePublicError({
      code: "kind_mismatch",
      path: path.canonical,
      outcome: "not_dispatched",
      cause: `Action '${action}' requires a tool leaf path without a trailing '/'`,
      next_action: "Use 'list' for directories or copy an exact tool leaf path.",
    });
  }

  if (action === "describe") {
    if (value.arguments !== undefined) {
      throw new ToolTreePublicError({
        code: "invalid_request",
        path: path.canonical,
        outcome: "not_dispatched",
        cause: "Action 'describe' does not accept 'arguments'",
      });
    }
    return { action: "describe", path };
  }

  if (!isPlainObject(value.arguments)) {
    throw new ToolTreePublicError({
      code: "invalid_request",
      path: path.canonical,
      outcome: "not_dispatched",
      cause: "Action 'call' requires an 'arguments' object (use {} for no arguments)",
    });
  }
  return {
    action: "call",
    path,
    arguments: value.arguments as Record<string, Json>,
  };
}
