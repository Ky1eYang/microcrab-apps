const STORAGE_KEY = "microcrab.browser.pythonRepo.v1";

export const DEFAULT_PYODIDE_BASE_URL = "https://cdn.jsdelivr.net/pyodide/v0.29.3/full/";
export const DEFAULT_PYPI_INDEX_URL = "https://pypi.org/pypi";

export interface PythonRepoConfig {
  pyodideBaseUrl: string;
  lockfileUrl: string | null;
  pypiIndexUrl: string;
}

export interface PythonRepoConfigInput {
  pyodideBaseUrl: string;
  lockfileUrl?: string | null;
  pypiIndexUrl: string;
}

function validateHttpUrl(raw: string, label: string, allowQuery = false): URL {
  let url: URL;
  try {
    url = new URL(raw.trim());
  } catch {
    throw Error(`${label} must be a valid HTTP(S) URL`);
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw Error(`${label} must use http:// or https://`);
  }
  if (url.username || url.password) {
    throw Error(`${label} must not contain credentials`);
  }
  if (url.hash) {
    throw Error(`${label} must not contain a fragment`);
  }
  if (!allowQuery && url.search) {
    throw Error(`${label} must not contain query parameters`);
  }
  return url;
}

export function normalizePythonRepoConfig(input: PythonRepoConfigInput): PythonRepoConfig {
  const pyodideUrl = validateHttpUrl(input.pyodideBaseUrl, "Pyodide base URL", false);
  const pyodideBaseUrl = pyodideUrl.href.endsWith("/") ? pyodideUrl.href : `${pyodideUrl.href}/`;

  const rawLock = typeof input.lockfileUrl === "string" ? input.lockfileUrl.trim() : "";
  const lockfileUrl = rawLock
    ? validateHttpUrl(rawLock, "Lockfile URL", true).href
    : null;

  const pypiUrl = validateHttpUrl(input.pypiIndexUrl, "PyPI index URL", false);
  const pypiIndexUrl = pypiUrl.href.replace(/\/+$/, "");

  return { pyodideBaseUrl, lockfileUrl, pypiIndexUrl };
}

export function defaultPythonRepoConfig(): PythonRepoConfig {
  return {
    pyodideBaseUrl: DEFAULT_PYODIDE_BASE_URL,
    lockfileUrl: null,
    pypiIndexUrl: DEFAULT_PYPI_INDEX_URL,
  };
}

export function readPythonRepoConfig(): PythonRepoConfig {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return defaultPythonRepoConfig();
    const parsed = JSON.parse(raw) as Partial<PythonRepoConfigInput>;
    return normalizePythonRepoConfig({
      pyodideBaseUrl:
        typeof parsed.pyodideBaseUrl === "string" && parsed.pyodideBaseUrl.trim()
          ? parsed.pyodideBaseUrl
          : DEFAULT_PYODIDE_BASE_URL,
      lockfileUrl: typeof parsed.lockfileUrl === "string" ? parsed.lockfileUrl : null,
      pypiIndexUrl:
        typeof parsed.pypiIndexUrl === "string" && parsed.pypiIndexUrl.trim()
          ? parsed.pypiIndexUrl
          : DEFAULT_PYPI_INDEX_URL,
    });
  } catch {
    return defaultPythonRepoConfig();
  }
}

export function savePythonRepoConfig(input: PythonRepoConfigInput): PythonRepoConfig {
  const config = normalizePythonRepoConfig(input);
  localStorage.setItem(STORAGE_KEY, JSON.stringify(config));
  return config;
}

export function resetPythonRepoConfig(): PythonRepoConfig {
  localStorage.removeItem(STORAGE_KEY);
  return defaultPythonRepoConfig();
}
