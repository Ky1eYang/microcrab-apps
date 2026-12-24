import { readWispConfig } from "./wisp-config";

export interface HttpTransportOptions {
  method: string;
  headers: Headers;
  body?: string | Uint8Array<ArrayBuffer>;
  signal: AbortSignal;
  cache?: RequestCache;
  integrity?: string;
  keepalive?: boolean;
}

/** Called only after the respective Host or plugin broker admits this request. */
export async function executeHttpFetch(
  url: URL,
  options: HttpTransportOptions,
): Promise<Response> {
  // Snapshot the saved settings before any suspension. A failed proxy request
  // may already have reached its target and must never be replayed.
  const config = readWispConfig();
  options.signal.throwIfAborted();
  if (config) {
    if (options.integrity)
      throw Error("Wisp does not support Fetch integrity checks");
    const { fetchThroughWisp } = await import("./wisp-http");
    return fetchThroughWisp(config, url, options);
  }
  return fetch(url, {
    ...options,
    mode: "cors",
    redirect: "error",
    credentials: "omit",
    referrerPolicy: "no-referrer",
    cache: options.cache ?? "no-store",
  });
}
