import initialize, {
  EpoxyClient,
  EpoxyClientOptions,
} from "@mercuryworkshop/epoxy-tls/minimal-epoxy-bundled";
import type { HttpTransportOptions } from "./http-transport";
import { WISP_MAX_USERNAME_BYTES, type WispConfig } from "./wisp-config";

const transportLimit = 32 * 1024 * 1024;
const redirectStatuses = new Set([301, 302, 303, 307, 308]);
const WISP_INFO_PACKET = 0x05;
const WISP_PASSWORD_AUTH_EXT = 0x02;
const encoder = new TextEncoder();
let initialization: Promise<void> | undefined;

/** Encode Wisp v2 Password Authentication (0x02): u8 user_len + user + pass. */
export function encodePasswordAuthExtension(
  username: string,
  password: string,
): Uint8Array {
  const userBytes = encoder.encode(username);
  if (!userBytes.byteLength || userBytes.byteLength > WISP_MAX_USERNAME_BYTES) {
    throw RangeError("Wisp username must be 1–255 UTF-8 bytes");
  }
  const passBytes = encoder.encode(password);
  const payloadLength = 1 + userBytes.byteLength + passBytes.byteLength;
  const extension = new Uint8Array(5 + payloadLength);
  const view = new DataView(extension.buffer);
  extension[0] = WISP_PASSWORD_AUTH_EXT;
  view.setUint32(1, payloadLength, true);
  extension[5] = userBytes.byteLength;
  extension.set(userBytes, 6);
  extension.set(passBytes, 6 + userBytes.byteLength);
  return extension;
}

/** Append an extension TLV onto the client's Wisp v2 INFO handshake frame. */
export function appendWispV2Extension(
  infoPacket: Uint8Array,
  extensionTlv: Uint8Array,
): Uint8Array {
  if (
    infoPacket.byteLength < 5 ||
    infoPacket[0] !== WISP_INFO_PACKET ||
    infoPacket[1] !== 0 ||
    infoPacket[2] !== 0 ||
    infoPacket[3] !== 0 ||
    infoPacket[4] !== 0
  ) {
    throw Error("Expected Wisp v2 INFO handshake frame");
  }
  const combined = new Uint8Array(
    infoPacket.byteLength + extensionTlv.byteLength,
  );
  combined.set(infoPacket, 0);
  combined.set(extensionTlv, infoPacket.byteLength);
  return combined;
}

const CLIENT_INFO = new Uint8Array([WISP_INFO_PACKET, 0, 0, 0, 0, 2, 0]);

type WispStage = "upgrade" | "negotiation" | "authentication" | "mixedContent";
export class WispHandshakeError extends Error {
  constructor(readonly stage: WispStage) {
    super(`Wisp ${stage} failed`);
  }
}

function openWispSocket(config: WispConfig): WebSocket {
  if (location.protocol === "https:" && new URL(config.endpoint).protocol === "ws:")
    throw new WispHandshakeError("mixedContent");
  const socket = new WebSocket(config.endpoint, config.version === "2" ? ["wisp-v2"] : undefined);
  socket.binaryType = "arraybuffer";
  return socket;
}

function checkOpeningPacket(data: ArrayBuffer, version: WispConfig["version"]) {
  const packet = new Uint8Array(data);
  const valid = version === "2"
    ? packet.length >= 7 && packet[0] === WISP_INFO_PACKET && packet[5] === 2
    : packet.length === 9 && packet[0] === 3;
  if (!valid || packet.subarray(1, 5).some((byte) => byte !== 0))
    throw new WispHandshakeError("negotiation");
}

function authExtensionFor(config: WispConfig) {
  return config.version === "2" && config.credentials
    ? encodePasswordAuthExtension(config.credentials.username, config.credentials.password)
    : undefined;
}

/** Complete the proxy handshake without opening any destination stream. */
export async function testWispConnection(config: WispConfig, signal: AbortSignal): Promise<void> {
  signal.throwIfAborted();
  const socket = openWispSocket(config);
  const auth = authExtensionFor(config);
  try {
    await new Promise<void>((resolve, reject) => {
      let stage: WispStage = "upgrade";
      let receivedInfo = false;
      const finish = (error?: unknown) => {
        clearTimeout(timeout);
        signal.removeEventListener("abort", cancel);
        socket.onopen = socket.onmessage = socket.onerror = socket.onclose = null;
        if (error) reject(error);
        else resolve();
      };
      const fail = () => finish(new WispHandshakeError(stage));
      const cancel = () => finish(signal.reason);
      const timeout = setTimeout(fail, 8_000);
      signal.addEventListener("abort", cancel, { once: true });
      socket.onopen = () => { stage = "negotiation"; };
      socket.onerror = fail;
      socket.onclose = fail;
      socket.onmessage = ({ data }: MessageEvent<unknown>) => {
        if (!(data instanceof ArrayBuffer) || data.byteLength > transportLimit) {
          fail();
          return;
        }
        try {
          if (config.version === "1" || receivedInfo) {
            checkOpeningPacket(data, "1");
            finish();
          } else {
            checkOpeningPacket(data, "2");
            receivedInfo = true;
            if (auth) stage = "authentication";
            socket.send(auth ? appendWispV2Extension(CLIENT_INFO, auth) : CLIENT_INFO);
          }
        } catch {
          fail();
        }
      };
    });
  } finally {
    socket.close();
  }
}

export type WispPhase = WispStage | "request" | "response";

export interface WispEpoxyHandle {
  client: EpoxyClient;
  dispose: () => void;
  failure: (cause: unknown) => Error & { wispStage: WispPhase };
  setPhase: (next: WispPhase) => void;
}

/** Open a single-owner EpoxyClient bound to one AbortSignal and Wisp config. */
export async function openWispEpoxyClient(
  config: WispConfig,
  signal: AbortSignal,
  opts: { redirectLimit?: number; disableCertificateValidation?: boolean } = {},
): Promise<WispEpoxyHandle> {
  signal.throwIfAborted();
  initialization ??= initialize().catch((error: unknown) => {
    initialization = undefined;
    throw error;
  });
  await initialization;
  signal.throwIfAborted();

  const v2 = config.version === "2";
  const authExtension = authExtensionFor(config);
  // Record only observed progress. A peer close during authentication does
  // not establish whether the supplied password was incorrect.
  const sanitizeWispDetail = (cause: unknown): string => {
    let text = cause instanceof Error ? cause.message : typeof cause === "string" ? cause : "";
    text = text.replace(/[\r\n\t]+/g, " ").trim();
    if (!text) return "";
    const password = config.credentials?.password;
    if (password) text = text.split(password).join("[redacted]");
    text = text.replace(/\/\/[^/@\s]+@/g, "//[redacted]@");
    return text.slice(0, 256);
  };
  let phase: WispPhase = "upgrade";
  const failure = (cause: unknown) => {
    const stage = cause instanceof WispHandshakeError ? cause.stage : phase;
    const detail = stage === "request" ? sanitizeWispDetail(cause) : "";
    return Object.assign(
      Error(detail ? `Wisp failed during ${stage}: ${detail}` : `Wisp failed during ${stage}`),
      { wispStage: stage },
    );
  };
  let socket: WebSocket | undefined;
  let client: EpoxyClient | undefined;
  let disposed = false;
  const closeSocket = () => {
    try {
      socket?.close();
    } catch {
      // Closing an already closed socket is harmless.
    }
  };
  const dispose = () => {
    if (disposed) return;
    disposed = true;
    signal.removeEventListener("abort", closeSocket);
    closeSocket();
    try {
      client?.free();
    } catch {
      // Freeing once is guaranteed by disposed guard.
    }
    client = undefined;
  };
  signal.addEventListener("abort", closeSocket, { once: true });
  try {
    const settings = new EpoxyClientOptions();
    settings.wisp_v2 = v2;
    settings.disable_certificate_validation = opts.disableCertificateValidation === true;
    settings.redirect_limit = opts.redirectLimit ?? 0;
    client = new EpoxyClient(() => {
      signal.throwIfAborted();
      if (socket) throw Error("The Wisp connection cannot be replayed");
      const connection = openWispSocket(config);
      socket = connection;
      let receivedHandshake = false;
      let sentHandshake = false;
      const read = new ReadableStream<ArrayBuffer>(
        {
          start(controller) {
            const fail = (error: unknown) => {
              if (controller.desiredSize !== null) controller.error(error);
              connection.close();
            };
            connection.onmessage = ({ data }: MessageEvent<unknown>) => {
              if (controller.desiredSize === null) return;
              if (
                !(data instanceof ArrayBuffer) ||
                data.byteLength > controller.desiredSize
              ) {
                fail(Error("Invalid or oversized Wisp packet"));
                return;
              }
              if (!receivedHandshake) {
                try {
                  checkOpeningPacket(data, config.version);
                  receivedHandshake = true;
                  if (!v2) phase = "request";
                } catch (error) {
                  fail(error);
                  return;
                }
              }
              if (v2 && new Uint8Array(data)[0] === 3) phase = "request";
              controller.enqueue(data);
            };
            connection.onerror = () => fail(Error("Wisp connection failed"));
            connection.onclose = () => {
              if (controller.desiredSize !== null) {
                controller.error(
                  signal.reason ?? Error("Wisp connection closed"),
                );
              }
            };
          },
          cancel: closeSocket,
        },
        { highWaterMark: transportLimit, size: (packet) => packet.byteLength },
      );
      const write = new WritableStream<Uint8Array>({
        write(packet) {
          signal.throwIfAborted();
          let frame = packet;
          if (authExtension && !sentHandshake) {
            frame = appendWispV2Extension(packet, authExtension);
            sentHandshake = true;
            phase = "authentication";
          }
          if (
            connection.readyState !== WebSocket.OPEN ||
            connection.bufferedAmount + frame.byteLength > transportLimit
          ) {
            throw Error("Wisp socket is closed or its send buffer is full");
          }
          connection.send(frame);
        },
        close: closeSocket,
        abort: closeSocket,
      });
      return new Promise<{ read: typeof read; write: typeof write }>(
        (resolve, reject) => {
          connection.addEventListener("open", () => {
            phase = "negotiation";
            resolve({ read, write });
          }, {
            once: true,
          });
          connection.addEventListener(
            "close",
            () => reject(signal.reason ?? Error("Wisp connection closed")),
            { once: true },
          );
          connection.addEventListener(
            "error",
            () => reject(Error("Wisp connection failed")),
            { once: true },
          );
        },
      );
    }, settings);
    return {
      client,
      dispose,
      failure,
      setPhase: (next: WispPhase) => {
        phase = next;
      },
    };
  } catch (error) {
    dispose();
    signal.throwIfAborted();
    throw failure(error);
  }
}

/** Own one tunnel per request so aborting it cannot interrupt another request. */
export async function fetchThroughWisp(
  config: WispConfig,
  url: URL,
  options: HttpTransportOptions,
): Promise<Response> {
  const { signal } = options;
  signal.throwIfAborted();
  const target = new URL(url);
  target.hash = "";
  const openPolicy = options.openPolicy === true;
  const allowRedirect = openPolicy && options.redirect !== "error";
  const method = options.method.toUpperCase();
  const isNullBodyMethod = method === "GET" || method === "HEAD";
  const outboundBody =
    isNullBodyMethod && options.body && typeof options.body !== "string" && options.body.byteLength === 0
      ? undefined
      : options.body;
  let requestMethod = method;
  let outboundHeaders: Record<string, string>;
  if (openPolicy) {
    outboundHeaders = Object.fromEntries(options.headers);
  } else {
    // Apply the browser's method/body validation and request header guard.
    const request = new Request(target, {
      method,
      headers: options.headers,
      body: isNullBodyMethod ? undefined : options.body,
      credentials: "omit",
    });
    requestMethod = request.method;
    outboundHeaders = Object.fromEntries(request.headers);
  }
  const handle = await openWispEpoxyClient(config, signal, {
    redirectLimit: allowRedirect ? 10 : 0,
  });
  const { client, dispose, failure, setPhase } = handle;
  try {
    const response = await client.fetch(target, {
      method: requestMethod,
      // Epoxy 2.1.20-1's Headers conversion expects an indexed array/object.
      headers: outboundHeaders,
      body: outboundBody,
      redirect: allowRedirect ? "follow" : "error",
    });
    signal.throwIfAborted();
    if (
      !allowRedirect &&
      redirectStatuses.has(response.status) &&
      response.headers.has("location")
    ) {
      await response.body?.cancel();
      throw Error("HTTP redirects are disallowed");
    }
    setPhase("response");
    const rawHeaderPairs: [string, string][] = [];
    if (openPolicy) {
      const epoxyRaw = (response as unknown as { rawHeaders?: unknown }).rawHeaders;
      if (Array.isArray(epoxyRaw)) {
        rawHeaderPairs.push(...(epoxyRaw as [string, string][]));
      } else if (epoxyRaw && typeof epoxyRaw === "object") {
        for (const [name, val] of Object.entries(epoxyRaw as Record<string, string | string[]>)) {
          if (Array.isArray(val)) {
            for (const v of val) rawHeaderPairs.push([name, String(v)]);
          } else {
            rawHeaderPairs.push([name, String(val)]);
          }
        }
      } else {
        rawHeaderPairs.push(...response.headers);
      }
    }
    const headers = new Headers(response.headers);
    if (!openPolicy) {
      headers.delete("set-cookie");
      headers.delete("set-cookie2");
    }
    const attachMeta = (wrapped: Response): Response => {
      if (openPolicy) {
        Object.defineProperty(wrapped, "microcrabRawHeaders", {
          value: rawHeaderPairs,
          enumerable: false,
        });
      }
      if (response.url) {
        Object.defineProperty(wrapped, "microcrabFinalUrl", {
          value: response.url,
          enumerable: false,
        });
      }
      if (response.redirected) {
        Object.defineProperty(wrapped, "microcrabRedirected", {
          value: true,
          enumerable: false,
        });
      }
      return wrapped;
    };
    const init = {
      headers,
      status: response.status,
      statusText: response.statusText,
    };
    const isNullBodyStatus =
      response.status === 204 || response.status === 205 || response.status === 304;
    if (!response.body || isNullBodyStatus) {
      if (response.body) {
        await response.body.cancel().catch(() => {});
      }
      dispose();
      return attachMeta(new Response(null, init));
    }
    const reader = response.body.getReader();
    const body = new ReadableStream<Uint8Array>({
      async pull(controller) {
        try {
          const chunk = await reader.read();
          signal.throwIfAborted();
          if (chunk.done) {
            controller.close();
            dispose();
          } else controller.enqueue(chunk.value);
        } catch (error) {
          dispose();
          controller.error(signal.aborted ? signal.reason : failure(error));
        }
      },
      async cancel(reason) {
        try {
          await reader.cancel(reason);
        } finally {
          dispose();
        }
      },
    });
    return attachMeta(new Response(body, init));
  } catch (error) {
    dispose();
    signal.throwIfAborted();
    throw failure(error);
  }
}
