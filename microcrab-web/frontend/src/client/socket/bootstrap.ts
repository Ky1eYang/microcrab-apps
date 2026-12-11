import { coherentHistoryRange } from "../loaded-messages";
import type { NativeSnapshot } from "../types";

const digest = /^[a-f0-9]{64}$/;
const cursor = /^[a-f0-9]{64}\.[1-9][0-9]*\.[a-f0-9]{64}$/;

function nonnegative(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function optionalCursor(value: unknown): value is number | null {
  return value === null || nonnegative(value);
}

interface Window {
  lineage: string | null;
  start: number | null;
  end: number | null;
  previous: number | null;
}

/** Verified semantic prefix of one authorized initial window. New sockets own
 * their own wire sequence and may only re-use the prefix the server confirms. */
export class BootstrapBuffer {
  private nextBatch = 0;
  private nextCursor?: string;
  private snapshot: Record<string, unknown> = {};
  private pending: Record<string, unknown> = {};
  private parents = new WeakSet<object>();
  private arrays = new WeakSet<unknown[]>();
  private messageIds = new Set<string>();

  private constructor(
    readonly barrier: string,
    private readonly generation: string,
    readonly sessionId: string,
    private readonly window: Window,
  ) {}

  get cursor() {
    return this.nextCursor;
  }

  get lineage() {
    return this.window.lineage ?? undefined;
  }

  static start(frame: Record<string, any>, sessionId: string, previous?: BootstrapBuffer) {
    if (
      frame.stage !== "start" || frame.v !== 1 || frame.session_id !== sessionId ||
      typeof frame.subscription_id !== "string" || !frame.subscription_id ||
      typeof frame.generation !== "string" || !frame.generation ||
      !nonnegative(frame.sequence) || typeof frame.barrier !== "string" || !digest.test(frame.barrier) ||
      !nonnegative(frame.next_batch) ||
      !(frame.lineage === null || (typeof frame.lineage === "string" && frame.lineage)) ||
      !optionalCursor(frame.start_cursor) || !optionalCursor(frame.end_cursor) ||
      !optionalCursor(frame.previous) || !["fresh", "reset"].includes(frame.resume?.mode)
    ) return;
    const window: Window = {
      lineage: frame.lineage,
      start: frame.start_cursor,
      end: frame.end_cursor,
      previous: frame.previous,
    };
    if (window.lineage === null
      ? window.start !== null || window.end !== null || window.previous !== null
      : window.start === null || window.end === null || window.end < window.start ||
        window.end - window.start > 64 || window.previous !== (window.start || null)) return;
    if (frame.next_batch === 0) return new BootstrapBuffer(frame.barrier, frame.generation, sessionId, window);
    if (
      previous?.cursor && previous.sessionId === sessionId && previous.generation === frame.generation &&
      previous.barrier === frame.barrier && previous.nextBatch === frame.next_batch &&
      previous.window.lineage === window.lineage && previous.window.start === window.start &&
      previous.window.end === window.end && previous.window.previous === window.previous
    ) return previous;
  }

  apply(frame: Record<string, any>) {
    const piece = frame.piece;
    if (
      frame.stage !== "batch" || frame.barrier !== this.barrier || frame.index !== this.nextBatch ||
      typeof frame.cursor !== "string" || !cursor.test(frame.cursor) ||
      !frame.cursor.startsWith(`${this.barrier}.${this.nextBatch + 1}.`) ||
      !piece || !["snapshot", "pending"].includes(piece.section) ||
      !Array.isArray(piece.path) || !piece.path.length || piece.path.length > 2 ||
      piece.path.some((key: unknown) => typeof key !== "string") || !Object.hasOwn(piece, "value")
    ) return false;
    const path = piece.path as string[];
    const root = piece.section === "snapshot" ? this.snapshot : this.pending;
    let target = root;
    let newParent = false;
    if (path.length === 2) {
      const prefix = path[0];
      newParent = !Object.hasOwn(root, prefix);
      if (newParent) target = {};
      else {
        const parent = root[prefix];
        if (!parent || typeof parent !== "object" || !this.parents.has(parent)) return false;
        target = parent as Record<string, unknown>;
      }
    }
    const field = path[path.length - 1];
    const exists = Object.hasOwn(target, field);
    if (Object.hasOwn(piece, "offset")) {
      const { offset, value } = piece;
      if (!nonnegative(offset) || !Array.isArray(value) || !value.length || value.length > 64) return false;
      const array = exists ? target[field] : [];
      if (!Array.isArray(array) || array.length !== offset || (exists && !this.arrays.has(array))) return false;
      if (root === this.snapshot && path.length === 1 && field === "messages") {
        const ids = new Set(value.map((row) => row?.id));
        if (ids.size !== value.length || [...ids].some((id) => !id || typeof id !== "string" || this.messageIds.has(id)) ||
          this.window.start === null || this.window.end === null || offset + value.length > this.window.end - this.window.start) return false;
        for (const id of ids) this.messageIds.add(id);
      }
      array.push(...value);
      if (!exists) {
        this.arrays.add(array);
        this.define(target, field, array);
      }
    } else {
      if (exists || (root === this.snapshot && path.length === 1 && field === "messages" &&
        (!Array.isArray(piece.value) || piece.value.length !== 0))) return false;
      this.define(target, field, piece.value);
    }
    if (newParent) {
      this.parents.add(target);
      this.define(root, path[0], target);
    }
    this.nextCursor = frame.cursor;
    this.nextBatch++;
    return true;
  }

  finish(frame: Record<string, any>) {
    if (
      frame.stage !== "ready" || frame.barrier !== this.barrier || frame.next_batch !== this.nextBatch ||
      !optionalCursor(frame.permission_server_now_ms) ||
      !Object.hasOwn(this.pending, "permissions") || !Object.hasOwn(this.pending, "round_limits")
    ) return;
    const snapshot = this.snapshot as unknown as NativeSnapshot;
    if (!Array.isArray(snapshot.messages)) return;
    const { lineage, start, end, previous } = this.window;
    const ids = new Set(snapshot.messages.map((row) => row?.id));
    if ([...ids].some((id) => !id || typeof id !== "string") || ids.size !== snapshot.messages.length ||
      (snapshot.next_cursor ?? null) !== previous ||
      (lineage === null ? snapshot.messages.length !== 0 || snapshot.history_view != null :
        !coherentHistoryRange(snapshot) || snapshot.history_view?.lineage !== lineage ||
        snapshot.history_view?.start_cursor !== start || snapshot.history_view?.end_cursor !== end)) return;
    const { permissions } = this.pending;
    if (frame.permission_server_now_ms !== null) {
      if (!permissions || typeof permissions !== "object" || Array.isArray(permissions)) return;
      this.pending.permissions = { ...permissions, server_now_ms: frame.permission_server_now_ms };
    }
    return { snapshot, pending: this.pending };
  }

  private define(target: Record<string, unknown>, key: string, value: unknown) {
    Object.defineProperty(target, key, { value, enumerable: true, writable: true, configurable: true });
  }
}
