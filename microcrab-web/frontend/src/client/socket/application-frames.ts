import { parseFrame, type DecodedFrame } from "./codec";

export const DEFAULT_APPLICATION_FRAME_BYTES = 1024 * 1024;
export const HOST_TEXT_FRAME_BYTES = 128 * 1024 + 4096;

export function advertisedFrameBytes(value: number | undefined) {
  return value !== undefined && Number.isSafeInteger(value) && value >= 1024
    ? value
    : undefined;
}

type ReadFrame =
  | { kind: "part" }
  | { kind: "frame"; frame: Record<string, any>; textBytes: number }
  | ({ kind: "error" } & Omit<Extract<DecodedFrame, { ok: false }>, "ok">);

/** One reader per socket. Only the complete logical object reaches its owner. */
export class ApplicationFrameReader {
  private parts: string[] = [];
  private lastPartAt = -Infinity;

  constructor(private readonly allowHostText = false) {}

  reset() {
    this.parts = [];
    this.lastPartAt = -Infinity;
  }

  responseDeadline(timeout: number, expired: () => void) {
    const check = () => {
      const remaining = this.lastPartAt + timeout - performance.now();
      if (remaining > 0) timer = setTimeout(check, remaining);
      else expired();
    };
    let timer = setTimeout(check, timeout);
    return () => clearTimeout(timer);
  }

  push(data: unknown, limit = DEFAULT_APPLICATION_FRAME_BYTES): ReadFrame {
    if (typeof data !== "string")
      return this.fail("Expected a JSON text WebSocket frame", 4009);
    const largest = this.allowHostText ? Math.max(limit, HOST_TEXT_FRAME_BYTES) : limit;
    if (data.length > largest)
      return this.fail("WebSocket frame exceeds the byte budget", 4009);
    const bytes = encoder.encode(data).byteLength;
    if (bytes > largest)
      return this.fail("WebSocket frame exceeds the byte budget", 4009);
    const decoded = parseFrame(data);
    if (!decoded.ok) return this.fail(decoded.reason, decoded.closeCode);
    const { frame } = decoded;
    const hostText = this.allowHostText && frame.lane === "conversation_host";
    if (bytes > (hostText ? HOST_TEXT_FRAME_BYTES : limit))
      return this.fail("WebSocket frame exceeds the byte budget", 4009);
    if (frame.type !== "wire.part") {
      if (this.parts.length) return this.fail("Unfinished application fragment sequence");
      return { kind: "frame", frame, textBytes: data.length * 2 };
    }
    if (
      frame.v !== 2 || Object.keys(frame).length !== 5 ||
      !Number.isSafeInteger(frame.index) || frame.index !== this.parts.length ||
      typeof frame.last !== "boolean" || typeof frame.text !== "string" || !frame.text
    )
      return this.fail("Invalid application fragment envelope or index");

    this.parts.push(frame.text);
    if (!frame.last) {
      this.lastPartAt = performance.now();
      return { kind: "part" };
    }
    const text = this.parts.join("");
    this.reset();
    const logical = parseFrame(text);
    if (!logical.ok) return this.fail(logical.reason, logical.closeCode);
    if (logical.frame.type === "wire.part" || logical.frame.lane === "conversation_host")
      return this.fail("Expected an application envelope inside the fragments");
    return { kind: "frame", frame: logical.frame, textBytes: text.length * 2 };
  }

  private fail(reason: string, closeCode: 4002 | 4009 = 4002): ReadFrame {
    this.reset();
    return { kind: "error", reason, closeCode };
  }
}

const encoder = new TextEncoder();

function encodePart(index: number, last: boolean, text: string) {
  return JSON.stringify({ v: 2, type: "wire.part", index, last, text });
}

// JSON.stringify escapes these code points before the envelope reaches UTF-8.
function escapedBytes(point: number) {
  if (point < 0x20) return [8, 9, 10, 12, 13].includes(point) ? 2 : 6;
  if (point === 34 || point === 92) return 2;
  if (point < 0x80) return 1;
  if (point < 0x800) return 2;
  if (point >= 0xd800 && point <= 0xdfff) return 6;
  return point < 0x10000 ? 3 : 4;
}

export function fitsFrame(text: string, limit: number) {
  return text.length <= limit && encoder.encode(text).byteLength <= limit;
}

/** Serialize one physical envelope at a time. Never split a surrogate pair. */
export function* applicationFrames(text: string, limit: number): Generator<string> {
  if (fitsFrame(text, limit)) {
    yield text;
    return;
  }
  let end = 0;
  for (let index = 0; end < text.length; index++) {
    const start = end;
    // false occupies one byte more than true. Reserve it for nonfinal parts.
    let available = limit - encodePart(index, false, "").length;
    while (end < text.length) {
      const point = text.codePointAt(end)!;
      const bytes = escapedBytes(point);
      if (available < bytes) break;
      available -= bytes;
      end += point > 0xffff ? 2 : 1;
    }
    if (end === start) throw Error("Application frame budget cannot hold a fragment");
    yield encodePart(index, end === text.length, text.slice(start, end));
  }
}

interface Outbound {
  text: string;
  limit?: number;
  resolve: () => void;
  reject: (error: unknown) => void;
}

/** Sends one logical text message at a time, keeping the browser's native
 * send buffer bounded. Host text shares ordering and uses its own framing. */
export class ApplicationFrameWriter {
  private queue: Outbound[] = [];
  private pumping = false;
  private stopped = false;

  constructor(private readonly socket: WebSocket) {}

  send(text: string, limit?: number): Promise<void> {
    if (this.stopped || this.socket.readyState !== WebSocket.OPEN)
      return Promise.reject(Error("WebSocket is closed"));
    return new Promise((resolve, reject) => {
      this.queue.push({ text, limit, resolve, reject });
      void this.pump();
    });
  }

  stop(error: unknown = Error("WebSocket is closed")) {
    this.stopped = true;
    for (const item of this.queue.splice(0)) item.reject(error);
  }

  private async pump() {
    if (this.pumping) return;
    this.pumping = true;
    try {
      while (this.queue.length) {
        const item = this.queue[0];
        const frames = item.limit === undefined ? [item.text] : applicationFrames(item.text, item.limit);
        const highWater = Math.max(DEFAULT_APPLICATION_FRAME_BYTES, item.limit ?? 0);
        for (const frame of frames) {
          const bytes = encoder.encode(frame).byteLength;
          while (!this.stopped && this.socket.readyState === WebSocket.OPEN &&
            this.socket.bufferedAmount > 0 && this.socket.bufferedAmount + bytes > highWater)
            await new Promise((resolve) => setTimeout(resolve, 10));
          if (this.stopped || this.socket.readyState !== WebSocket.OPEN)
            throw Error("WebSocket is closed");
          this.socket.send(frame);
        }
        this.queue.shift();
        item.resolve();
      }
    } catch (error) {
      this.stop(error);
      // A suffix from another request cannot finish a partially sent message.
      if (this.socket.readyState === WebSocket.OPEN) this.socket.close(4002);
    } finally {
      this.pumping = false;
    }
  }
}
