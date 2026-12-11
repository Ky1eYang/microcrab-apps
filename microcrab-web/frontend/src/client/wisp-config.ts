const key = "microcrab.browser.pluginWisp";
const authKey = "microcrab.browser.pluginWispAuth";
export const WISP_MAX_USERNAME_BYTES = 255;

export type WispVersion = "1" | "2";
export interface WispCredentials {
  username: string;
  password: string;
}
export interface WispConfig {
  endpoint: string;
  version: WispVersion;
  credentials?: WispCredentials;
}

const utf8Encoder = new TextEncoder();

export function utf8ByteLength(value: string): number {
  return utf8Encoder.encode(value).byteLength;
}

export function normalizeWispEndpoint(endpoint: string): string {
  const url = new URL(endpoint.trim());
  if (url.protocol === "http:") url.protocol = "ws:";
  if (url.protocol === "https:") url.protocol = "wss:";
  if (!(["ws:", "wss:"].includes(url.protocol)) || url.username || url.password ||
    url.href.includes("?") || url.href.includes("#")) {
    throw Error("Invalid Wisp endpoint");
  }
  return url.href;
}

export function validateWispConfig(
  endpoint: string,
  version: unknown,
  credentials?: WispCredentials,
): WispConfig {
  if (version !== "1" && version !== "2") throw Error("Invalid Wisp version");
  const address = normalizeWispEndpoint(endpoint);
  const auth = version === "2" ? validateCredentials(credentials) : undefined;
  return auth ? { endpoint: address, version, credentials: auth } : { endpoint: address, version };
}

function validateCredentials(
  credentials?: Partial<WispCredentials> | null,
): WispCredentials | undefined {
  const username = typeof credentials?.username === "string" ? credentials.username : "";
  const password = typeof credentials?.password === "string" ? credentials.password : "";
  if (!username && !password) return undefined;
  if (!username || utf8ByteLength(username) > WISP_MAX_USERNAME_BYTES) {
    throw Error("Invalid Wisp credentials");
  }
  return { username, password };
}

function readAuth(expectedEndpoint: string): WispCredentials | undefined {
  try {
    const raw = sessionStorage.getItem(authKey);
    if (raw === null) return undefined;
    const parsed = JSON.parse(raw) as {
      endpoint?: unknown;
      username?: unknown;
      password?: unknown;
    };
    if (parsed.endpoint !== expectedEndpoint) return undefined;
    return validateCredentials({
      username: typeof parsed.username === "string" ? parsed.username : "",
      password: typeof parsed.password === "string" ? parsed.password : "",
    });
  } catch {
    return undefined;
  }
}

export function readWispConfig(): WispConfig | null {
  const raw = localStorage.getItem(key);
  if (raw === null) return null;
  const { endpoint, version } = JSON.parse(raw);
  const config = validateWispConfig(endpoint, version);
  if (config.version !== "2") return config;
  const credentials = readAuth(config.endpoint);
  return credentials ? { ...config, credentials } : config;
}

export function saveWispConfig(
  endpoint: string,
  version: WispVersion,
  credentials?: WispCredentials,
): WispConfig {
  const { credentials: auth, ...config } = validateWispConfig(endpoint, version, credentials);
  persistWispConfig(config, auth ? JSON.stringify({ endpoint: config.endpoint, ...auth }) : null);
  return auth ? { ...config, credentials: auth } : config;
}

export function clearWispConfig(): void {
  persistWispConfig(null, null);
}

function persistWispConfig(config: Omit<WispConfig, "credentials"> | null, next: string | null): void {
  const previous = sessionStorage.getItem(authKey);
  const storeAuth = (value: string | null) => {
    if (value === null) sessionStorage.removeItem(authKey);
    else sessionStorage.setItem(authKey, value);
  };
  if (next !== previous) storeAuth(next);
  try {
    if (config === null) localStorage.removeItem(key);
    else localStorage.setItem(key, JSON.stringify(config));
  } catch (error) {
    if (next !== previous) storeAuth(previous);
    throw error;
  }
}
