/**
 * Replaceable Client Transport Layer shared by microcrab-web and microcrab-desktop (Tauri 2).
 *
 * - On Web: delegates directly to native `window.fetch` and `new WebSocket`, zero behavior change.
 * - On Tauri 2 Desktop: routes remote HTTP and WebSocket traffic through Rust commands/channels
 *   so Bearer tokens, Origin headers, TLS pinning, Vault keys, and local-daemon stdio framing
 *   stay strictly inside the Rust host process.
 */

export interface TransportFetchInit extends RequestInit {
  serverId?: string;
}

export interface ClientTransport {
  readonly kind: "web" | "tauri";
  fetch(input: string | URL, init?: TransportFetchInit): Promise<Response>;
  openWebSocket(url: string | URL, protocols?: string | string[], serverId?: string): WebSocket;
}

interface TauriInternals {
  invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  transformCallback<T = unknown>(callback?: (response: T) => void, once?: boolean): number;
}

interface TauriHttpResponsePayload {
  status: number;
  headers: [string, string][];
  bodyBase64: string;
}

type TauriWsEvent =
  | { kind: "open"; protocol?: string }
  | { kind: "text"; data: string }
  | { kind: "binary"; dataBase64: string }
  | { kind: "error"; message: string }
  | { kind: "close"; code: number; reason: string; wasClean: boolean };

function getTauriInternals(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  if (
    candidate &&
    typeof candidate.invoke === "function" &&
    typeof candidate.transformCallback === "function"
  ) {
    return candidate;
  }
  return null;
}

export function isTauriDesktop(): boolean {
  return getTauriInternals() !== null;
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const chunk = bytes.subarray(i, i + chunkSize);
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

function base64ToBytes(b64: string): Uint8Array<ArrayBuffer> {
  if (!b64) return new Uint8Array(new ArrayBuffer(0));
  const binary = atob(b64);
  const buffer = new ArrayBuffer(binary.length);
  const bytes = new Uint8Array(buffer);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

async function encodeBodyBase64(body: BodyInit | null | undefined): Promise<string | null> {
  if (body == null) return null;
  if (typeof body === "string") {
    return bytesToBase64(new TextEncoder().encode(body));
  }
  if (body instanceof Uint8Array) {
    return bytesToBase64(body);
  }
  if (body instanceof ArrayBuffer) {
    return bytesToBase64(new Uint8Array(body));
  }
  if (ArrayBuffer.isView(body)) {
    return bytesToBase64(new Uint8Array(body.buffer, body.byteOffset, body.byteLength));
  }
  if (body instanceof URLSearchParams) {
    return bytesToBase64(new TextEncoder().encode(body.toString()));
  }
  if (body instanceof Blob) {
    return bytesToBase64(new Uint8Array(await body.arrayBuffer()));
  }
  throw new TypeError("Unsupported request body type for desktop transport");
}

function serializeHeaders(headersInit?: HeadersInit): [string, string][] {
  if (!headersInit) return [];
  const out: [string, string][] = [];
  const headers = new Headers(headersInit);
  headers.forEach((value, key) => {
    out.push([key, value]);
  });
  return out;
}

export interface DesktopTransportBinding {
  mode: "local_daemon" | "remote_server";
  /** Logical HTTP base used by the shared web UI. Local mode never connects to this address. */
  base: string;
  serverId: string | null;
}

// Identifier only: the Tauri transport maps every local API request to the stdio daemon.
export const DESKTOP_LOCAL_API_BASE = "http://127.0.0.1:4096/";
let desktopBinding: DesktopTransportBinding | null = null;

export function setDesktopTransportBinding(binding: DesktopTransportBinding | null): void {
  desktopBinding = binding;
}

export function getDesktopTransportBinding(): DesktopTransportBinding | null {
  return isTauriDesktop() ? desktopBinding : null;
}

function routedDesktopRequest(
  raw: string,
  serverId: string | undefined,
  websocket: boolean,
): { url: string; serverId?: string } {
  const binding = desktopBinding;
  if (!binding) return { url: raw, serverId };
  const page = typeof location !== "undefined" ? location.href : binding.base;
  const parsed = new URL(raw, page);
  const httpOrigin = (u: URL) =>
    u.protocol.replace(/^ws/, "http") + "//" + u.host;
  const targetBase = new URL(binding.base);
  const isPage =
    parsed.protocol === "tauri:" ||
    parsed.hostname === "tauri.localhost" ||
    (typeof location !== "undefined" && parsed.origin === location.origin);
  const apiPath = parsed.pathname === "/api" || parsed.pathname.startsWith("/api/");
  const sameTarget = httpOrigin(parsed) === httpOrigin(targetBase);
  if (!isPage && !sameTarget) {
    if (binding.mode === "local_daemon") {
      throw new Error("External API requests are not available in local desktop mode");
    }
    return { url: raw, serverId };
  }
  if (!apiPath) throw new Error("Only API requests can be sent through the desktop transport");
  const path = parsed.pathname + parsed.search;
  if (binding.mode === "local_daemon") {
    return { url: path, serverId: undefined };
  }
  const url = new URL(path, binding.base);
  if (websocket) url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  return { url: url.toString(), serverId: serverId ?? binding.serverId ?? undefined };
}

function isLocalAssetUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw, typeof location !== "undefined" ? location.href : "http://localhost");
    if (parsed.pathname === "/api" || parsed.pathname.startsWith("/api/")) return false;
  } catch {
    return false;
  }
  if (raw.startsWith("/plugins/") || raw.startsWith("./") || raw.startsWith("assets/")) {
    return true;
  }
  try {
    const parsed = new URL(raw, typeof location !== "undefined" ? location.href : "http://localhost");
    return (
      parsed.protocol === "tauri:" ||
      parsed.protocol === "asset:" ||
      parsed.hostname === "tauri.localhost"
    );
  } catch {
    return false;
  }
}

class WebClientTransport implements ClientTransport {
  readonly kind = "web" as const;

  fetch(input: string | URL, init?: TransportFetchInit): Promise<Response> {
    if (!init) return window.fetch(input);
    const { serverId: _serverId, ...rest } = init;
    return window.fetch(input, rest);
  }

  openWebSocket(url: string | URL, protocols?: string | string[]): WebSocket {
    return protocols !== undefined ? new WebSocket(url, protocols) : new WebSocket(url);
  }
}


/**
 * Tauri 2 delivers Channel messages to a raw transformCallback handler as
 * { message, index }, or { end: true, index } when the channel closes.
 * Large messages arrive the same way after an internal fetch, where message
 * may be a parsed object, a JSON string, or an ArrayBuffer. Bare events are
 * accepted as well for compatibility.
 */
function unwrapChannelEnvelope(
  raw: unknown,
): { event: TauriWsEvent | null; index?: number; end?: boolean } | null {
  const value = decodeChannelValue(raw);
  if (value === null || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  if (typeof record.index === "number" && ("message" in record || "end" in record)) {
    if (record.end === true) return { event: null, index: record.index, end: true };
    const inner = decodeChannelValue(record.message);
    const event =
      inner !== null && typeof inner === "object" && typeof (inner as { kind?: unknown }).kind === "string"
        ? (inner as TauriWsEvent)
        : null;
    return { event, index: record.index };
  }
  return typeof record.kind === "string" ? { event: record as TauriWsEvent } : null;
}

function decodeChannelValue(value: unknown): unknown {
  if (typeof value === "string") {
    try {
      return JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (value instanceof ArrayBuffer || ArrayBuffer.isView(value)) {
    const bytes =
      value instanceof ArrayBuffer
        ? new Uint8Array(value)
        : new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    try {
      return JSON.parse(new TextDecoder().decode(bytes));
    } catch {
      return null;
    }
  }
  return value;
}

class TauriWebSocketAdapter extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSING = 2;
  readonly CLOSED = 3;

  readonly url: string;
  protocol = "";
  extensions = "";
  bufferedAmount = 0;
  binaryType: BinaryType = "blob";
  readyState: number = TauriWebSocketAdapter.CONNECTING;

  onopen: ((this: WebSocket, ev: Event) => unknown) | null = null;
  onmessage: ((this: WebSocket, ev: MessageEvent) => unknown) | null = null;
  onerror: ((this: WebSocket, ev: Event) => unknown) | null = null;
  onclose: ((this: WebSocket, ev: CloseEvent) => unknown) | null = null;

  private readonly internals: TauriInternals;
  private socketId: number | null = null;
  private pendingSends: Array<{ kind: "text"; data: string } | { kind: "binary"; dataBase64: string }> = [];
  private pendingClose: { code?: number; reason?: string } | null = null;
  private channelNext = 0;
  private channelEnd: number | null = null;
  private readonly channelPending = new Map<number, TauriWsEvent>();

  constructor(
    internals: TauriInternals,
    url: string,
    protocols?: string | string[],
    serverId?: string,
  ) {
    super();
    this.internals = internals;
    this.url = url;

    const callbackId = internals.transformCallback<TauriWsEvent>((event) => {
      this.handleNativeEvent(event);
    });

    const protocolList =
      protocols === undefined ? [] : Array.isArray(protocols) ? protocols : [protocols];

    void internals
      .invoke<number>("transport_ws_open", {
        request: {
          url,
          protocols: protocolList,
          serverId: serverId ?? null,
        },
        onEvent: `__CHANNEL__:${callbackId}`,
      })
      .then((id) => {
        this.socketId = id;
        if (this.pendingClose) {
          const closeArgs = this.pendingClose;
          this.pendingClose = null;
          void this.internals.invoke("transport_ws_close", {
            id,
            code: closeArgs.code ?? 1000,
            reason: closeArgs.reason ?? "",
          });
          return;
        }
        const queued = this.pendingSends;
        this.pendingSends = [];
        for (const frame of queued) {
          void this.internals.invoke("transport_ws_send", { id, frame });
        }
      })
      .catch((err) => {
        this.readyState = TauriWebSocketAdapter.CLOSED;
        const errEv = new Event("error");
        this.onerror?.call(this as unknown as WebSocket, errEv);
        this.dispatchEvent(errEv);
        const closeEv = new CloseEvent("close", {
          code: 1006,
          reason: err instanceof Error ? err.message : String(err),
          wasClean: false,
        });
        this.onclose?.call(this as unknown as WebSocket, closeEv);
        this.dispatchEvent(closeEv);
      });
  }

  private handleNativeEvent(raw: unknown): void {
    const envelope = unwrapChannelEnvelope(raw);
    if (envelope === null) return;
    if (envelope.index === undefined) {
      if (envelope.event) this.dispatchNativeEvent(envelope.event);
      return;
    }
    // Large channel messages are fetched asynchronously and can arrive out of order.
    if (envelope.end) this.channelEnd = envelope.index;
    else if (envelope.event) this.channelPending.set(envelope.index, envelope.event);
    while (this.channelPending.has(this.channelNext)) {
      const event = this.channelPending.get(this.channelNext);
      this.channelPending.delete(this.channelNext);
      if (event === undefined) break;
      this.channelNext += 1;
      this.dispatchNativeEvent(event);
    }
    if (this.channelEnd !== null && this.channelNext >= this.channelEnd) {
      this.channelPending.clear();
    }
  }

  private dispatchNativeEvent(event: TauriWsEvent): void {
    switch (event.kind) {
      case "open": {
        this.readyState = TauriWebSocketAdapter.OPEN;
        if (event.protocol) this.protocol = event.protocol;
        const ev = new Event("open");
        this.onopen?.call(this as unknown as WebSocket, ev);
        this.dispatchEvent(ev);
        break;
      }
      case "text": {
        const ev = new MessageEvent("message", { data: event.data });
        this.onmessage?.call(this as unknown as WebSocket, ev);
        this.dispatchEvent(ev);
        break;
      }
      case "binary": {
        const bytes = base64ToBytes(event.dataBase64);
        const data = this.binaryType === "arraybuffer" ? bytes.buffer : new Blob([bytes]);
        const ev = new MessageEvent("message", { data });
        this.onmessage?.call(this as unknown as WebSocket, ev);
        this.dispatchEvent(ev);
        break;
      }
      case "error": {
        const ev = new Event("error");
        this.onerror?.call(this as unknown as WebSocket, ev);
        this.dispatchEvent(ev);
        break;
      }
      case "close": {
        this.readyState = TauriWebSocketAdapter.CLOSED;
        const ev = new CloseEvent("close", {
          code: event.code,
          reason: event.reason,
          wasClean: event.wasClean,
        });
        this.onclose?.call(this as unknown as WebSocket, ev);
        this.dispatchEvent(ev);
        break;
      }
    }
  }

  send(data: string | ArrayBufferLike | Blob | ArrayBufferView): void {
    if (this.readyState === TauriWebSocketAdapter.CLOSING || this.readyState === TauriWebSocketAdapter.CLOSED) {
      return;
    }
    if (typeof data === "string") {
      const frame = { kind: "text" as const, data };
      if (this.socketId !== null) {
        void this.internals.invoke("transport_ws_send", { id: this.socketId, frame });
      } else {
        this.pendingSends.push(frame);
      }
      return;
    }
    if (data instanceof Blob) {
      void data.arrayBuffer().then((buf) => this.send(buf));
      return;
    }
    const bytes = ArrayBuffer.isView(data)
      ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
      : new Uint8Array(data);
    const frame = { kind: "binary" as const, dataBase64: bytesToBase64(bytes) };
    if (this.socketId !== null) {
      void this.internals.invoke("transport_ws_send", { id: this.socketId, frame });
    } else {
      this.pendingSends.push(frame);
    }
  }

  close(code?: number, reason?: string): void {
    if (this.readyState === TauriWebSocketAdapter.CLOSED || this.readyState === TauriWebSocketAdapter.CLOSING) {
      return;
    }
    this.readyState = TauriWebSocketAdapter.CLOSING;
    if (this.socketId !== null) {
      void this.internals.invoke("transport_ws_close", {
        id: this.socketId,
        code: code ?? 1000,
        reason: reason ?? "",
      });
    } else {
      this.pendingClose = { code, reason };
    }
  }
}

class TauriClientTransport implements ClientTransport {
  readonly kind = "tauri" as const;

  constructor(private readonly internals: TauriInternals) {}

  async fetch(input: string | URL, init?: TransportFetchInit): Promise<Response> {
    const originalUrl = typeof input === "string" ? input : input.toString();
    let rawUrl = originalUrl;
    if (isLocalAssetUrl(rawUrl)) {
      const { serverId: _serverId, ...rest } = init ?? {};
      return window.fetch(input, rest);
    }
    init?.signal?.throwIfAborted();
    const binding = desktopBinding;
    const routed = routedDesktopRequest(rawUrl, init?.serverId, false);
    rawUrl = routed.url;
    const method = (init?.method ?? "GET").toUpperCase();
    const headers = serializeHeaders(init?.headers);
    const bodyBase64 = await encodeBodyBase64(init?.body);
    init?.signal?.throwIfAborted();
    if (binding !== desktopBinding) throw new Error("Desktop work mode changed");

    const payload = await this.internals.invoke<TauriHttpResponsePayload>("transport_http", {
      request: {
        url: rawUrl,
        method,
        headers,
        bodyBase64,
        serverId: routed.serverId ?? null,
      },
    });
    init?.signal?.throwIfAborted();

    const responseHeaders = new Headers();
    for (const [k, v] of payload.headers) {
      responseHeaders.append(k, v);
    }
    const isNullBody =
      payload.status === 101 ||
      payload.status === 204 ||
      payload.status === 205 ||
      payload.status === 304;
    const bodyBytes = isNullBody ? null : base64ToBytes(payload.bodyBase64);
    return new Response(bodyBytes, {
      status: payload.status,
      headers: responseHeaders,
    });
  }

  openWebSocket(url: string | URL, protocols?: string | string[], serverId?: string): WebSocket {
    const routed = routedDesktopRequest(url.toString(), serverId, true);
    return new TauriWebSocketAdapter(
      this.internals,
      routed.url,
      protocols,
      routed.serverId,
    ) as unknown as WebSocket;
  }
}

let activeTransport: ClientTransport | null = null;

function createDefaultTransport(): ClientTransport {
  const internals = getTauriInternals();
  return internals ? new TauriClientTransport(internals) : new WebClientTransport();
}

export function getClientTransport(): ClientTransport {
  if (!activeTransport) {
    activeTransport = createDefaultTransport();
  }
  return activeTransport;
}

export function setClientTransport(transport: ClientTransport): void {
  activeTransport = transport;
}

export function resetClientTransport(): void {
  activeTransport = null;
}

export function transportFetch(
  input: string | URL,
  init?: TransportFetchInit,
): Promise<Response> {
  return getClientTransport().fetch(input, init);
}

export function openTransportWebSocket(
  url: string | URL,
  protocols?: string | string[],
  serverId?: string,
): WebSocket {
  return getClientTransport().openWebSocket(url, protocols, serverId);
}
