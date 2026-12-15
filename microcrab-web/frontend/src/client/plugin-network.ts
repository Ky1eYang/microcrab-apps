import { readWispConfig } from "./wisp-config";

export interface PluginHttpFetchOptions {
  method: string;
  headers: Headers;
  body?: string;
  signal: AbortSignal;
}

/** Client-boundary HTTP transport for sandboxed guest plugin network requests. */
export async function executePluginHttpFetch(
  url: URL,
  options: PluginHttpFetchOptions,
): Promise<Response> {
  const config = readWispConfig();
  if (config) {
    const { fetchThroughWisp } = await import("./wisp-http");
    return fetchThroughWisp(config, url, options);
  }
  return fetch(url, {
    method: options.method,
    headers: options.headers,
    body: options.body,
    signal: options.signal,
    mode: "cors",
    redirect: "error",
    credentials: "omit",
    referrerPolicy: "no-referrer",
    cache: "no-store",
  });
}
