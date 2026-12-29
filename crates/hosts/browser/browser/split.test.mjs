import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { openInstallation } from '../split/installation.mjs';

const sha = data => createHash('sha256').update(data).digest('hex');
function fixture(t) {
  const files = new Map(), calls = [];
  const tiers = {};
  for (const [tier, names] of Object.entries({
    light: ['shell.wasm','shell.mjs','shell-worker.mjs','realm.html'],
    python: ['python.mjs','python-worker.mjs','pyodide.mjs','pyodide.asm.js','pyodide.asm.wasm','python_stdlib.zip','pyodide-lock.json','numpy.whl'],
  })) {
    const records = names.map(name => {
      const path = (tier === 'light' ? 'light/' : 'pyodide/') + name;
      files.set(path, name);
      return { path, size: name.length, sha256: sha(name) };
    });
    const data = JSON.stringify({ schema: 2, tier, files: records });
    files.set(tier + '.json', data);
    tiers[tier] = sha(data);
  }
  const hash = sha(JSON.stringify(tiers));
  files.set('current.json', JSON.stringify({ kind: 'browser-host', schema: 2, hash, tiers }));
  globalThis.location = new URL('https://example.test/');
  t.after(() => { delete globalThis.location; });
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    assert.equal(options.credentials, 'omit');
    assert.equal(options.redirect, 'error');
    assert.equal(options.mode, 'same-origin');
    if (url.pathname !== '/current.json') assert.ok(url.pathname.startsWith('/' + hash + '/'));
    const path = url.pathname.slice(1).replace(hash + '/', '');
    calls.push(path);
    return files.has(path) ? new Response(files.get(path)) : new Response(null, { status: 404 });
  });
  return { files, calls };
}

test('an attachment pins both tiers once, with no eager Python fetch', async t => {
  const { files, calls } = fixture(t);
  const handle = await openInstallation('/current.json');
  await handle.light();
  assert.deepEqual(calls, ['current.json','light.json','light/shell.wasm','light/shell.mjs','light/shell-worker.mjs','light/realm.html']);
  files.set('current.json', 'new installation');
  assert.ok((await handle.python()).has('pyodide/numpy.whl'));
  assert.equal(calls.filter(p => p === 'current.json').length, 1);
});

test('reject missing old bytes, corrupt wheel, mixed manifest and altered glue', async t => {
  const { files } = fixture(t);
  const handle = await openInstallation('/current.json');
  files.delete('light/shell.wasm');
  await assert.rejects(handle.light(), /HTTP 404/);
  files.set('pyodide/numpy.whl', 'bad');
  await assert.rejects(handle.python(), /SHA-256 mismatch.*numpy/);
  files.set('pyodide/pyodide.asm.js', 'bad');
  await assert.rejects(handle.python(), /SHA-256 mismatch.*asm.js/);
  files.set('python.json', files.get('light.json'));
  await assert.rejects(handle.python(), /SHA-256 mismatch.*python.json/);
});

test('reject cross-origin pointer and internally inconsistent tier identity', async t => {
  const { files, calls } = fixture(t);
  await assert.rejects(openInstallation('https://unexpected.example/current.json'), /same-origin/);
  assert.deepEqual(calls, []);
  const root = JSON.parse(files.get('current.json'));
  root.tiers.light = '0'.repeat(64);
  files.set('current.json', JSON.stringify(root));
  await assert.rejects(openInstallation('/current.json'), /identity/);
});

test('the realm and shell Worker are checked before boot', async t => {
  const { files } = fixture(t);
  const handle = await openInstallation('/current.json');
  for (const path of ['light/shell-worker.mjs', 'light/realm.html']) {
    const original = files.get(path);
    files.set(path, 'changed');
    await assert.rejects(handle.light(), /SHA-256 mismatch/);
    files.set(path, original);
  }
});

test('a split process retains the shared shell lease through persistence and cleanup', async () => {
  const { BrowserHost } = await import('./supervisor.mjs');
  const commit = Promise.withResolvers(), cleanup = Promise.withResolvers();
  const observed = [];
  const host = new BrowserHost({
    commitShell(changes) { observed.push(changes[0].path); return commit.promise; },
    finishShell() { observed.push('released'); },
  }, { light: new Map() }, { backend: 'https://example.test' });
  host.terminateRealm = () => cleanup.promise;
  const entry = { state: 'running', handle: 1, revision: 1, persistence: Promise.resolve(), capture: { finish() {} } };
  host.processes.set(1, entry);
  host.receiveExecution({ type: 'workspace_checkpoint', run_id: 1, id: '1', changes: [{path:'/workspace/value'}] });
  host.receiveExecution({ type: 'exit', run_id: 1, code: 0 });
  cleanup.resolve();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(entry.state, 'running');
  assert.deepEqual(observed, ['/workspace/value']);
  commit.reject(Error('QuotaExceededError while closing OPFS'));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(entry.state, 'failed');
  assert.match(entry.reason, /QuotaExceededError/);
  assert.deepEqual(observed, ['/workspace/value','released']);
});

test('close during deferred writer admission retires the acquired mount', async () => {
  const { BrowserHost } = await import('./supervisor.mjs');
  const mount = Promise.withResolvers();
  let closes = 0, opens = 0;
  const host = new BrowserHost(null, {
    light: new Map(), openWorkspace() { opens++; return mount.promise; },
  }, { backend: 'https://example.test' });
  const first = assert.rejects(host.activate(), /closed during workspace admission/);
  const second = assert.rejects(host.activate(), /closed during workspace admission/);
  const close = host.close();
  mount.resolve({ async close() { closes++; } });
  await Promise.all([first, second, close]);
  assert.equal(closes, 1);
  assert.equal(opens, 1);
  assert.equal(host.workspace, null);
});

for (const method of ['process_kill', 'process_release', 'close']) {
  test(method + ' waits for the admitted Python invocation and cleanup ACK', async () => {
    const { BrowserHost } = await import('./supervisor.mjs');
    const gate = Promise.withResolvers(), active = Promise.withResolvers();
    const events = [];
    const host = new BrowserHost({
      finishShell() { events.push('released'); }, close() { events.push('closed'); },
    }, { light: new Map() }, { backend:'https://example.test' });
    host.pythonPool = { async invoke(_, { signal }) {
      active.resolve(signal);
      await gate.promise;
      events.push('ack');
      signal.throwIfAborted();
    } };
    host.terminateRealm = async () => {};
    host.processes.set(1, { handle:1, state:'running', revision:1, persistence:Promise.resolve(), capture:{ finish() {} } });
    host.receiveExecution({ type:'python_request', id:'1', run_id:1, request:{} });
    const signal = await active.promise;
    const stop = method === 'close' ? host.close() : host.execute({ method, params:{ handle:1 } });
    await new Promise(resolve => setImmediate(resolve));
    assert.ok(signal.aborted);
    assert.deepEqual(events, []);
    gate.resolve();
    await stop;
    assert.deepEqual(events, method === 'close' ? ['ack','released','closed'] : ['ack','released']);
  });
}

test('a failed standby can be replaced once before dispatch and a cancelled waiter cannot lease it', async () => {
  const { PythonPool } = await import('../split/python-pool.mjs');
  const pool = new PythonPool({ handle:{ hash:'pin' } });
  const gate = Promise.withResolvers(), signal = new AbortController();
  let count = 0;
  pool.pythonFiles = new Map();
  pool.spawnWorker = async () => {
    if (++count === 1) { await gate.promise; throw Error('controlled warmup failure'); }
    return { generation:1, installationHash:'pin' };
  };
  pool.scheduleReplenish({ async pyEnv() { return { generation:1 }; } });
  const cancelled = pool.acquireWorker({ generation:1 }, signal.signal);
  signal.abort();
  await assert.rejects(cancelled, { name:'AbortError' });
  const next = pool.acquireWorker({ generation:1 });
  gate.resolve();
  assert.equal((await next).generation, 1);
  assert.equal(count, 2);
  const failure = Error('cleanup acknowledgment missing');
  await assert.rejects(pool.retire({ requests:new Set(), terminate:async () => { throw failure; } }), failure);
  await assert.rejects(pool.acquireWorker({ generation:1 }), failure);
  assert.equal(count, 2);
});

test('Python cancels an owned HTTP request and drains it before returning', async () => {
  const { PythonPool } = await import('../split/python-pool.mjs');
  const pool = new PythonPool({ handle:{ hash:'pin' } });
  const gate = Promise.withResolvers(), stopped = Promise.withResolvers();
  const worker = {
    requests:new Set(), httpControllers:new Map(),
    port:{ postMessage(message) {
      if (message.type !== 'run') throw Error('Unexpected response after cancellation');
      worker.onMessage({ type:'http_request', id:'req', request:{} });
      worker.onMessage({ type:'http_cancel', id:'req' });
      worker.onMessage({ type:'python_done', run_id:message.run_id,
        status:0, stdout:new Uint8Array(), stderr:'', changes:[], pyEnvUpdates:[] });
    } },
    async terminate() { stopped.resolve(); },
  };
  pool.spawnWorker = async () => worker;
  const workspace = { async pyEnv() { return { generation:1 }; }, async files() { return []; } };
  let requestSignal, finished = false;
  const network = { async fetch(_, signal) { requestSignal = signal; await gate.promise; } };
  const invocation = pool.invoke({}, { workspace, network }).finally(() => { finished = true; });
  await stopped.promise;
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(requestSignal.aborted);
  assert.equal(finished, false);
  gate.resolve();
  assert.equal((await invocation).status, 0);
  assert.equal(worker.requests.size, 0);
  assert.equal(worker.httpControllers.size, 0);
});

test('PythonPool routes Wisp TCP messages per invocation and closes sockets on exit, error, and abort', async () => {
  const { PythonPool } = await import('../split/python-pool.mjs');
  const events = [];
  let runMsg;
  const openTcpSession = () => ({
    async open(req) { events.push(['open', req.host, req.port, req.tls]); return { handle: 7 }; },
    async write(handle, data) { events.push(['write', handle, data.byteLength]); return { written: data.byteLength }; },
    async read(handle, maxBytes) { events.push(['read', handle, maxBytes]); return { data: new Uint8Array([1, 2, 3]), eof: false }; },
    async close(handle) { events.push(['close', handle]); },
    async closeAll() { events.push(['closeAll']); },
  });
  const pool = new PythonPool({ handle: { hash: 'pin' } }, { backend: 'https://example.test', openTcpSession });
  const responses = [];
  const worker = {
    requests: new Set(),
    httpControllers: new Map(),
    port: {
      postMessage(message) {
        if (message.type === 'run') {
          runMsg = message;
          worker.onMessage({ type: 'tcp_open', id: '1', request: { host: 'example.com', port: 443, tls: true } });
          worker.onMessage({ type: 'tcp_write', id: '2', handle: 7, data: new Uint8Array([9, 8]) });
          worker.onMessage({ type: 'tcp_read', id: '3', handle: 7, max_bytes: 16 });
          worker.onMessage({ type: 'tcp_close', id: '4', handle: 7 });
          setImmediate(() => {
            worker.onMessage({
              type: 'python_done',
              run_id: message.run_id,
              status: 0,
              stdout: new Uint8Array(),
              stderr: '',
              changes: [],
              pyEnvUpdates: [],
            });
          });
          return;
        }
        responses.push(message);
      },
    },
    async terminate() { events.push(['terminate']); },
  };
  pool.spawnWorker = async () => worker;
  const workspace = { async pyEnv() { return { generation: 1 }; }, async files() { return []; } };
  const network = { async fetch() { throw Error('unused'); } };
  const res = await pool.invoke({ argv: ['python3', '-c', 'pass'] }, { workspace, network });
  assert.equal(res.status, 0);
  assert.equal(runMsg.wispActive, true);
  assert.equal(responses.filter(r => r.type === 'tcp_response' && r.ok).length, 4);
  assert.ok(events.some(e => e[0] === 'open' && e[1] === 'example.com' && e[2] === 443 && e[3] === true));
  assert.ok(events.some(e => e[0] === 'closeAll'));
  assert.ok(events.some(e => e[0] === 'terminate'));
  assert.equal(worker.requests.size, 0);
});

test('PythonPool.close closes active TCP session before retiring worker and passes pythonRepo only on run', async () => {
  const { PythonPool } = await import('../split/python-pool.mjs');
  const events = [];
  let runMsg;
  const closeGate = Promise.withResolvers();
  const openTcpSession = () => ({
    async open() { return { handle: 1 }; },
    async write() { return { written: 0 }; },
    async read() { await closeGate.promise; return { data: new Uint8Array(), eof: true }; },
    async close() {},
    async shutdownWrite() { events.push('shutdownWrite'); },
    peekReadable() { return { readable: false }; },
    async closeAll() { events.push('closeAll'); closeGate.resolve(); },
  });
  const pool = new PythonPool(
    { handle: { hash: 'pin' } },
    {
      backend: 'https://example.test',
      openTcpSession,
      readPythonRepoConfig: () => ({ pyodideBaseUrl: 'https://mirror.test/pyodide/', lockfileUrl: null, pypiIndexUrl: 'https://mirror.test/simple' }),
    },
  );
  const worker = {
    requests: new Set(),
    httpControllers: new Map(),
    port: {
      postMessage(message) {
        if (message.type === 'run') {
          runMsg = message;
          worker.onMessage({ type: 'tcp_read', id: 'r1', handle: 1, max_bytes: 16 });
        }
      },
    },
    async terminate() { events.push('terminate'); },
  };
  pool.spawnWorker = async () => worker;
  const workspace = { async pyEnv() { return { generation: 1 }; }, async files() { return []; } };
  const network = { async fetch() { throw Error('unused'); } };
  const invocation = pool.invoke({ argv: ['python3', '-c', 'pass'] }, { workspace, network }).catch(() => {});
  await new Promise(resolve => setImmediate(resolve));
  await pool.close();
  await invocation;
  assert.deepEqual(runMsg.pythonRepo, {
    pyodideBaseUrl: 'https://mirror.test/pyodide/',
    lockfileUrl: null,
    pypiIndexUrl: 'https://mirror.test/simple',
  });
  assert.ok(events.indexOf('closeAll') < events.indexOf('terminate'));
  assert.equal(worker.requests.size, 0);
});
