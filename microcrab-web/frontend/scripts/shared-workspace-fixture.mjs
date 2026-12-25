import assert from 'node:assert/strict';

export async function setup(page, origin) {
  await page.goto(origin);
  await page.evaluate(async () => {
    const { openBrowserHost } = await import('/start.mjs');
    const { browserHostIdentity, executeHttpFetch } = await import('/transport.mjs');
    window.identity = (id, owner = 'alice') => browserHostIdentity(location.origin, owner, id);
    const handles = new Map();
    window.openHost = async (conversationId, owner = 'alice') => {
      const scope = { scope_kind: 'conversation', scope_version: 3, binding_id: 'binding-' + conversationId,
        conversation_id: conversationId, backend_id: 'server' };
      const { browserId, workspaceId } = await browserHostIdentity(location.origin, owner, conversationId);
      const host = await openBrowserHost({ backend: location.origin, owner, browserId,
        workspaceId, conversationId, scope, transport: executeHttpFetch, manifestUrl: '/current.json' });
      handles.set(conversationId, host);
      return host;
    };
    window.host = id => handles.get(id);
    window.call = async (id, method, params, operation = crypto.randomUUID()) => {
      const h = host(id);
      let response;
      await h.handle({ kind: 'request', lease_generation: h.lease, request_id: crypto.randomUUID(),
        method: { method, params }, operation_id: operation }, h.workspace.scope, frame => { response = frame; });
      if (response.result.Err) throw Object.assign(Error(response.result.Err.message), response.result.Err);
      return response.result.Ok;
    };
    window.read = async (id, path) => new TextDecoder().decode((await host(id).workspace.file(path)).data);
    window.shell = async (id, command) => {
      const { handle } = await call(id, 'shell_launch', { command, output_bytes: 65536 });
      const { code } = await call(id, 'process_wait', { handle });
      const output = await call(id, 'shell_read', { handle });
      await call(id, 'process_release', { handle });
      if (code !== 0) throw Error('Shell exit ' + code + ': ' + output.stderr);
      return output.stdout;
    };
  });
}

async function contention(page) {
  const message = await page.evaluate(async () => {
    try { await openHost('secondary'); } catch (error) { return error.message; }
  });
  assert.equal(message, 'sandbox_owned_by_another_tab');
}

export async function verifyWorkspace(context, origin) {
  const a = await context.newPage(), b = await context.newPage();
  await Promise.all([setup(a, origin), setup(b, origin)]);
  for (let n = 0; n < 12; n++) {
    const ids = await Promise.all([a,b].map(page => page.evaluate(n => identity('same', 'new-' + n), n)));
    assert.deepEqual(ids[0], ids[1]);
  }
  const seeded = await a.evaluate(async () => {
    const prefix = 'microcrab.browser-host.v1:' + JSON.stringify([location.origin, 'existing']);
    localStorage.setItem(prefix + ':browser', 'previous-browser');
    localStorage.setItem(prefix + ':one', 'previous-workspace');
    return identity('one', 'existing');
  });
  assert.deepEqual(seeded, { browserId:'previous-browser', workspaceId:'previous-workspace' });
  const [first, other] = await Promise.all([a.evaluate(() => identity('one')), b.evaluate(() => identity('two'))]);
  assert.equal(first.browserId, other.browserId);
  assert.notEqual(first.workspaceId, other.workspaceId);
  assert.deepEqual(await b.evaluate(() => identity('one')), first);
  const result = await a.evaluate(async () => {
    const [one, two] = await Promise.all([openHost('one'), openHost('two')]);
    const write = { path: 'shared', precondition: 'missing', content: 'first' };
    const initial = await call('one', 'write', write, 'same-operation');
    const observed = await read('two', 'shared');
    const otherReceipt = await two.workspace.receipt('same-operation');
    const updated = await call('two', 'write', { ...write, precondition: { version: initial.version }, content: 'second' }, 'same-operation');
    const replay = await call('one', 'write', write, 'same-operation');
    let stale;
    try { await call('one', 'write', { ...write, precondition: { version: initial.version } }); }
    catch (error) { stale = error.code; }
    const move = await call('one', 'mutate', { move: { path: 'shared', destination: 'moved',
      expected_version: updated.version, content: 'second' } });
    const output = await shell('two', 'cat moved; mkdir folder; echo changed > folder/value; rm moved');
    const moved = await one.workspace.file('moved');
    const fromShell = await read('one', 'folder/value');
    const again = await shell('one', 'cat folder/value');
    return { observed, otherReceipt: !!otherReceipt, replay: initial.version === replay.version, stale,
      output, moved: !!moved, fromShell, again, removed: move.source_removed };
  });
  assert.deepEqual(result, { observed: 'first', otherReceipt: false, replay: true, stale: 'conflict',
    output: 'second', moved: false, fromShell: 'changed\n', again: 'changed\n', removed: true });
  await contention(b);
  const checks = await a.evaluate(async () => {
    const one = host('one').workspace, two = host('two').workspace;
    const code = async promise => {
      try { await promise; return 'accepted'; } catch (error) { return error.code; }
    };
    const samePath = { path: 'race', content: 'winner', precondition: 'missing' };
    const race = await Promise.all(['one','two'].map(id => code(call(id, 'write', samePath))));
    const binary = new Uint8Array([255,0,128,10]);
    await one.write('binary\nfile', binary, 'missing');
    await shell('two', 'echo hello');
    const after = [...(await one.file('binary\nfile')).data];
    const traversal = await code(one.file('/workspace/../workspace/race'));
    const oversized = await code(two.write('large', new Uint8Array(4194305), 'missing'));
    const controller = new AbortController();
    const original = FileSystemFileHandle.prototype.createWritable;
    let cancelled, quota;
    try {
      FileSystemFileHandle.prototype.createWritable = async function (...args) {
        const stream = await original.apply(this, args);
        controller.abort(Object.assign(Error('fixture cancellation'), {code:'cancelled'}));
        return stream;
      };
      cancelled = await code(one.write('cancelled', binary, 'missing', 'file', null, controller.signal));
      FileSystemFileHandle.prototype.createWritable = async () => {
        throw new DOMException('fixture quota', 'QuotaExceededError');
      };
      quota = await code(two.write('quota', binary, 'missing'));
    } finally {
      FileSystemFileHandle.prototype.createWritable = original;
    }
    const absent = !(await two.file('cancelled')) && !(await one.file('quota'));
    const root = await call('one', 'stat', { path: '/workspace' });
    return { race: race.sort(), after, traversal, oversized, cancelled, quota, absent, root: root.kind };
  });
  assert.deepEqual(checks, { race: ['accepted','conflict'], after: [255,0,128,10], traversal: 'denied',
    oversized: 'limit', cancelled: 'cancelled', quota: 'limit', absent: true, root: 'directory' });
  const collision = await a.evaluate(async () => {
    const original = globalThis.fetch;
    let stopped = false;
    const started = Promise.withResolvers();
    globalThis.fetch = async (_, { signal }) => new Promise((_, reject) => {
      started.resolve();
      signal.addEventListener('abort', () => { stopped = true; reject(signal.reason); }, { once: true });
    });
    const launch = await call('one','shell_launch',{command:'echo before >> journal && curl https://example.invalid/ && echo after >> journal',output_bytes:1024});
    await Promise.race([started.promise, new Promise((_, reject) =>
      setTimeout(() => reject(Error('Shell broker timeout')), 5000))]);
    let blocked, reset;
    try { await host('two').workspace.clearWorkspace(); } catch (error) { reset = error.code; }
    try { await call('two','write',{path:'busy',content:'unexpected',precondition:'missing'}); }
    catch (error) { blocked = error.code; }
    await call('one','process_kill',launch);
    await call('one','process_release',launch);
    globalThis.fetch = original;
    const next = await shell('two','echo available');
    return { blocked, next, stopped, reset, journal: await read('two','journal') };
  });
  assert.deepEqual(collision, { journal:'before\n', reset:'conflict', stopped:true, blocked:'conflict', next:'available\n' });
  await a.evaluate(() => host('one').close());
  await contention(b);
  assert.equal(await b.evaluate(async () => {
    const other = await openHost('other', 'bob');
    return (await other.workspace.files()).length;
  }), 0);
  // Stop the writer after OPFS close, before IndexedDB publication.
  await a.evaluate(async () => {
    const h = host('two');
    const write = { method: 'write', params: { path:'ack', content:'saved', precondition:'missing' } };
    try {
      await h.handle({kind:'request', lease_generation:h.lease, request_id:'lost',
        operation_id:'lost-ack', method:write}, h.workspace.scope, () => { throw Error('fixture transport lost'); });
      throw Error('Expected send failure');
    } catch (error) {
      if (error.message !== 'fixture transport lost') throw error;
    }
    const stream = FileSystemFileHandle.prototype.createWritable;
    const staged = Promise.withResolvers();
    FileSystemFileHandle.prototype.createWritable = async function (...args) {
      const writer = await stream.apply(this, args);
      const close = writer.close.bind(writer);
      writer.close = async () => {
        await close();
        staged.resolve();
        await new Promise(() => {});
      };
      return writer;
    };
    const previous = await host('two').workspace.file('folder/value');
    void call('two','write',{path:'folder/value',precondition:{version:previous.version},content:'torn'},'interrupted')
      .catch(staged.reject);
    await Promise.race([staged.promise, new Promise((_, reject) =>
      setTimeout(() => reject(Error('Staging timeout')), 5000))]);
  });
  await a.close();
  assert.equal(await b.evaluate(async () => {
    await openHost('two');
    return read('two', 'folder/value');
  }), 'changed\n');
  const recovery = await b.evaluate(async () => {
    const store = host('two').workspace;
    const pending = await store.receipt('interrupted');
    const prior = await store.receipt('same-operation');
    const objects = [];
    for await (const name of store.owner.dir.keys()) objects.push(name);
    const live = (await store.files()).filter(row => row.kind === 'file').length;
    return [pending.state.state, prior.state.state, objects.length === live, store.owner.reclaimedBytes >= 4];
  });
  assert.deepEqual(recovery, ['intent','completed',true,true]);
  const observed = await b.evaluate(async () => {
    const store = host('two').workspace;
    const receipt = await store.receipt('lost-ack');
    const before = await store.file('ack');
    const data = await read('two', 'ack');
    const pointer = await new Promise((resolve, reject) => {
      const request = store.owner.db.transaction('files').objectStore('files').get([store.owner.key, '/workspace/ack']);
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    const file = await store.owner.dir.getFileHandle(pointer.object);
    const writer = await file.createWritable();
    await writer.write('wrong');
    await writer.close();
    let corrupt, missing;
    try { await store.file('ack'); } catch (error) { corrupt = error.message; }
    await store.owner.dir.removeEntry(pointer.object);
    try { await store.file('ack'); } catch (error) { missing = error.message; }
    return { data, version: receipt.state.result.Ok.version === before.version, corrupt, missing };
  });
  assert.equal(observed.data, 'saved');
  assert.ok(observed.version);
  assert.match(observed.corrupt, /digest mismatch/);
  assert.match(observed.missing, /NotFoundError/);
  // Interrupt reclamation after the atomic pointer clear. The committed empty
  // view and outstanding receipts must survive closing every physical handle.
  const reset = await b.evaluate(async () => {
    const store = host('two').workspace;
    const sibling = await openHost('fork');
    const pending = store.files().catch(() => {});
    let busy, partial, stale;
    try { await store.clearWorkspace(); } catch (error) { busy = error.code; }
    await pending;
    const controller = new AbortController();
    const attempt = store.clearWorkspace(controller.signal);
    controller.abort();
    let cancelled;
    try { await attempt; } catch (error) { cancelled = error.name; }
    if (cancelled !== 'AbortError' || await read('two','journal') !== 'before\n')
      throw Error('Cancelled workspace clear changed visible state');
    const dir = store.owner.dir;
    const original = dir.removeEntry;
    dir.removeEntry = async () => { throw Error('simulated interruption'); };
    try { await store.clearWorkspace(); } catch (error) { partial = error.message; }
    finally { dir.removeEntry = original; }
    try { await sibling.workspace.files(); } catch (error) { stale = error.code; }
    await sibling.close();
    await host('two').close();
    const reopened = await openHost('two');
    const unresolved = await reopened.workspace.receipt('interrupted');
    const state = await reopened.workspace.files();
    return { busy, partial, stale, count:state.length, receipt:unresolved.state.state,
      reclaimed:reopened.workspace.owner.reclaimedBytes > 0 };
  });
  assert.match(reset.partial, /cleared.*incomplete/);
  assert.deepEqual([reset.busy,reset.stale,reset.count,reset.receipt,reset.reclaimed],
    ['conflict','conflict',0,'intent',true]);
  await b.close();
  await verifyBeforeClose(context, origin);
  await verifyBindings(context, origin);
}

async function verifyBeforeClose(context, origin) {
  const page = await context.newPage();
  await setup(page, origin);
  await page.evaluate(async () => {
    await openHost('crash', 'crash-owner');
    await call('crash','write',{path:'saved',content:'original',precondition:'missing'});
    const version = (await host('crash').workspace.file('saved')).version;
    const reached = Promise.withResolvers();
    const original = FileSystemFileHandle.prototype.createWritable;
    FileSystemFileHandle.prototype.createWritable = async function (...args) {
      const writer = await original.apply(this, args);
      writer.close = async () => { reached.resolve(); await new Promise(() => {}); };
      return writer;
    };
    void call('crash','write',{path:'saved',content:'interrupted',precondition:{version}},'before-close')
      .catch(reached.reject);
    await Promise.race([reached.promise, new Promise((_, reject) =>
      setTimeout(() => reject(Error('OPFS close timeout')), 5000))]);
  });
  await page.close();
  const next = await context.newPage();
  await setup(next, origin);
  assert.deepEqual(await next.evaluate(async () => {
    const h = await openHost('crash','crash-owner');
    return [await read('crash','saved'), (await h.workspace.receipt('before-close')).state.state];
  }), ['original','intent']);
  await next.close();
}

// Use the Web connection owner and actual Host. Only the authenticated server
// command/reply boundary is substituted. Server routing has separate Rust tests.
async function verifyBindings(context, origin) {
  const a = await context.newPage(), b = await context.newPage();
  for (const page of [a,b]) {
    await page.goto(origin);
    await page.evaluate(async () => {
      const { BrowserConversations } = await import('/transport.mjs');
      const { prepareBrowserHost } = await import('/start.mjs');
      window.mount = (primary, backend = location.origin) => {
        const scope = id => ({ scope_kind:'conversation', scope_version:3, conversation_id:id,
          backend_id:backend, binding_id:'binding-' + id });
        let generation = 0;
        const frames = [];
        const manager = new BrowserConversations({
          base:backend, async command(method, params) {
            const id = params.conversation_id;
            if (method === 'conversation.binding') return { ...scope(id), host_flavor:params.host_flavor };
            if (method !== 'conversation.attach') throw Error(method);
            if (!primary && !params.force_takeover) {
              const deliver = frame => manager.receive({ conversation_id:id, connection_generation:'1', frame });
              deliver({ kind:'ping', lease_generation:'stale' });
              deliver({ kind:'request', lease_generation:params.lease_generation,
                method:{ method:'write', params:{ path:'never' } } });
              deliver({ kind:'ping', lease_generation:params.lease_generation });
              await Promise.resolve();
              if (frames.length !== 1 || frames[0].frame.kind !== 'pong')
                throw Error('Unexpected early frame admission');
              frames.length = 0;
            }
            return { scope:scope(id), host_flavor:params.host_flavor, ready:true,
              attached:primary || params.force_takeover, connection_generation:String(++generation) };
          },
        }, async frame => { frames.push(frame); },
        options => prepareBrowserHost({ ...options, manifestUrl:'/current.json' }));
        return { manager, frames, connect:(id, takeover = false) =>
          manager.connect(id,'grant-owner','browser_sandbox',takeover) };
      };
    });
  }
  await a.evaluate(async () => {
    window.primary = mount(true);
    const source = await primary.connect('source');
    const fork = await primary.connect('fork');
    await source.host.workspace.write('history',new Uint8Array([17]),'missing');
    if (source.scope.binding_id === fork.scope.binding_id ||
        (await fork.host.workspace.file('history')).data[0] !== 17) throw Error('Fork workspace mismatch');
    await primary.manager.disconnect('fork',false);
    const restored = await primary.connect('fork');
    if ((await restored.host.workspace.file('history')).data[0] !== 17) throw Error('History rewound storage');
  });
  assert.equal(await b.evaluate(async () => {
    window.secondary = mount(false);
    const participant = await secondary.connect('source');
    return participant.participant && !participant.host;
  }), true);
  await a.evaluate(() => primary.manager.close());
  const takeover = await b.evaluate(async () => {
    const connection = await secondary.connect('source',true);
    const manager = secondary.manager;
    const ping = { conversation_id:'source', frame: {kind:'ping', lease_generation:connection.host.lease} };
    manager.receive({ ...ping, connection_generation:'1' });
    manager.receive({ ...ping, connection_generation:connection.generation });
    const value = (await connection.host.workspace.file('history')).data[0];
    await manager.close();
    manager.receive({ ...ping, connection_generation:connection.generation });
    const switched = mount(true,'https://other.invalid');
    const other = await switched.connect('source');
    const absent = !(await other.host.workspace.file('history'));
    await switched.manager.close();
    return [value, secondary.frames.map(f => f.connection_generation), absent];
  });
  assert.deepEqual(takeover,[17,['2'],true]);
  await a.close();
  await b.close();
}
