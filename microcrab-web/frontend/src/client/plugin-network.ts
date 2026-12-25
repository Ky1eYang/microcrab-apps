import { executeHttpFetch } from "./http-transport";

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
  return executeHttpFetch(url, options);
}
