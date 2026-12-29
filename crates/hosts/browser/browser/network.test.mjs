import test from 'node:test';
import assert from 'node:assert/strict';
import { Network } from './network.mjs';
import { browserHttpFailure } from './network-diagnostics.mjs';
const backend = 'https://app.test', external = 'https://external.test';
test('missing policy allows external HTTPS while explicit empty policy and authority remain denied', async t => {
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, options) => { calls.push({ url, options }); return new Response(null, { status: 204, statusText: 'No Content' }); });
  const result = await new Network(null, backend).fetch({ url: external + '/ok', headers: [['Authorization', 'Bearer guest-value']] });
  assert.equal(result.status, 204); assert.equal(result.body, null); assert.equal(result.statusText, 'No Content');
  assert.equal(calls[0].options.credentials, 'omit'); assert.equal(calls[0].options.redirect, 'error');
  assert.equal(calls[0].options.headers.get('authorization'), 'Bearer guest-value');
  for (const url of [backend + '/api/private', 'http://external.test/']) await assert.rejects(new Network(null, backend).fetch({ url }), e => e.code === 'denied');
  await assert.rejects(new Network([], backend).fetch({ url: external }), e => e.code === 'denied');
  await assert.rejects(new Network(null, backend).fetch({ url: external, headers: [['Cookie', 'private=value']] }), e => e.code === 'denied');
  assert.equal(calls.length, 1);
});
test('binary request, response error status and per-request abort reach SPA fetch', async t => {
  let observed;
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    observed = options;
    if (url.pathname === '/slow') return new Promise((resolve, reject) => options.signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true }));
    return new Response(new Uint8Array([0, 255]), { status: 422, headers: { 'x-result': 'retained' } });
  });
  const network = new Network([external], backend);
  const result = await network.fetch({ url: external + '/body', method: 'PATCH', body: new Uint8Array([0, 128, 255]), cache: 'reload' });
  assert.deepEqual(observed.body, new Uint8Array([0, 128, 255])); assert.equal(observed.method, 'PATCH'); assert.equal(observed.cache, 'reload');
  assert.equal(result.status, 422); assert.deepEqual(result.body, new Uint8Array([0, 255])); assert.ok(result.headers.some(([name, value]) => name === 'x-result' && value === 'retained'));
  const controller = new AbortController();
  const pending = network.fetch({ url: external + '/slow' }, controller.signal);
  controller.abort(); await assert.rejects(pending, e => e.name === 'AbortError' && e.code === 'cancelled'); assert.equal(network.pending.size, 0);
});
test('pre-abort and owner cancellation retain their known cause', async t => {
  t.mock.method(globalThis, 'fetch', async (_url, options) => {
    if (options.signal.aborted) throw new DOMException('Aborted', 'AbortError');
    return new Promise((_, reject) => options.signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true }));
  });
  const network = new Network(null, backend);
  const controller = new AbortController(); controller.abort();
  await assert.rejects(network.fetch({ url: external }, controller.signal), e => e.code === 'cancelled' && e.name === 'AbortError');
  const pending = network.fetch({ url: external });
  network.cancel();
  await assert.rejects(pending, e => e.code === 'cancelled' && e.name === 'AbortError');
  assert.equal(network.pending.size, 0);
});

test('the broker cancels rejected or interrupted response streams on injected transports', async () => {
  let cancelled = 0;
  const started = Promise.withResolvers();
  const network = new Network(null, backend, async url => new Response(new ReadableStream({
    pull(controller) {
      if (url.pathname === '/large') controller.enqueue(new Uint8Array(4 * 1024 * 1024 + 1));
      else started.resolve();
    },
    cancel() { cancelled++; },
  }, { highWaterMark: 0 }), url.pathname === '/redirect' ? { status: 307, headers: { location: '/next' } } : {}));
  await assert.rejects(network.fetch({ url: external + '/redirect' }), e => e.code === 'denied');
  await assert.rejects(network.fetch({ url: external + '/large' }), e => e.code === 'limit');
  const pending = network.fetch({ url: external + '/slow' });
  await started.promise;
  network.cancel();
  await assert.rejects(pending, e => e.code === 'cancelled');
  assert.equal(cancelled, 3);
  assert.equal(network.pending.size, 0);
});

test('Wisp open mode lifts browser egress checks up to 32 MiB while direct mode remains fenced', async () => {
  const seen = [];
  const network = new Network(
    [external],
    backend,
    async (url, init) => {
      seen.push({ url: url.href, init });
      if (url.pathname === '/redirect-ok') {
        return new Response('followed', {
          status: 302,
          headers: { location: 'http://other.test/final', 'set-cookie': 'sid=abc' },
        });
      }
      if (url.pathname === '/five-mb') {
        return new Response(new Uint8Array(5 * 1024 * 1024), { status: 200 });
      }
      if (url.pathname === '/too-big') {
        return new Response(new Uint8Array(32 * 1024 * 1024 + 1), { status: 200 });
      }
      return new Response('ok', { status: 200, headers: { 'set-cookie': 'k=v' } });
    },
    () => true,
  );
  // Plain HTTP + backend origin + cookies + custom headers allowed under Wisp B2
  const plain = await network.fetch({
    url: 'http://app.test/internal',
    headers: [['Cookie', 'a=1'], ['Origin', 'http://custom.test'], ['Referer', 'http://ref.test/']],
  });
  assert.equal(plain.status, 200);
  assert.equal(seen[0].init.openPolicy, true);
  assert.equal(seen[0].init.redirect, 'follow');
  assert.equal(seen[0].init.headers.get('cookie'), 'a=1');
  assert.ok(plain.headers.some(([name, value]) => name === 'set-cookie' && value === 'k=v'));

  // Redirect allowed when follow_redirects !== false; explicit false still denies
  const redir = await network.fetch({ url: 'http://example.test/redirect-ok' });
  assert.equal(redir.status, 302);
  await assert.rejects(
    network.fetch({ url: 'http://example.test/redirect-ok', follow_redirects: false }),
    e => e.code === 'denied',
  );

  // 5 MiB succeeds (>4 MiB direct cap); >32 MiB still bounded
  const fiveMb = await network.fetch({ url: 'https://external.test/five-mb' });
  assert.equal(fiveMb.body.byteLength, 5 * 1024 * 1024);
  await assert.rejects(
    network.fetch({ url: 'https://external.test/too-big' }),
    e => e.code === 'limit',
  );

  // Unsupported schemes remain rejected
  await assert.rejects(
    network.fetch({ url: 'file:///etc/passwd' }),
    e => e.code === 'denied',
  );
});

test('Wisp open mode joins duplicate Cookie headers with semicolon and preserves redirect metadata', async () => {
  let seenHeaders;
  const network = new Network(
    null,
    backend,
    async (_url, init) => {
      seenHeaders = init.headers;
      const res = new Response('done', { status: 200 });
      Object.defineProperty(res, 'microcrabFinalUrl', { value: 'https://final.test/landing', enumerable: false });
      Object.defineProperty(res, 'microcrabRedirected', { value: true, enumerable: false });
      return res;
    },
    () => true,
  );
  const result = await network.fetch({
    url: 'https://start.test/go',
    headers: [['Cookie', 'a=1'], ['cookie', 'b=2']],
  });
  assert.equal(seenHeaders.get('cookie'), 'a=1; b=2');
  assert.equal(result.url, 'https://final.test/landing');
  assert.equal(result.redirected, true);
});

test('Wisp open mode verifies SRI integrity locally and fails closed on mismatch or unsupported algo', async () => {
  const { createHash } = await import('node:crypto');
  const payload = new TextEncoder().encode('sri-verified-body');
  const goodSri = 'sha256-' + createHash('sha256').update(payload).digest('base64');
  const badSri = 'sha256-' + createHash('sha256').update('other').digest('base64');
  const network = new Network(
    null,
    backend,
    async (_url, init) => {
      assert.equal(init.integrity, '');
      return new Response(payload, { status: 200 });
    },
    () => true,
  );
  const ok = await network.fetch({ url: 'https://cdn.test/pkg.whl', integrity: goodSri });
  assert.deepEqual(ok.body, payload);
  await assert.rejects(
    network.fetch({ url: 'https://cdn.test/pkg.whl', integrity: badSri }),
    e => e.code === 'conflict',
  );
  await assert.rejects(
    network.fetch({ url: 'https://cdn.test/pkg.whl', integrity: 'md5-abc123==' }),
    e => e.code === 'unsupported',
  );
  const conflictFailure = browserHttpFailure(
    Object.assign(Error('Response SRI digest mismatch'), { code: 'conflict' }),
    { url: 'https://cdn.test/pkg.whl', method: 'GET' },
  );
  assert.deepEqual(conflictFailure, { code: 'conflict', message: 'Response SRI digest mismatch' });
});
