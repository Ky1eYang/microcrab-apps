// Trusted Web-side loader. Import with the application, never from a URL
// obtained from the installation. A handle resolves current.json exactly once.
const decoder = new TextDecoder('utf-8', { fatal: true });
const sha256 = async data => Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', data)),
  n => n.toString(16).padStart(2, '0')).join('');
const isHash = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
const manifestLimit = 64 * 1024;

async function read(url, limit, expected, signal) {
  const response = await fetch(url, { cache: 'no-store', redirect: 'error', mode: 'same-origin',
    credentials: 'omit', signal });
  if (!response.ok || !response.body) throw Error(url.pathname + ' returned HTTP ' + response.status);
  const reader = response.body.getReader();
  const bytes = new Uint8Array(limit);
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    if (size + value.length > limit) {
      await reader.cancel();
      throw Error('Oversized resource ' + url.pathname);
    }
    bytes.set(value, size);
    size += value.length;
  }
  const data = bytes.subarray(0, size);
  if (expected && await sha256(data) !== expected) throw Error('SHA-256 mismatch ' + url.pathname);
  return data;
}

export async function openInstallation(current, signal) {
  const pointer = new URL(current, location.href);
  if (pointer.origin !== location.origin || pointer.username || pointer.password ||
      pointer.search || pointer.hash || !pointer.pathname.endsWith('/current.json'))
    throw Error('Expected a same-origin installation pointer');
  const { schema, kind, hash, tiers } = JSON.parse(decoder.decode(await read(pointer, manifestLimit, null, signal)));
  if (schema !== 2 || kind !== 'browser-host' || !isHash(hash) ||
      !isHash(tiers?.light) || !isHash(tiers?.python) ||
      hash !== await sha256(new TextEncoder().encode(JSON.stringify({ light: tiers.light, python: tiers.python }))))
    throw Error('Inconsistent split installation identity');
  const base = new URL(hash + '/', pointer);

  async function load(tier, signal) {
    const url = new URL(tier + '.json', base);
    const manifest = JSON.parse(decoder.decode(await read(url, manifestLimit, tiers[tier], signal)));
    const prefix = tier === 'light' ? 'light/' : 'pyodide/';
    const required = tier === 'light' ? ['shell.wasm', 'shell.mjs', 'shell-worker.mjs', 'realm.html'] :
      ['python.mjs', 'python-worker.mjs', 'pyodide.mjs', 'pyodide.asm.js', 'pyodide.asm.wasm', 'python_stdlib.zip', 'pyodide-lock.json'];
    if (manifest.schema !== 2 || manifest.tier !== tier || !Array.isArray(manifest.files) || manifest.files.length > 32)
      throw Error('Unexpected ' + tier + ' manifest');
    const seen = new Set();
    let total = 0;
    for (const { path, size, sha256 } of manifest.files) {
      if (typeof path !== 'string' || !path.startsWith(prefix) ||
          !/^[a-zA-Z0-9_-][a-zA-Z0-9_.-]*[a-zA-Z0-9_-]$/.test(path.slice(prefix.length)) ||
          seen.has(path.toLowerCase()) || !Number.isSafeInteger(size) || size <= 0 ||
          (total += size) > 128 * 1024 * 1024 || !isHash(sha256))
        throw Error('Unsafe ' + tier + ' asset record');
      seen.add(path.toLowerCase());
    }
    for (const name of required)
      if (!manifest.files.some(file => file.path === prefix + name)) throw Error('Missing ' + name);
    const result = new Map();
    for (const { path, size, sha256 } of manifest.files) {
      const bytes = await read(new URL(path, base), size, sha256, signal);
      if (bytes.length !== size) throw Error('Size mismatch ' + path);
      result.set(path, bytes);
    }
    return result;
  }

  return Object.freeze({ hash, light: signal => load('light', signal), python: signal => load('python', signal) });
}
