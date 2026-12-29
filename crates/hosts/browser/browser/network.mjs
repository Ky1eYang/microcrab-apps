// External HTTP is subordinate to an admitted shell invocation. Execution-realm
// CSP denies native connections; only this trusted credential-omitting broker
// reaches external origins, with bounded request and streamed response bytes.
import { fault } from './workspace.mjs';

const SRI_ALGO_RANK = { sha256: 1, sha384: 2, sha512: 3 };
const SRI_SUBTLE_NAME = { sha256: 'SHA-256', sha384: 'SHA-384', sha512: 'SHA-512' };

async function verifySriIntegrity(bytes, integrity) {
  const tokens = integrity.trim().split(/\s+/).filter(Boolean);
  const parsed = [];
  for (const token of tokens) {
    const match = /^(sha256|sha384|sha512)-([A-Za-z0-9+/]+=*)$/.exec(token);
    if (match) parsed.push({ algo: match[1], expected: match[2] });
  }
  if (!parsed.length) {
    throw fault('unsupported', 'Unsupported HTTP Subresource Integrity algorithm');
  }
  const maxRank = Math.max(...parsed.map(item => SRI_ALGO_RANK[item.algo]));
  const strongest = parsed.filter(item => SRI_ALGO_RANK[item.algo] === maxRank);
  const digestCache = new Map();
  for (const item of strongest) {
    if (!digestCache.has(item.algo)) {
      const hashBuf = await crypto.subtle.digest(SRI_SUBTLE_NAME[item.algo], bytes);
      const bin = String.fromCharCode(...new Uint8Array(hashBuf));
      digestCache.set(item.algo, btoa(bin));
    }
    if (digestCache.get(item.algo) === item.expected) return;
  }
  throw fault('conflict', 'HTTP response failed Subresource Integrity verification');
}

export class Network {
  constructor(
    origins = null,
    backendOrigin = location.origin,
    transport = (url, init) => fetch(url, init),
    isWisp = () => false,
  ) {
    this.transport = transport;
    this.backendOrigin = backendOrigin;
    this.isWisp = isWisp;
    this.origins = origins === null ? null : new Set(origins.map(value => {
      const url = new URL(value);
      if (url.protocol !== 'https:' || url.origin !== value || url.username || url.password)
        throw fault('invalid_request', 'Network destinations must be exact HTTPS origins');
      if (url.origin === backendOrigin) throw fault('denied', 'Application origin cannot be a shell network destination');
      return value;
    }));
    this.pending = new Set();
  }
  async fetch(value, signal) {
    const wispOpen = Boolean(this.isWisp?.());
    const maxReqBytes = wispOpen ? 8 * 1024 * 1024 : 1048576;
    const maxRespBytes = wispOpen ? 32 * 1024 * 1024 : 4 * 1024 * 1024;
    const maxHeaderBytes = wispOpen ? 65536 : 16384;
    if (!value || typeof value.url !== 'string' || value.url.length > 8192 || !Array.isArray(value.headers ?? []) || (value.headers?.length ?? 0) > (wispOpen ? 256 : 128))
      throw fault('invalid_request', 'Invalid browser HTTP envelope');
    if (value.body != null && (!(value.body instanceof Uint8Array) || value.body.byteLength > maxReqBytes))
      throw fault('limit', 'HTTP request exceeds the Host byte limit');
    const url = new URL(value.url);
    if (wispOpen) {
      if (url.protocol !== 'http:' && url.protocol !== 'https:')
        throw fault('denied', 'Wisp HTTP transport supports only http:// and https:// URLs');
    } else if ((this.origins !== null && !this.origins.has(url.origin)) || url.origin === this.backendOrigin || url.origin === globalThis.location?.origin || url.username || url.password || url.protocol !== 'https:') {
      throw fault('denied', 'Network destination is outside the Host ceiling');
    }
    const method = String(value.method ?? 'GET');
    if (!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(method) || ['CONNECT', 'TRACE', 'TRACK'].includes(method.toUpperCase()))
      throw fault('unsupported', 'Unsupported browser HTTP method');
    const headers = new Headers();
    let headerBytes = 0;
    for (const pair of value.headers ?? []) {
      if (!Array.isArray(pair) || pair.length !== 2 || pair.some(item => typeof item !== 'string')) throw fault('invalid_request', 'Invalid HTTP header');
      const [name, text] = pair;
      headerBytes += new TextEncoder().encode(name + text).byteLength;
      if (headerBytes > maxHeaderBytes) throw fault('limit', 'HTTP headers exceed the Host byte limit');
      if (!wispOpen && /^(cookie2?$|proxy-|sec-|origin$|host$|referer$)/i.test(name))
        throw fault('denied', 'Ambient credentials and browser identity headers are not exposed');
      if (name.toLowerCase() === 'cookie' && headers.has('cookie')) {
        headers.set('cookie', headers.get('cookie') + '; ' + text);
      } else {
        headers.append(name, text);
      }
    }
    const body = value.body ? new Uint8Array(value.body) : undefined;
    if (!wispOpen && value.mode != null && value.mode !== 'cors') throw fault('unsupported', 'Browser Host HTTP requires CORS-readable responses');
    const redirect = wispOpen ? (value.follow_redirects === false ? 'error' : 'follow') : 'error';
    const controller = new AbortController();
    const abort = () => controller.abort();
    if (signal?.aborted) abort(); else signal?.addEventListener('abort', abort, { once: true });
    this.pending.add(controller);
    try {
      controller.signal.throwIfAborted();
      const requestedIntegrity = typeof value.integrity === 'string' ? value.integrity.trim() : '';
      const response = await this.transport(url, {
        method,
        headers,
        body,
        signal: controller.signal,
        credentials: 'omit',
        redirect,
        mode: 'cors',
        referrerPolicy: 'no-referrer',
        cache: value.cache ?? 'no-store',
        integrity: wispOpen ? '' : requestedIntegrity,
        keepalive: value.keepalive ?? false,
        ...(wispOpen ? { openPolicy: true } : {}),
      });
      if (redirect === 'error' && (response.redirected || ([301, 302, 303, 307, 308].includes(response.status) && response.headers.has('location')))) {
        await response.body?.cancel();
        throw fault('denied', 'Browser HTTP redirects are disallowed');
      }
      const reader = response.body?.getReader(); let length = 0; const chunks = [];
      const stop = () => { void reader.cancel().catch(() => {}); };
      if (reader) try {
        controller.signal.addEventListener('abort', stop, { once: true });
        if (controller.signal.aborted) stop();
        for (;;) {
          const { value: chunk, done } = await reader.read(); if (done) break;
          length += chunk.byteLength;
          if (length > maxRespBytes) { await reader.cancel(); throw fault('limit', 'HTTP response exceeds the Host byte limit'); }
          chunks.push(chunk);
        }
      } finally {
        controller.signal.removeEventListener('abort', stop);
        reader.releaseLock();
      }
      controller.signal.throwIfAborted();
      const data = new Uint8Array(length); let offset = 0;
      for (const chunk of chunks) { data.set(chunk, offset); offset += chunk.byteLength; }
      if (wispOpen && requestedIntegrity) {
        await verifySriIntegrity(data, requestedIntegrity);
      }
      const nullBody = method.toUpperCase() === 'HEAD' || [204, 205, 304].includes(response.status) || response.body === null;
      const rawHeaders = Array.isArray(response.microcrabRawHeaders)
        ? response.microcrabRawHeaders
        : [...response.headers];
      const outHeaders = wispOpen
        ? rawHeaders
        : rawHeaders.filter(([name]) => !/^set-cookie2?$/i.test(name));
      return { status: response.status, statusText: response.statusText, url: response.microcrabFinalUrl || response.url || url.href, redirected: Boolean(response.microcrabRedirected ?? response.redirected), type: response.type, headers: outHeaders, body: nullBody ? null : data };
    } catch (error) {
      if (controller.signal.aborted) throw Object.assign(fault('cancelled', 'Browser HTTP cancelled by the request owner'), { name: 'AbortError' });
      throw error;
    } finally { signal?.removeEventListener('abort', abort); this.pending.delete(controller); }
  }
  cancel() { for (const controller of this.pending) controller.abort(); this.pending.clear(); }
}
