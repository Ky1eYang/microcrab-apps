import { readWispConfig, type WispConfig } from "./wisp-config";
import type { WispEpoxyHandle } from "./wisp-http";

const MAX_OPEN_SOCKETS = 16;
const MAX_IO_CHUNK = 1024 * 1024;

export interface WispTcpOpenRequest {
  host: string;
  port: number;
  tls?: boolean;
  servername?: string;
  insecure?: boolean;
  timeoutMs?: number;
}

interface OpenSocket {
  handle: number;
  controller: AbortController;
  reader: ReadableStreamDefaultReader<Uint8Array>;
  writer: WritableStreamDefaultWriter<Uint8Array>;
  dispose: () => void;
  pending: Uint8Array[];
  pendingBytes: number;
  inFlightRead: Promise<void> | null;
  readError: unknown | null;
  eof: boolean;
  closed: boolean;
  closing?: Promise<void>;
}

function formatEndpointUrl(host: string, port: number, tls: boolean): string {
  const cleanHost = host.trim();
  if (!cleanHost || /[\s\0/@?#]/.test(cleanHost)) {
    throw Error("Invalid TCP destination host");
  }
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw Error("Invalid TCP destination port");
  }
  const bracketed =
    cleanHost.includes(":") && !cleanHost.startsWith("[")
      ? `[${cleanHost}]`
      : cleanHost;
  return `${tls ? "https" : "http"}://${bracketed}:${port}/`;
}

function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number | undefined,
  onTimeout: () => void,
): Promise<T> {
  if (timeoutMs === undefined || !Number.isFinite(timeoutMs) || timeoutMs <= 0) {
    return promise;
  }
  const limitMs = Math.min(timeoutMs, 300_000);
  let timer: ReturnType<typeof setTimeout> | undefined;
  return Promise.race([
    promise.finally(() => {
      if (timer !== undefined) clearTimeout(timer);
    }),
    new Promise<T>((_, reject) => {
      timer = setTimeout(() => {
        onTimeout();
        reject(Object.assign(Error("Wisp TCP operation timed out"), { code: "timeout" }));
      }, limitMs);
    }),
  ]);
}

/**
 * Bounded per-invocation raw TCP/TLS tunnel manager over the configured Wisp proxy.
 * Every handle is torn down cleanly on closeAll(), error, abort, or Worker retirement.
 */
export class WispTcpSession {
  private sockets = new Map<number, OpenSocket>();
  private closingSockets = new Set<Promise<void>>();
  private pendingOpens = new Set<AbortController>();
  private nextHandle = 0;
  private closed = false;
  private onParentAbort: (() => void) | null = null;

  constructor(
    private readonly config: WispConfig,
    private readonly parentSignal?: AbortSignal,
  ) {
    if (parentSignal) {
      this.onParentAbort = () => {
        void this.closeAll();
      };
      if (parentSignal.aborted) {
        this.closed = true;
      } else {
        parentSignal.addEventListener("abort", this.onParentAbort, { once: true });
      }
    }
  }

  activeCount(): number {
    return this.sockets.size;
  }

  async open(request: WispTcpOpenRequest): Promise<{ handle: number }> {
    if (this.closed || this.parentSignal?.aborted) {
      throw Error("Wisp TCP session is closed");
    }
    if (this.sockets.size + this.pendingOpens.size >= MAX_OPEN_SOCKETS) {
      throw Error(`Wisp TCP socket limit reached (${MAX_OPEN_SOCKETS})`);
    }
    const tls = Boolean(request.tls);
    const servername = request.servername?.trim();
    if (tls && servername && servername.toLowerCase() !== request.host.trim().toLowerCase()) {
      throw Error(
        "Wisp TLS does not support dialing a host different from TLS server_hostname",
      );
    }
    const url = formatEndpointUrl(request.host, request.port, tls);
    const controller = new AbortController();
    this.pendingOpens.add(controller);
    const onAbort = () => controller.abort(this.parentSignal?.reason);

    let epoxy: WispEpoxyHandle | undefined;
    try {
      this.parentSignal?.addEventListener("abort", onAbort, { once: true });
      if (this.closed || this.parentSignal?.aborted) {
        throw Error("Wisp TCP session is closed");
      }
      const { openWispEpoxyClient } = await import("./wisp-http");
      epoxy = await openWispEpoxyClient(this.config, controller.signal, {
        disableCertificateValidation: request.insecure === true,
        redirectLimit: 0,
      });
      const streamPromise = tls
        ? epoxy.client.connect_tls(url)
        : epoxy.client.connect_tcp(url);
      const stream = await withTimeout(streamPromise, request.timeoutMs, () => {
        controller.abort(Error("Wisp TCP connect timed out"));
      });
      if (this.closed || this.parentSignal?.aborted) {
        void stream.read.cancel().catch(() => {});
        void stream.write.abort().catch(() => {});
        epoxy.dispose();
        throw Error("Wisp TCP session closed during connect");
      }
      const handle = ++this.nextHandle;
      this.sockets.set(handle, {
        handle,
        controller,
        reader: stream.read.getReader(),
        writer: stream.write.getWriter(),
        dispose: epoxy.dispose,
        pending: [],
        pendingBytes: 0,
        inFlightRead: null,
        readError: null,
        eof: false,
        closed: false,
      });
      return { handle };
    } catch (error) {
      epoxy?.dispose();
      if ((error as { code?: string })?.code === "timeout") {
        throw error;
      }
      throw epoxy ? epoxy.failure(error) : error;
    } finally {
      this.pendingOpens.delete(controller);
      this.parentSignal?.removeEventListener("abort", onAbort);
    }
  }

  async write(handle: number, data: Uint8Array): Promise<{ written: number }> {
    const entry = this.sockets.get(handle);
    if (!entry || entry.closed) throw Error("Wisp TCP socket is closed");
    if (!(data instanceof Uint8Array)) throw Error("Wisp TCP write requires Uint8Array");
    if (data.byteLength > MAX_IO_CHUNK) {
      throw Error(`Wisp TCP write exceeds ${MAX_IO_CHUNK} bytes`);
    }
    if (data.byteLength === 0) return { written: 0 };
    await entry.writer.write(data);
    return { written: data.byteLength };
  }

  peekReadable(handle: number): { readable: boolean } {
    const entry = this.sockets.get(handle);
    if (!entry || entry.closed || entry.eof || entry.pendingBytes > 0) {
      return { readable: true };
    }
    void this.ensureInFlightRead(entry);
    return { readable: entry.readError !== null };
  }

  async shutdownWrite(handle: number): Promise<void> {
    const entry = this.sockets.get(handle);
    if (!entry || entry.closed) return;
    await entry.writer.close().catch(() => {});
  }

  private ensureInFlightRead(entry: OpenSocket): Promise<void> | null {
    if (entry.inFlightRead || entry.eof || entry.closed) {
      return entry.inFlightRead;
    }
    const readPromise = entry.reader
      .read()
      .then(
        (result) => {
          if (result.done || !result.value) {
            entry.eof = true;
            return;
          }
          const chunk =
            result.value instanceof Uint8Array
              ? result.value
              : new Uint8Array(result.value);
          if (chunk.byteLength > 0) {
            entry.pending.push(chunk);
            entry.pendingBytes += chunk.byteLength;
          }
        },
        (error) => {
          if (!entry.closed) entry.readError = error;
          else entry.eof = true;
        },
      )
      .finally(() => {
        if (entry.inFlightRead === readPromise) {
          entry.inFlightRead = null;
        }
      });
    entry.inFlightRead = readPromise;
    return readPromise;
  }

  async read(
    handle: number,
    maxBytes: number,
    timeoutMs?: number,
  ): Promise<{ data: Uint8Array; eof: boolean }> {
    const entry = this.sockets.get(handle);
    if (!entry || entry.closed) {
      return { data: new Uint8Array(), eof: true };
    }
    const limit = Math.min(
      Math.max(1, Number.isInteger(maxBytes) ? maxBytes : 65536),
      MAX_IO_CHUNK,
    );
    if (entry.pendingBytes > 0) {
      return { data: this.drainPending(entry, limit), eof: false };
    }
    if (entry.readError !== null) {
      const err = entry.readError;
      entry.readError = null;
      throw err;
    }
    if (entry.eof) {
      return { data: new Uint8Array(), eof: true };
    }
    if (timeoutMs === 0) {
      void this.ensureInFlightRead(entry);
      throw Object.assign(Error("Wisp TCP socket would block"), { code: "again" });
    }
    while (
      entry.pendingBytes === 0 &&
      !entry.eof &&
      !entry.closed &&
      entry.readError === null
    ) {
      const p = this.ensureInFlightRead(entry);
      if (!p) break;
      let timedOut = false;
      await withTimeout(p, timeoutMs, () => {
        timedOut = true;
      }).catch((error) => {
        if (timedOut) throw error;
        if (entry.closed) return;
        throw error;
      });
    }
    if (entry.pendingBytes > 0) {
      return { data: this.drainPending(entry, limit), eof: false };
    }
    if (entry.readError !== null) {
      const err = entry.readError;
      entry.readError = null;
      throw err;
    }
    return { data: new Uint8Array(), eof: true };
  }

  private drainPending(entry: OpenSocket, limit: number): Uint8Array {
    const take = Math.min(entry.pendingBytes, limit);
    const out = new Uint8Array(take);
    let offset = 0;
    while (offset < take && entry.pending.length > 0) {
      const head = entry.pending[0];
      const need = take - offset;
      if (head.byteLength <= need) {
        out.set(head, offset);
        offset += head.byteLength;
        entry.pending.shift();
      } else {
        out.set(head.subarray(0, need), offset);
        entry.pending[0] = head.subarray(need);
        offset += need;
      }
    }
    entry.pendingBytes -= offset;
    return out;
  }

  async close(handle: number): Promise<void> {
    const entry = this.sockets.get(handle);
    if (!entry) return;
    if (entry.closing) return entry.closing;
    entry.closed = true;
    this.sockets.delete(handle);
    const closing = (async () => {
      entry.controller.abort();
      await Promise.allSettled([
        entry.reader.cancel().catch(() => {}),
        entry.writer.abort().catch(() => {}),
      ]);
      entry.dispose();
    })();
    entry.closing = closing;
    this.closingSockets.add(closing);
    try {
      await closing;
    } finally {
      this.closingSockets.delete(closing);
    }
  }

  async closeAll(): Promise<void> {
    this.closed = true;
    if (this.parentSignal && this.onParentAbort) {
      this.parentSignal.removeEventListener("abort", this.onParentAbort);
      this.onParentAbort = null;
    }
    for (const controller of this.pendingOpens) {
      controller.abort(Error("Wisp TCP session closed"));
    }
    const handles = [...this.sockets.keys()];
    await Promise.allSettled([
      ...handles.map((handle) => this.close(handle)),
      ...this.closingSockets,
    ]);
  }
}

export function createWispTcpSession(signal?: AbortSignal): WispTcpSession | null {
  try {
    const config = readWispConfig();
    if (!config) return null;
    return new WispTcpSession(config, signal);
  } catch {
    return null;
  }
}
